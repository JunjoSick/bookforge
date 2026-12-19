use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

use bookforge_core::{
    JobBudgetSnapshot, ProgressEvent, ProgressSink,
    progress::now_ms,
    providers::{PricingCatalog, estimate_cost_usd_with_pricing},
};
use bookforge_llm::{
    AttemptPhase, FinishReason, LlmError, MockProvider, OpenAiCompatibleProvider, PauseSignal,
    WireAttemptFinish, WireAttemptObserver, WireAttemptOutcome, WireAttemptStart,
};
use bookforge_store::{
    BeginWireAttempt, FinishWireAttempt, JobAttemptLedgerSummary, JobStore,
    TranslationAttemptOutcome, TranslationAttemptPhase,
};
use tokio::sync::{Notify, oneshot};

/// Parse a strictly positive whole-job request or token limit.
pub(crate) fn positive_u64_budget(value: &str) -> std::result::Result<u64, String> {
    value
        .parse::<std::num::NonZeroU64>()
        .map(std::num::NonZeroU64::get)
        .map_err(|_| "expected a positive integer".to_string())
}

/// Parse a strictly positive finite USD spend ceiling.
pub(crate) fn positive_usd_budget(value: &str) -> std::result::Result<f64, String> {
    let parsed = value
        .parse::<f64>()
        .map_err(|_| "expected a positive USD amount (e.g. 2.50)".to_string())?;
    if JobBudgetSnapshot::usd_to_micros(parsed).is_none() {
        return Err("expected a finite positive USD amount (e.g. 2.50)".to_string());
    }
    Ok(parsed)
}

/// Trait for attaching a [`WireAttemptObserver`] to concrete CLI providers
/// once a job ID exists in SQLite.
pub(crate) trait AttachAttemptObserver: Sized {
    fn attach_attempt_observer(self, observer: Arc<dyn WireAttemptObserver>) -> Self;
}

impl AttachAttemptObserver for MockProvider {
    fn attach_attempt_observer(self, observer: Arc<dyn WireAttemptObserver>) -> Self {
        self.with_attempt_observer(observer)
    }
}

impl AttachAttemptObserver for OpenAiCompatibleProvider {
    fn attach_attempt_observer(self, observer: Arc<dyn WireAttemptObserver>) -> Self {
        self.with_attempt_observer(observer)
    }
}

#[derive(Debug, Clone, Default)]
struct BudgetReservation {
    requests: u64,
    tokens: u64,
    cost_micros: u64,
}

struct BudgetState {
    spent_requests: u64,
    spent_tokens: u64,
    spent_cost_micros: u64,
    has_unknown_billing: bool,
    in_flight: HashMap<String, BudgetReservation>,
    reserved_requests: u64,
    reserved_tokens: u64,
    reserved_cost_micros: u64,
    tripped_reason: Option<String>,
}

/// Concurrency-safe whole-job request, token, and USD spend budget guard.
/// Initialized from the job's durable lifetime ledger so limits persist across
/// resumes and cover primary, split, repair, fallback, QA, and double-check sends.
pub(crate) struct JobBudgetGuard {
    limits: JobBudgetSnapshot,
    pricing: Option<PricingCatalog>,
    pause_signal: Option<PauseSignal>,
    progress: Arc<dyn ProgressSink>,
    state: Mutex<BudgetState>,
    notify: Notify,
}

impl JobBudgetGuard {
    fn new(
        limits: JobBudgetSnapshot,
        prior_ledger: &JobAttemptLedgerSummary,
        pricing: Option<PricingCatalog>,
        pause_signal: Option<PauseSignal>,
        progress: Arc<dyn ProgressSink>,
    ) -> Self {
        Self {
            limits,
            pricing,
            pause_signal,
            progress,
            state: Mutex::new(BudgetState {
                spent_requests: prior_ledger.actual_sends as u64,
                spent_tokens: prior_ledger
                    .input_tokens
                    .saturating_add(prior_ledger.output_tokens),
                spent_cost_micros: prior_ledger.known_cost_micros,
                has_unknown_billing: prior_ledger.has_unpriced_or_incomplete_calls,
                in_flight: HashMap::new(),
                reserved_requests: 0,
                reserved_tokens: 0,
                reserved_cost_micros: 0,
                tripped_reason: None,
            }),
            notify: Notify::new(),
        }
    }

    fn tripped_reason(&self) -> Option<String> {
        self.state.lock().unwrap().tripped_reason.clone()
    }

    fn trip_locked(&self, state: &mut BudgetState, reason: String) -> String {
        if let Some(existing) = state.tripped_reason.clone() {
            return existing;
        }
        state.tripped_reason = Some(reason.clone());
        if let Some(signal) = self.pause_signal.as_ref() {
            signal.stop();
        }
        self.progress.emit(ProgressEvent::Warning {
            kind: "job_budget_exceeded".to_string(),
            message: reason.clone(),
            timestamp_ms: now_ms(),
        });
        self.notify.notify_waiters();
        reason
    }

    async fn reserve(&self, attempt_uid: &str, start: &WireAttemptStart) -> Result<(), LlmError> {
        if self.limits.is_empty() {
            return Ok(());
        }
        let in_est = start.estimated_input_tokens;
        let out_est = start
            .max_output_tokens
            .map(|cap| u64::from(cap).min(in_est.max(64)))
            .unwrap_or(in_est);
        let reserve_tokens = in_est.saturating_add(out_est);

        let (min_cost_micros, est_cost_micros) = if self.limits.max_cost_micros.is_some() {
            let min_usd = self.pricing.as_ref().and_then(|pricing| {
                estimate_cost_usd_with_pricing(pricing, &start.provider, &start.model, in_est, 0, 0)
            });
            let est_usd = self.pricing.as_ref().and_then(|pricing| {
                estimate_cost_usd_with_pricing(
                    pricing,
                    &start.provider,
                    &start.model,
                    in_est,
                    0,
                    out_est,
                )
            });
            match (min_usd, est_usd) {
                (Some(min_usd), Some(est_usd)) => {
                    (usd_to_micros_floor(min_usd), usd_to_micros_ceil(est_usd))
                }
                _ => {
                    let mut state = self.state.lock().unwrap();
                    let reason = self.trip_locked(
                        &mut state,
                        format!(
                            "cannot enforce --max-job-cost-usd for unpriced model {}/{}",
                            start.provider, start.model
                        ),
                    );
                    return Err(LlmError::BudgetExceeded(reason));
                }
            }
        } else {
            (0, 0)
        };

        loop {
            let notified = self.notify.notified();
            tokio::pin!(notified);
            let must_wait = {
                let mut state = self.state.lock().unwrap();
                if let Some(reason) = state.tripped_reason.clone() {
                    return Err(LlmError::BudgetExceeded(reason));
                }

                // 1. Whole-job request ceiling: every in-flight send consumes
                // one request permanently, so exceeding max_requests trips immediately.
                if let Some(max_requests) = self.limits.max_requests {
                    let committed_plus_active =
                        state.spent_requests.saturating_add(state.reserved_requests);
                    if committed_plus_active.saturating_add(1) > max_requests {
                        let reason = self.trip_locked(
                            &mut state,
                            format!(
                                "whole-job request budget reached ({committed_plus_active}/{max_requests} requests)"
                            ),
                        );
                        return Err(LlmError::BudgetExceeded(reason));
                    }
                }

                // 2. Whole-job token ceiling: fail immediately once committed
                // spend or the next request's prompt alone exceeds max_tokens;
                // otherwise wait for concurrent in-flight calls to settle.
                let mut wait_for_inflight = false;
                if let Some(max_tokens) = self.limits.max_tokens {
                    let spent_tokens = state.spent_tokens;
                    if spent_tokens >= max_tokens {
                        let reason = self.trip_locked(
                            &mut state,
                            format!(
                                "whole-job token budget reached ({spent_tokens}/{max_tokens} tokens)"
                            ),
                        );
                        return Err(LlmError::BudgetExceeded(reason));
                    }
                    if spent_tokens.saturating_add(in_est) > max_tokens {
                        let reason = self.trip_locked(
                            &mut state,
                            format!(
                                "next request (~{in_est} input tokens) would exceed whole-job token budget ({spent_tokens}/{max_tokens} tokens)"
                            ),
                        );
                        return Err(LlmError::BudgetExceeded(reason));
                    }
                    if !state.in_flight.is_empty()
                        && state
                            .spent_tokens
                            .saturating_add(state.reserved_tokens)
                            .saturating_add(reserve_tokens)
                            > max_tokens
                    {
                        wait_for_inflight = true;
                    }
                }

                // 3. Whole-job USD spend ceiling: fail closed on unknown billing,
                // committed spend >= ceiling, or input floor > remaining headroom;
                // otherwise wait for concurrent in-flight calls to settle.
                if let Some(max_cost_micros) = self.limits.max_cost_micros {
                    let max_usd = max_cost_micros as f64 / 1_000_000.0;
                    if state.has_unknown_billing {
                        let reason = self.trip_locked(
                            &mut state,
                            format!(
                                "cannot verify --max-job-cost-usd (${max_usd:.6}) because prior wire attempt(s) have unknown billing"
                            ),
                        );
                        return Err(LlmError::BudgetExceeded(reason));
                    }
                    if state.spent_cost_micros >= max_cost_micros {
                        let spent_usd = state.spent_cost_micros as f64 / 1_000_000.0;
                        let reason = self.trip_locked(
                            &mut state,
                            format!(
                                "whole-job spend budget reached (${spent_usd:.6}/${max_usd:.6})"
                            ),
                        );
                        return Err(LlmError::BudgetExceeded(reason));
                    }
                    if state.spent_cost_micros.saturating_add(min_cost_micros) > max_cost_micros {
                        let spent_usd = state.spent_cost_micros as f64 / 1_000_000.0;
                        let reason = self.trip_locked(
                            &mut state,
                            format!(
                                "next request would exceed whole-job spend budget (${spent_usd:.6}/${max_usd:.6})"
                            ),
                        );
                        return Err(LlmError::BudgetExceeded(reason));
                    }
                    if !state.in_flight.is_empty()
                        && state
                            .spent_cost_micros
                            .saturating_add(state.reserved_cost_micros)
                            .saturating_add(est_cost_micros)
                            > max_cost_micros
                    {
                        wait_for_inflight = true;
                    }
                }

                if wait_for_inflight {
                    true
                } else {
                    let reservation = BudgetReservation {
                        requests: 1,
                        tokens: reserve_tokens,
                        cost_micros: est_cost_micros,
                    };
                    state.reserved_requests = state.reserved_requests.saturating_add(1);
                    state.reserved_tokens =
                        state.reserved_tokens.saturating_add(reservation.tokens);
                    state.reserved_cost_micros = state
                        .reserved_cost_micros
                        .saturating_add(reservation.cost_micros);
                    state.in_flight.insert(attempt_uid.to_string(), reservation);
                    return Ok(());
                }
            };
            if must_wait {
                notified.await;
            }
        }
    }

    fn settle(
        &self,
        attempt_uid: &str,
        actual_tokens: u64,
        cost_estimate: Option<f64>,
        billing_unknown: bool,
    ) {
        if self.limits.is_empty() {
            return;
        }
        {
            let mut state = self.state.lock().unwrap();
            if let Some(res) = state.in_flight.remove(attempt_uid) {
                state.reserved_requests = state.reserved_requests.saturating_sub(res.requests);
                state.reserved_tokens = state.reserved_tokens.saturating_sub(res.tokens);
                state.reserved_cost_micros =
                    state.reserved_cost_micros.saturating_sub(res.cost_micros);
            }
            state.spent_requests = state.spent_requests.saturating_add(1);
            state.spent_tokens = state.spent_tokens.saturating_add(actual_tokens);
            if let Some(cost) = cost_estimate {
                state.spent_cost_micros = state
                    .spent_cost_micros
                    .saturating_add(usd_to_micros_round(cost));
            }
            if billing_unknown {
                state.has_unknown_billing = true;
            }
        }
        self.notify.notify_waiters();
    }
}

fn usd_to_micros_floor(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        0
    } else {
        (usd * 1_000_000.0).floor().min(u64::MAX as f64) as u64
    }
}

fn usd_to_micros_ceil(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        0
    } else {
        (usd * 1_000_000.0).ceil().min(u64::MAX as f64) as u64
    }
}

fn usd_to_micros_round(usd: f64) -> u64 {
    if !usd.is_finite() || usd <= 0.0 {
        0
    } else {
        (usd * 1_000_000.0).round().min(u64::MAX as f64) as u64
    }
}

enum LedgerCommand {
    Begin {
        attempt_uid: String,
        job_id: String,
        invocation_id: String,
        phase: Option<TranslationAttemptPhase>,
        batch_id: Option<String>,
        segment_ids: Vec<String>,
        provider: String,
        model: String,
        retry_reason: Option<String>,
        started_at_ms: u64,
        reply: oneshot::Sender<()>,
    },
    Finish {
        attempt_uid: String,
        finish: WireAttemptFinish,
        finished_at_ms: u64,
        reply: mpsc::SyncSender<()>,
    },
}

/// Shared handle to one durable SQLite wire-attempt ledger writer (and optional
/// whole-job budget guard) for a single CLI invocation of a job (`translate` or
/// `resume`). Every provider created during the run (primary, repair, fallback,
/// QA, double-check) receives an observer backed by this handle so every actual
/// wire send is checked against budgets and recorded before bytes leave the
/// socket, then finalized synchronously on completion or drop.
#[derive(Clone)]
pub(crate) struct JobLedgerHandle {
    tx: mpsc::Sender<LedgerCommand>,
    job_id: String,
    invocation_id: String,
    next_seq: Arc<AtomicU64>,
    budget: Option<Arc<JobBudgetGuard>>,
}

impl JobLedgerHandle {
    pub(crate) fn new_with_budget(
        db_path: PathBuf,
        job_id: impl Into<String>,
        limits: JobBudgetSnapshot,
        prior_ledger: &JobAttemptLedgerSummary,
        pause_signal: Option<PauseSignal>,
        progress: Arc<dyn ProgressSink>,
    ) -> Self {
        let job_id = job_id.into();
        let invocation_id = format!("inv_{}_{}", std::process::id(), now_ms());
        let (tx, rx) = mpsc::channel::<LedgerCommand>();
        let thread_job_id = job_id.clone();
        let pricing = crate::cost::load_pricing(None).ok();
        let budget = (!limits.is_empty()).then(|| {
            Arc::new(JobBudgetGuard::new(
                limits,
                prior_ledger,
                pricing.clone(),
                pause_signal,
                progress,
            ))
        });
        let actor_budget = budget.clone();

        thread::Builder::new()
            .name("bookforge-attempt-ledger".to_string())
            .spawn(move || run_ledger_actor(db_path, thread_job_id, pricing, actor_budget, rx))
            .expect("attempt ledger thread should spawn");

        Self {
            tx,
            job_id,
            invocation_id,
            next_seq: Arc::new(AtomicU64::new(1)),
            budget,
        }
    }

    pub(crate) fn observer(&self, default_phase: AttemptPhase) -> Arc<dyn WireAttemptObserver> {
        Arc::new(JobLedgerObserver {
            handle: self.clone(),
            default_phase,
        })
    }

    pub(crate) fn budget_exceeded_reason(&self) -> Option<String> {
        self.budget
            .as_ref()
            .and_then(|guard| guard.tripped_reason())
    }
}

/// Mark a job stopped cleanly after a whole-job budget ceiling is reached,
/// print an actionable resume hint, and request a non-zero exit code without
/// publishing an incomplete EPUB.
pub(crate) fn finalize_budget_exceeded_stop(
    store: &JobStore,
    job_id: &str,
    reason: &str,
    print_human: bool,
) -> anyhow::Result<()> {
    store.mark_job_stopped(job_id)?;
    if print_human {
        eprintln!();
        eprintln!("Job budget exceeded: {reason}");
        eprintln!("Progress has been saved to job: {job_id}");
        eprintln!("Resume with a higher budget limit:");
        eprintln!(
            "  bookforge resume {job_id} --max-job-requests <N> --max-job-tokens <N> --max-job-cost-usd <USD>"
        );
    }
    crate::exit_code::request(crate::exit_code::FAILURE);
    Ok(())
}

struct JobLedgerObserver {
    handle: JobLedgerHandle,
    default_phase: AttemptPhase,
}

impl WireAttemptObserver for JobLedgerObserver {
    fn begin_attempt<'a>(
        &'a self,
        start: WireAttemptStart,
    ) -> Pin<Box<dyn Future<Output = std::result::Result<String, LlmError>> + Send + 'a>> {
        Box::pin(async move {
            let seq = self.handle.next_seq.fetch_add(1, Ordering::Relaxed);
            let attempt_uid = format!("{}_{}", self.handle.invocation_id, seq);
            if let Some(budget) = self.handle.budget.as_ref() {
                budget.reserve(&attempt_uid, &start).await?;
            }
            let phase = map_phase(start.phase.unwrap_or(self.default_phase));
            let (reply_tx, reply_rx) = oneshot::channel();
            let command = LedgerCommand::Begin {
                attempt_uid: attempt_uid.clone(),
                job_id: self.handle.job_id.clone(),
                invocation_id: self.handle.invocation_id.clone(),
                phase: Some(phase),
                batch_id: start.batch_id,
                segment_ids: start.segment_ids,
                provider: start.provider,
                model: start.model,
                retry_reason: start.retry_reason,
                started_at_ms: now_ms(),
                reply: reply_tx,
            };
            if self.handle.tx.send(command).is_ok() {
                let _ = reply_rx.await;
            }
            Ok(attempt_uid)
        })
    }

    fn finish_attempt(&self, attempt_uid: &str, finish: WireAttemptFinish) {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        let command = LedgerCommand::Finish {
            attempt_uid: attempt_uid.to_string(),
            finish,
            finished_at_ms: now_ms(),
            reply: reply_tx,
        };
        if self.handle.tx.send(command).is_ok() {
            let _ = reply_rx.recv();
        }
    }
}

fn run_ledger_actor(
    db_path: PathBuf,
    job_id: String,
    pricing: Option<PricingCatalog>,
    budget: Option<Arc<JobBudgetGuard>>,
    rx: mpsc::Receiver<LedgerCommand>,
) {
    let store = match JobStore::open(&db_path) {
        Ok(store) => {
            for diagnostic in store.take_diagnostics() {
                tracing::warn!(surface = "attempt_ledger", "{diagnostic}");
            }
            Some(store)
        }
        Err(error) => {
            tracing::warn!(
                job_id = %job_id,
                error = %error,
                "attempt ledger failed to open job store; wire attempts will not be recorded"
            );
            None
        }
    };
    let mut in_flight: HashMap<String, (String, String)> = HashMap::new();

    while let Ok(command) = rx.recv() {
        match command {
            LedgerCommand::Begin {
                attempt_uid,
                job_id,
                invocation_id,
                phase,
                batch_id,
                segment_ids,
                provider,
                model,
                retry_reason,
                started_at_ms,
                reply,
            } => {
                in_flight.insert(attempt_uid.clone(), (provider.clone(), model.clone()));
                if let Some(store) = store.as_ref()
                    && let Err(error) = store.begin_wire_attempt(BeginWireAttempt {
                        attempt_uid: &attempt_uid,
                        job_id: &job_id,
                        invocation_id: &invocation_id,
                        batch_id: batch_id.as_deref(),
                        phase,
                        provider: &provider,
                        model: &model,
                        segment_ids: &segment_ids,
                        retry_reason: retry_reason.as_deref(),
                        started_at_ms,
                    })
                {
                    tracing::warn!(
                        job_id = %job_id,
                        attempt_uid = %attempt_uid,
                        error = %error,
                        "attempt ledger failed to persist wire-attempt start"
                    );
                }
                let _ = reply.send(());
            }
            LedgerCommand::Finish {
                attempt_uid,
                finish,
                finished_at_ms,
                reply,
            } => {
                let (provider, model) = in_flight
                    .remove(&attempt_uid)
                    .unwrap_or_else(|| (String::new(), String::new()));
                let outcome = map_outcome(finish.outcome);
                let error = finish.error_summary.as_deref().map(sanitize_error_summary);
                let retry_reason = finish.retry_reason.as_deref().map(sanitize_error_summary);
                let (cost_estimate, billing_unknown) = resolve_billing(
                    pricing.as_ref(),
                    &provider,
                    &model,
                    finish.outcome,
                    finish.http_status,
                    error.as_deref(),
                    finish.input_tokens,
                    finish.input_cached_tokens,
                    finish.output_tokens,
                );
                if let Some(store) = store.as_ref()
                    && let Err(write_err) = store.finish_wire_attempt(FinishWireAttempt {
                        attempt_uid: &attempt_uid,
                        outcome,
                        http_status: finish.http_status,
                        finish_reason: finish.finish_reason.map(finish_reason_label),
                        retry_reason: retry_reason.as_deref(),
                        latency_ms: finish.latency_ms,
                        billing_unknown,
                        error: error.as_deref(),
                        input_tokens: finish.input_tokens,
                        input_cached_tokens: finish.input_cached_tokens,
                        output_tokens: finish.output_tokens,
                        cost_estimate,
                        finished_at_ms,
                    })
                {
                    tracing::warn!(
                        attempt_uid = %attempt_uid,
                        error = %write_err,
                        "attempt ledger failed to persist wire-attempt finish"
                    );
                }
                if let Some(budget) = budget.as_ref() {
                    let actual_tokens = finish
                        .input_tokens
                        .unwrap_or(0)
                        .saturating_add(finish.output_tokens.unwrap_or(0));
                    budget.settle(&attempt_uid, actual_tokens, cost_estimate, billing_unknown);
                }
                let _ = reply.send(());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_billing(
    pricing: Option<&PricingCatalog>,
    provider: &str,
    model: &str,
    outcome: WireAttemptOutcome,
    http_status: Option<u16>,
    error_summary: Option<&str>,
    input_tokens: Option<u64>,
    input_cached_tokens: Option<u64>,
    output_tokens: Option<u64>,
) -> (Option<f64>, bool) {
    if outcome == WireAttemptOutcome::Failure
        && input_tokens.is_none()
        && output_tokens.is_none()
        && is_definitely_unbilled_failure(http_status, error_summary)
    {
        return (None, false);
    }
    if let (Some(pricing), Some(input), Some(output)) = (pricing, input_tokens, output_tokens) {
        let cached = input_cached_tokens.unwrap_or(0);
        return match estimate_cost_usd_with_pricing(pricing, provider, model, input, cached, output)
        {
            Some(cost) => (Some(cost), false),
            None => (None, true),
        };
    }
    (None, true)
}

fn is_definitely_unbilled_failure(http_status: Option<u16>, error_summary: Option<&str>) -> bool {
    matches!(
        http_status,
        Some(400 | 401 | 402 | 403 | 404 | 405 | 409 | 413 | 415 | 422 | 429 | 502 | 503)
    ) || error_summary == Some("http transport connect")
}

fn map_phase(phase: AttemptPhase) -> TranslationAttemptPhase {
    match phase {
        AttemptPhase::Primary => TranslationAttemptPhase::Primary,
        AttemptPhase::Fallback => TranslationAttemptPhase::Fallback,
        AttemptPhase::Repair => TranslationAttemptPhase::Repair,
        AttemptPhase::Qa => TranslationAttemptPhase::Qa,
        AttemptPhase::DoubleCheck => TranslationAttemptPhase::DoubleCheck,
    }
}

fn map_outcome(outcome: WireAttemptOutcome) -> TranslationAttemptOutcome {
    match outcome {
        WireAttemptOutcome::Success => TranslationAttemptOutcome::Success,
        WireAttemptOutcome::Failure => TranslationAttemptOutcome::Failure,
        WireAttemptOutcome::Partial => TranslationAttemptOutcome::Partial,
        WireAttemptOutcome::Cancelled => TranslationAttemptOutcome::Cancelled,
        WireAttemptOutcome::Unknown => TranslationAttemptOutcome::Unknown,
    }
}

fn finish_reason_label(reason: FinishReason) -> &'static str {
    match reason {
        FinishReason::Stop => "stop",
        FinishReason::Length => "length",
        FinishReason::ContentFilter => "content_filter",
        FinishReason::ToolCalls => "tool_calls",
        FinishReason::Unknown => "unknown",
    }
}

fn sanitize_error_summary(raw: &str) -> String {
    const MAX_LEN: usize = 240;
    let collapsed = raw
        .chars()
        .map(|ch| if ch.is_control() { ' ' } else { ch })
        .collect::<String>();
    let trimmed = collapsed.split_whitespace().collect::<Vec<_>>().join(" ");
    if trimmed.len() <= MAX_LEN {
        trimmed
    } else {
        let mut end = MAX_LEN;
        while !trimmed.is_char_boundary(end) {
            end -= 1;
        }
        format!("{}...", &trimmed[..end])
    }
}

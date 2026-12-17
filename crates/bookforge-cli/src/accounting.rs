use std::{
    collections::HashMap,
    future::Future,
    path::PathBuf,
    pin::Pin,
    sync::{
        Arc,
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    thread,
};

use bookforge_core::{progress::now_ms, providers::estimate_cost_usd_with_pricing};
use bookforge_llm::{
    AttemptPhase, FinishReason, LlmError, MockProvider, OpenAiCompatibleProvider,
    WireAttemptFinish, WireAttemptObserver, WireAttemptOutcome, WireAttemptStart,
};
use bookforge_store::{
    BeginWireAttempt, FinishWireAttempt, JobStore, TranslationAttemptOutcome,
    TranslationAttemptPhase,
};
use tokio::sync::oneshot;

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

/// Shared handle to one durable SQLite wire-attempt ledger writer for a single
/// CLI invocation of a job (`translate` or `resume`). Every provider created
/// during the run (primary, repair, fallback, QA, double-check) receives an
/// observer backed by this handle so every actual wire send is recorded before
/// bytes leave the socket and finalized synchronously on completion or drop.
#[derive(Clone)]
pub(crate) struct JobLedgerHandle {
    tx: mpsc::Sender<LedgerCommand>,
    job_id: String,
    invocation_id: String,
    next_seq: Arc<AtomicU64>,
}

impl JobLedgerHandle {
    pub(crate) fn new(db_path: PathBuf, job_id: impl Into<String>) -> Self {
        let job_id = job_id.into();
        let invocation_id = format!("inv_{}_{}", std::process::id(), now_ms());
        let (tx, rx) = mpsc::channel::<LedgerCommand>();
        let thread_job_id = job_id.clone();

        thread::Builder::new()
            .name("bookforge-attempt-ledger".to_string())
            .spawn(move || run_ledger_actor(db_path, thread_job_id, rx))
            .expect("attempt ledger thread should spawn");

        Self {
            tx,
            job_id,
            invocation_id,
            next_seq: Arc::new(AtomicU64::new(1)),
        }
    }

    pub(crate) fn observer(&self, default_phase: AttemptPhase) -> Arc<dyn WireAttemptObserver> {
        Arc::new(JobLedgerObserver {
            handle: self.clone(),
            default_phase,
        })
    }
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

fn run_ledger_actor(db_path: PathBuf, job_id: String, rx: mpsc::Receiver<LedgerCommand>) {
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
    let pricing = crate::cost::load_pricing(None).ok();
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
                let _ = reply.send(());
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn resolve_billing(
    pricing: Option<&bookforge_core::providers::PricingCatalog>,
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

use super::*;
use crate::provider::TokenUsage;
use bookforge_core::finding::QaFindingKind;

pub(super) fn repair_batch_item_limit(target_language: &str) -> usize {
    if target_language.trim().eq_ignore_ascii_case("Toki Pona") {
        1
    } else {
        16
    }
}

enum BatchWorkerResult {
    Provider(Result<BatchTranslationResult, LlmError>),
    StoppedUnfinished,
}

struct BatchWorkerOutput {
    batch: TranslationBatch,
    result: BatchWorkerResult,
    request_status: RequestStatus,
    finish_reason: Option<FinishReason>,
    returned_items: Option<usize>,
    usage: TokenUsage,
    latency_ms: u64,
    max_output_tokens: u32,
    output_escalated: bool,
    next_max_output_tokens: Option<u32>,
    request_permit: Option<AdaptivePermit>,
}

impl BatchWorkerOutput {
    /// The worker stopped before sending a request.
    fn stopped(batch: TranslationBatch, output_escalated: bool) -> Self {
        Self {
            batch,
            result: BatchWorkerResult::StoppedUnfinished,
            request_status: RequestStatus::OtherError,
            finish_reason: None,
            returned_items: None,
            usage: TokenUsage::default(),
            latency_ms: 0,
            max_output_tokens: 0,
            output_escalated,
            next_max_output_tokens: None,
            request_permit: None,
        }
    }

    /// The worker failed before sending a request.
    fn failed_before_request(
        batch: TranslationBatch,
        output_escalated: bool,
        error: LlmError,
        request_permit: Option<AdaptivePermit>,
    ) -> Self {
        Self {
            result: BatchWorkerResult::Provider(Err(error)),
            request_permit,
            ..Self::stopped(batch, output_escalated)
        }
    }
}

struct RepairWorkerOutput {
    batch: TranslationBatch,
    result: Result<BatchTranslationResult, LlmError>,
    finish_reason: Option<FinishReason>,
    returned_items: Option<usize>,
    usage: TokenUsage,
    latency_ms: u64,
    max_output_tokens: u32,
    /// Set when the repair round never reached the provider because the run
    /// was stopped or a control gate closed; the batch keeps its NeedsReview
    /// state instead of counting as an attempted-and-failed repair.
    skipped: bool,
}

impl RepairWorkerOutput {
    fn skipped(batch: TranslationBatch, error: &str) -> Self {
        Self {
            batch,
            result: Err(LlmError::Provider(error.to_string())),
            finish_reason: None,
            returned_items: None,
            usage: TokenUsage::default(),
            latency_ms: 0,
            max_output_tokens: 0,
            skipped: true,
        }
    }
}

struct BatchRequestOutput {
    result: Result<BatchTranslationResult, LlmError>,
    finish_reason: Option<FinishReason>,
    returned_items: Option<usize>,
    usage: TokenUsage,
    /// The allowance actually requested, after the rendered prompt was
    /// measured against the context window and output limits.
    max_output_tokens: u32,
    /// The next larger allowance an escalated retry may request, if any.
    next_max_output_tokens: Option<u32>,
}

/// Provider usage attributed to one segment across every response that
/// covered it: accepted, truncated, rejected, retried, split, and repaired.
#[derive(Default)]
struct SegmentUsage {
    tokens: TokenUsage,
    estimated: bool,
}

impl SegmentUsage {
    fn apply(&self, translation: &mut SegmentTranslation) {
        translation.input_tokens = self.tokens.input;
        translation.input_cached_tokens = self.tokens.cached_input;
        translation.output_tokens = self.tokens.output;
        translation.tokens_estimated = self.estimated;
    }
}

struct InFlightRequestGuard(Arc<AtomicUsize>);

impl InFlightRequestGuard {
    fn start(counter: Arc<AtomicUsize>) -> (Self, usize) {
        let active = counter.fetch_add(1, Ordering::SeqCst) + 1;
        (Self(counter), active)
    }
}

impl Drop for InFlightRequestGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// How often the in-flight watchdog emits `RequestProgress` per batch.
const REQUEST_PROGRESS_HEARTBEAT: Duration = Duration::from_secs(5);

/// One batch request currently being served, as observed by the watchdog.
struct InFlightBatch {
    items: usize,
    started_ms: u64,
    /// Last emitted (items, 5s bucket of elapsed_ms). Emissions are capped:
    /// a batch whose observable state has not changed since its last
    /// heartbeat is skipped.
    last_signature: Option<(usize, u64)>,
}

type InFlightBatches = Arc<std::sync::Mutex<HashMap<String, InFlightBatch>>>;

/// Removes a batch from the watchdog registry when the worker task ends, on
/// any path (success, retry decision, or early return).
struct InFlightBatchGuard {
    registry: InFlightBatches,
    batch_id: String,
}

impl InFlightBatchGuard {
    fn register(registry: &InFlightBatches, batch_id: &str, items: usize) -> Self {
        registry.lock().expect("in-flight batch registry").insert(
            batch_id.to_string(),
            InFlightBatch {
                items,
                started_ms: bookforge_core::progress::now_ms(),
                last_signature: None,
            },
        );
        Self {
            registry: registry.clone(),
            batch_id: batch_id.to_string(),
        }
    }
}

impl Drop for InFlightBatchGuard {
    fn drop(&mut self) {
        self.registry
            .lock()
            .expect("in-flight batch registry")
            .remove(&self.batch_id);
    }
}

/// Between RequestStarted and RequestFinished a live run used to be blind.
/// This watchdog emits a `RequestProgress { batch_id, items, elapsed_ms }`
/// heartbeat every 5 seconds for every in-flight batch so dashboards can show
/// liveness without waiting for the request to finish. Heartbeats are
/// explicitly *not* important events for JSONL flush purposes (see the CLI's
/// `is_important_event`): a periodic event must never force a flush.
fn spawn_request_progress_watchdog(
    registry: InFlightBatches,
    progress: Arc<dyn bookforge_core::ProgressSink>,
) -> WatchdogHandle {
    WatchdogHandle(tokio::spawn(async move {
        let mut ticker = tokio::time::interval(REQUEST_PROGRESS_HEARTBEAT);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The first tick of an interval completes immediately; skip it.
        ticker.tick().await;
        loop {
            ticker.tick().await;
            let mut emissions = Vec::new();
            {
                let mut registry = registry.lock().expect("in-flight batch registry");
                if registry.is_empty() {
                    continue;
                }
                let now = bookforge_core::progress::now_ms();
                for (batch_id, info) in registry.iter_mut() {
                    let elapsed_ms = now.saturating_sub(info.started_ms);
                    let signature = (info.items, elapsed_ms / 5_000);
                    if info.last_signature == Some(signature) {
                        continue;
                    }
                    info.last_signature = Some(signature);
                    emissions.push((batch_id.clone(), info.items, elapsed_ms));
                }
            }
            for (batch_id, items, elapsed_ms) in emissions {
                progress.emit(bookforge_core::ProgressEvent::RequestProgress {
                    batch_id,
                    items,
                    elapsed_ms,
                    timestamp_ms: bookforge_core::progress::now_ms(),
                });
            }
        }
    }))
}

/// Aborts the watchdog whenever the run exits, including the `?` early-return
/// paths. Aborting is safe: the watchdog holds the registry lock only across
/// synchronous code.
struct WatchdogHandle(tokio::task::JoinHandle<()>);

impl Drop for WatchdogHandle {
    fn drop(&mut self) {
        self.0.abort();
    }
}

fn is_transient(err: &LlmError) -> bool {
    match err {
        // 408 and 425 are timing-condition statuses: a later attempt can
        // genuinely succeed, unlike their permanent 4xx neighbours
        // (audit LLM-4).
        LlmError::HttpStatus { status, .. } => {
            *status == 429 || *status == 408 || *status == 425 || *status >= 500
        }
        LlmError::Http(e) => e.is_timeout() || e.is_connect() || e.is_decode() || e.is_body(),
        LlmError::InvalidResponse(message) => is_empty_content_error(message),
        _ => false,
    }
}

/// Upper bound for one batch-level inter-round backoff.
///
/// Batch-level retries sit one layer *above* the provider's own attempt loop:
/// by the time a whole round fails here, the provider has usually already
/// spent its configured attempts honoring its `RetryAfterPolicy` and any
/// `Retry-After` headers internally (headers never surface past
/// `complete`). What this layer can add honestly is spacing between its own
/// rounds on the same cadence — jittered exponential, bounded so a long run
/// still makes progress when an endpoint recovers quickly.
pub(super) const MAX_BATCH_RETRY_BACKOFF_MS: u64 = 8_000;

/// Jittered exponential delay before re-dispatching a failed transient
/// round. Deterministic inputs go in; per-attempt-randomized values come
/// out, so concurrent workers desynchronize instead of retrying in lockstep.
fn transient_retry_delay(attempt_index: usize) -> Duration {
    crate::provider::apply_jitter(
        crate::provider::exponential_delay(attempt_index)
            .min(Duration::from_millis(MAX_BATCH_RETRY_BACKOFF_MS)),
        attempt_index,
    )
}

/// HTTP status carried by an error, if any. Telemetry used to hardcode
/// `status_code = None` at this layer, which made the printed `429s=` counter
/// permanently dead (audit ⚪ group).
pub(super) fn http_status_of_error(error: &LlmError) -> Option<u16> {
    match error {
        LlmError::HttpStatus { status, .. } => Some(*status),
        _ => None,
    }
}

/// Coarse error class for telemetry metrics.
fn provider_error_kind(error: &LlmError) -> bookforge_core::config::ProviderErrorKind {
    use bookforge_core::config::ProviderErrorKind;
    match error {
        LlmError::HttpStatus { status: 429, .. } => ProviderErrorKind::RateLimit,
        LlmError::HttpStatus { status, .. } if *status >= 500 => ProviderErrorKind::Server,
        LlmError::HttpStatus { .. } => ProviderErrorKind::Client,
        LlmError::Http(e) if e.is_timeout() => ProviderErrorKind::Timeout,
        LlmError::Http(_) => ProviderErrorKind::Client,
        LlmError::InvalidResponse(_) | LlmError::Json(_) => ProviderErrorKind::InvalidResponse,
        LlmError::Provider(_) | LlmError::RequestTooLarge(_) | LlmError::BudgetExceeded(_) => {
            ProviderErrorKind::Client
        }
    }
}

/// Per-batch-id bookkeeping so telemetry records real retry counts and the
/// backoff time actually waited, instead of constant zeros.
#[derive(Default)]
pub(super) struct BatchRetryLedger {
    retries_by_batch: HashMap<String, usize>,
    backoff_ms_by_batch: HashMap<String, u64>,
}

impl BatchRetryLedger {
    /// Mark a requeued batch as entering another retry round.
    pub(super) fn record_round(&mut self, batch_id: &str, waited_ms: u64) {
        *self
            .retries_by_batch
            .entry(batch_id.to_string())
            .or_default() += 1;
        *self
            .backoff_ms_by_batch
            .entry(batch_id.to_string())
            .or_default() += waited_ms;
    }

    /// Split children inherit the parent's history; they are continuations
    /// of it, not fresh requests that appeared from nowhere.
    pub(super) fn inherit_history(&mut self, parent_id: &str, child_ids: &[String]) {
        let (retries, backoff) = (
            self.retries_by_batch.get(parent_id).copied().unwrap_or(0),
            self.backoff_ms_by_batch
                .get(parent_id)
                .copied()
                .unwrap_or(0),
        );
        for child in child_ids {
            self.retries_by_batch.insert(child.clone(), retries);
            self.backoff_ms_by_batch.insert(child.clone(), backoff);
        }
    }

    #[cfg(test)]
    pub(super) fn retry_count(&self, batch_id: &str) -> usize {
        self.retries_by_batch.get(batch_id).copied().unwrap_or(0)
    }

    pub(super) fn backoff_ms(&self, batch_id: &str) -> u64 {
        self.backoff_ms_by_batch.get(batch_id).copied().unwrap_or(0)
    }
}

/// Batch failures replicate their error string into every item's persisted
/// segment record; cap the payload body once per batch instead of storing up
/// to an 8 KiB provider dump N times (audit ⚪ group).
pub(super) fn summarize_error_for_items(error: &LlmError) -> String {
    const MAX_PERSISTED_ERROR_CHARS: usize = 400;
    let text = friendly_persisted_error(error);
    if text.chars().count() <= MAX_PERSISTED_ERROR_CHARS {
        return text;
    }
    let truncated: String = text.chars().take(MAX_PERSISTED_ERROR_CHARS).collect();
    format!("{truncated}\u{2026} [error text truncated]")
}

/// The text persisted into `segments.error`. Invalid-response failures keep
/// their raw serde/parse detail in the error chain (progress warnings,
/// telemetry, `tracing::debug!`) but persist a user-facing sentence instead
/// of internals like "missing field `translation` at line 1 column 157".
pub(super) fn friendly_persisted_error(error: &LlmError) -> String {
    match error {
        LlmError::InvalidResponse(message) => {
            tracing::debug!(
                raw = %message,
                "batch failure persisted with friendly invalid-response phrasing; raw detail stays in the error chain"
            );
            crate::validation::friendly_validation_error(message)
        }
        LlmError::Json(error) => {
            tracing::debug!(
                raw = %error,
                "batch failure persisted with friendly invalid-response phrasing; raw detail stays in the error chain"
            );
            crate::validation::friendly_validation_error(&error.to_string())
        }
        other => other.to_string(),
    }
}

/// Friendly phrasing for warning/retry messages that quote the error, without
/// the debug logging the persistence path performs.
pub(super) fn friendly_error_text(error: &LlmError) -> String {
    match error {
        LlmError::InvalidResponse(message) => crate::validation::friendly_validation_error(message),
        LlmError::Json(error) => crate::validation::friendly_validation_error(&error.to_string()),
        other => other.to_string(),
    }
}

/// Structured mirror of the legacy "batch translation block mismatch"
/// summary: one finding per missing/extra/duplicate block id (block_id set so
/// reports can pin the affected blocks) plus the summary message itself with
/// no block attribution. Surfaces that still parse the summary string can
/// call this instead of re-deriving block attribution.
pub fn block_mismatch_findings(
    missing: &[String],
    extra: &[String],
    duplicate: &[String],
    summary: &str,
) -> Vec<EngineFinding> {
    let mut findings = Vec::new();
    for block_id in missing {
        findings.push(
            EngineFinding::new(
                QaFindingKind::BatchBlockMismatch,
                format!("block '{block_id}' is missing from the batch translation"),
            )
            .with_block_id(block_id.clone()),
        );
    }
    for block_id in extra {
        findings.push(
            EngineFinding::new(
                QaFindingKind::BatchBlockMismatch,
                format!("block '{block_id}' was returned by the model but was not requested"),
            )
            .with_block_id(block_id.clone()),
        );
    }
    for block_id in duplicate {
        findings.push(
            EngineFinding::new(
                QaFindingKind::BatchBlockMismatch,
                format!("block '{block_id}' was returned more than once"),
            )
            .with_block_id(block_id.clone()),
        );
    }
    findings.push(EngineFinding::new(
        QaFindingKind::BatchBlockMismatch,
        summary,
    ));
    findings
}

fn is_response_transport_error(err: &LlmError) -> bool {
    matches!(err, LlmError::Http(error) if error.is_decode() || error.is_body())
}

fn is_empty_content_error(message: &str) -> bool {
    message.starts_with("the model produced no content")
}

/// Batch-level attempts a connection failure always gets. The request never
/// reached the provider, so a retry costs nothing; with the one attempt the
/// default profile allows, a momentary TLS or connect hiccup used to fail
/// every item of the batch.
const CONNECT_ERROR_MIN_ATTEMPTS: usize = 3;

fn transient_batch_attempt_limit(configured_limit: usize, error: &LlmError) -> usize {
    let configured_limit = configured_limit.max(1);
    if matches!(error, LlmError::Http(error) if error.is_connect()) {
        configured_limit.max(CONNECT_ERROR_MIN_ATTEMPTS)
    } else if is_response_transport_error(error)
        || matches!(error, LlmError::InvalidResponse(message) if is_empty_content_error(message))
    {
        configured_limit.max(2)
    } else {
        configured_limit
    }
}

fn should_bisect_transient_batch(error: &LlmError) -> bool {
    is_response_transport_error(error)
        || matches!(error, LlmError::InvalidResponse(message) if is_empty_content_error(message))
}

/// Whether the output a batch is expected to produce implies a generation
/// time beyond the latency-planning share of the configured timeout.
///
/// Judged on the planner's own expected-output estimate, not on the
/// request's truncation budget, which runs three to five times larger.
/// Pairing that budget with the throughput floor split every batch the
/// planner had just sized to fit: one book's 114 planned batches went out as
/// 376 requests of about two paragraphs each, and the repeated prompt
/// scaffold more than doubled input tokens. The budget itself is unchanged,
/// and the provider extends the timeout of any request whose budget needs it.
fn latency_split_warranted(
    batch: &TranslationBatch,
    reasoning: bool,
    timeout_seconds: u64,
) -> bool {
    let expected = expected_batch_output_tokens(batch.mode, &batch.items);
    // Visible reasoning is generated ahead of the answer, at the same rate.
    let expected = if reasoning {
        expected.saturating_mul(3)
    } else {
        expected
    };
    crate::latency::expected_generation_seconds(u32::try_from(expected).unwrap_or(u32::MAX))
        > crate::latency::PLANNING_TIMEOUT_SHARE
            * f64::from(u32::try_from(timeout_seconds).unwrap_or(u32::MAX))
}

pub fn collect_repair_items(result: &BatchTranslationResult) -> Vec<TranslationBatchItem> {
    result
        .failures
        .iter()
        .map(|f| TranslationBatchItem {
            item_id: f.item_id.clone(),
            segment_id: f.segment_id.clone(),
            // Repair items don't participate in the sliding-context fence
            // — they're JSON-syntax fixups, not new translation work. The
            // sentinel empty section_id is intentional and safe; the
            // batch driver never awaits context for Repair-kind batches.
            section_id: bookforge_core::ir::SectionId(String::new()),
            block_id: bookforge_core::ir::BlockId(String::new()),
            ordinal: 0,
            kind: String::new(),
            source_text: String::new(),
            text_runs: Vec::new(),
            protected_spans: Vec::new(),
            required_markers: Vec::new(),
            checksum: String::new(),
        })
        .collect()
}

/// Publish Failed status for each segment in a batch that hit a terminal
/// error. This unblocks the sliding-context fence so downstream batches
/// don't deadlock waiting on a segment that will never succeed.
fn unblock_fence_for_batch_failure(
    registry: Option<&crate::scheduler::ContextRegistry>,
    segments_by_id: &HashMap<&str, &Segment>,
    items: &[TranslationBatchItem],
) {
    let Some(registry) = registry else { return };
    let mut seen = std::collections::HashSet::<String>::new();
    for item in items {
        if !seen.insert(item.segment_id.0.clone()) {
            continue;
        }
        if let Some(segment) = segments_by_id.get(item.segment_id.0.as_str()) {
            registry.pre_populate_text(segment, String::new(), SegmentStatus::Failed);
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub async fn translate_batches_with_callback<P, F>(
    provider: P,
    batches: Vec<TranslationBatch>,
    segments: &[Segment],
    config: &TranslationRunConfig,
    telemetry: Arc<TelemetryLog>,
    rate_controller: Option<Arc<ProviderRateController>>,
    batch_sizer: Option<&mut BatchSizer>,
    progress: Arc<dyn bookforge_core::ProgressSink>,
    finalized_tx: Option<mpsc::Sender<SegmentTranslation>>,
    on_segment: F,
) -> Result<Vec<SegmentTranslation>, LlmError>
where
    P: LlmProvider,
    F: FnMut(&SegmentTranslation) -> Result<(), LlmError>,
{
    translate_batches_with_control(
        provider,
        batches,
        segments,
        config,
        telemetry,
        rate_controller,
        batch_sizer,
        progress,
        finalized_tx,
        on_segment,
        |_| Ok(()),
    )
    .await
}

#[allow(clippy::too_many_arguments)]
pub async fn translate_batches_with_control<P, F, C>(
    provider: P,
    batches: Vec<TranslationBatch>,
    segments: &[Segment],
    config: &TranslationRunConfig,
    telemetry: Arc<TelemetryLog>,
    rate_controller: Option<Arc<ProviderRateController>>,
    mut batch_sizer: Option<&mut BatchSizer>,
    progress: Arc<dyn bookforge_core::ProgressSink>,
    finalized_tx: Option<mpsc::Sender<SegmentTranslation>>,
    mut on_segment: F,
    mut on_control_boundary: C,
) -> Result<Vec<SegmentTranslation>, LlmError>
where
    P: LlmProvider,
    F: FnMut(&SegmentTranslation) -> Result<(), LlmError>,
    C: FnMut(&PauseSignal) -> Result<(), LlmError>,
{
    let library = Arc::new(PromptLibrary::global().clone());
    let provider = Arc::new(provider);
    let validate_source_copy = crate::validation::should_validate_source_copy(
        &config.provider,
        config.source_language.as_deref(),
        &config.target_language,
    );
    let section_titles = Arc::new(
        segments
            .iter()
            .filter_map(|segment| {
                segment
                    .metadata
                    .section_title
                    .as_ref()
                    .map(|title| (segment.id.0.clone(), title.clone()))
            })
            .collect::<HashMap<_, _>>(),
    );
    let config = Arc::new(config.clone());
    let pause_signal = config.pause_signal.clone();
    let initial_concurrency = config.scheduler.concurrency.max(1);
    let request_limiter = Arc::new(AdaptiveLimiter::new_with_bounds(
        initial_concurrency,
        1,
        Semaphore::MAX_PERMITS,
        Duration::ZERO,
        Some(progress.clone()),
    ));
    let active_requests = Arc::new(AtomicUsize::new(0));
    let in_flight_batches: InFlightBatches = Arc::new(std::sync::Mutex::new(HashMap::new()));
    let _watchdog = spawn_request_progress_watchdog(in_flight_batches.clone(), progress.clone());

    let all_items: HashMap<String, TranslationBatchItem> = batches
        .iter()
        .flat_map(|b| b.items.iter())
        .map(|item| (item.item_id.clone(), item.clone()))
        .collect();

    // Sliding-context fence (PR5): publish per-segment as soon as all of a
    // segment's blocks have arrived from one or more batches. We buffer
    // per-segment blocks until the count matches the expected block count,
    // then push the joined text into the context registry so later batches
    // can read it as prior context.
    // Borrowed, not cloned: every `Segment` here used to be deep-copied with
    // its full source payload just to key a lookup map (audit LLM-18). The
    // input slice outlives this whole function body and is never moved, so
    // references are enough.
    let segments_by_id: HashMap<&str, &Segment> =
        segments.iter().map(|s| (s.id.0.as_str(), s)).collect();
    let segment_block_expected: HashMap<String, usize> = segments
        .iter()
        .map(|s| (s.id.0.clone(), s.block_ids.len()))
        .collect();
    let mut pending_segment_translations: HashMap<String, SegmentTranslation> = HashMap::new();
    // Usage is recorded for every provider response, including truncated,
    // rejected, retried and repaired ones, and applied to each segment when it
    // is published. Accepted-result usage alone hid billed failures.
    let mut usage_by_segment: HashMap<String, SegmentUsage> = HashMap::new();
    let mut incrementally_finalized_segment_ids = std::collections::HashSet::<String>::new();

    let mut all_results: Vec<BatchTranslationResult> = Vec::new();
    let mut single_invalid_attempts_by_item: HashMap<String, usize> = HashMap::new();
    let mut transient_attempts_by_item: HashMap<String, usize> = HashMap::new();
    let mut escalated_output_tokens_by_item: HashMap<String, u32> = HashMap::new();
    let mut compact_retry_attempts_by_item: HashMap<String, usize> = HashMap::new();
    let mut truncation_alert = TruncationAlertState::default();
    let mut retry_ledger = BatchRetryLedger::default();
    let mut completed_requests_by_batch: HashMap<String, usize> = HashMap::new();
    let mut stop_dispatch = false;
    let mut unattempted_segment_ids: std::collections::HashSet<String> =
        std::collections::HashSet::new();
    let mut runtime_sizer: Option<(u64, bool, BatchSizer)> = None;
    let mut repartitioned_revision: Option<u64> = None;

    // The old `for _round in 0..max_rounds` wrapper here was vestigial
    // (audit LLM-17 / dead-code rollup): the dispatch/join loop below always
    // drained `pending_queue` — including everything it requeued mid-round —
    // before exiting, so a second outer round could never see work and the
    // loop ran at most once by construction.
    {
        // Spawn one task per queued batch, but gate provider calls below with
        // request_semaphore. Context waiters must not consume provider
        // concurrency, otherwise a split prerequisite batch can be stranded
        // behind later batches that are waiting for its context.
        let mut pending_queue: VecDeque<TranslationBatch> = batches.into_iter().collect();
        let mut tasks = JoinSet::<BatchWorkerOutput>::new();

        while (!pending_queue.is_empty() && !stop_dispatch) || !tasks.is_empty() {
            while !pending_queue.is_empty() && !stop_dispatch {
                if let Some(signal) = pause_signal.as_ref() {
                    on_control_boundary(signal)?;
                    match signal.state() {
                        PauseState::Running => {}
                        PauseState::Paused => break,
                        PauseState::Stopped => {
                            stop_dispatch = true;
                            break;
                        }
                    }
                }

                let runtime_snapshot = config
                    .runtime_settings
                    .as_ref()
                    .map(|receiver| receiver.borrow().clone());
                if let Some(runtime) = runtime_snapshot.as_ref() {
                    if request_limiter.current() != runtime.concurrency {
                        request_limiter.set_target(runtime.concurrency.max(1), "runtime_config");
                    }
                    if runtime.revision > 0
                        && runtime_sizer
                            .as_ref()
                            .is_none_or(|(revision, _, _)| *revision != runtime.revision)
                    {
                        runtime_sizer = Some((
                            runtime.revision,
                            runtime.batch.adaptive_sizing,
                            BatchSizer::with_progress(
                                runtime.batch.target_tokens,
                                runtime.batch.max_items,
                                progress.clone(),
                            ),
                        ));
                    }
                    if runtime.revision > 0
                        && repartitioned_revision != Some(runtime.revision)
                        && let Some((_, _, sizer)) = runtime_sizer.as_ref()
                    {
                        repartition_pending_batches(
                            &mut pending_queue,
                            sizer,
                            Some(config.as_ref()),
                            runtime.revision,
                        );
                        repartitioned_revision = Some(runtime.revision);
                    }
                }

                let dispatch_concurrency = runtime_snapshot
                    .as_ref()
                    .map(|runtime| runtime.concurrency)
                    .unwrap_or(config.scheduler.concurrency)
                    .max(1);
                if tasks.len() >= dispatch_concurrency {
                    break;
                }

                let Some(batch) = pending_queue.pop_front() else {
                    break;
                };
                let pending_output_override =
                    take_batch_output_override(&mut escalated_output_tokens_by_item, &batch);
                let active_sizer = runtime_sizer
                    .as_ref()
                    .map(|(_, _, sizer)| sizer)
                    .or(batch_sizer.as_deref());
                let mut normalized =
                    normalize_batch_for_current_sizer(batch, active_sizer, Some(config.as_ref()));
                if let Some(output_override) = pending_output_override {
                    for part in &normalized {
                        set_batch_output_override(
                            &mut escalated_output_tokens_by_item,
                            part,
                            output_override,
                        );
                    }
                }
                let batch = normalized.remove(0);
                let output_override =
                    take_batch_output_override(&mut escalated_output_tokens_by_item, &batch);
                // Latency-aware request shaping (#3a): before dispatching,
                // check that the batch's expected output implies a
                // generation time that fits under the effective timeout. If
                // not, prefer splitting — the same bisection the invalid-
                // response path uses — instead of sending a request that can
                // only succeed by luck. Escalated retries carry an explicit
                // output override and are exempt; single-item batches cannot
                // split and keep their budget (the provider's per-request
                // timeout extension covers them).
                if output_override.is_none()
                    && batch.items.len() > 1
                    && let Some(timeout_seconds) = configured_timeout_seconds(Some(config.as_ref()))
                    && latency_split_warranted(&batch, provider.is_reasoning(), timeout_seconds)
                {
                    let split = split_batch_with_config(&batch, Some(config.as_ref()));
                    if split.len() == 2 {
                        progress.emit(bookforge_core::ProgressEvent::BatchSplit {
                            batch_id: batch.id.clone(),
                            left_items: split[0].items.len(),
                            right_items: split[1].items.len(),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                    }
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "batch_latency_split".to_string(),
                        message: format!(
                            "batch {} output budget implies a generation time beyond 80% of the {}s timeout; splitting before dispatch",
                            batch.id, timeout_seconds
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    // Children go to the front, ahead of any sibling pieces
                    // the sizer repack already queued, preserving document
                    // order within the section.
                    for extra in normalized.into_iter().rev() {
                        pending_queue.push_front(extra);
                    }
                    for part in split.into_iter().rev() {
                        pending_queue.push_front(part);
                    }
                    continue;
                }
                let compact_retry_attempt = batch
                    .items
                    .iter()
                    .filter_map(|item| compact_retry_attempts_by_item.get(&item.item_id).copied())
                    .max()
                    .unwrap_or(0);
                for extra in normalized.into_iter().rev() {
                    pending_queue.push_front(extra);
                }
                progress.emit(bookforge_core::ProgressEvent::BatchQueued {
                    batch_id: batch.id.clone(),
                    item_count: batch.items.len(),
                    timestamp_ms: bookforge_core::progress::now_ms(),
                });

                let provider = provider.clone();
                let library = library.clone();
                let config = config.clone();
                let runtime_settings = config.runtime_settings.clone();
                let rate_controller = rate_controller.clone();
                let progress = progress.clone();
                let request_limiter = request_limiter.clone();
                let section_titles = section_titles.clone();
                let pause_signal = pause_signal.clone();
                let active_requests = active_requests.clone();
                let in_flight_batches = in_flight_batches.clone();

                tasks.spawn(async move {
                    let output_escalated = output_override.is_some();
                    // Strict context must be awaited before any permit is
                    // held (waiters would starve prerequisite batches);
                    // best-effort context is snapshotted after permits so
                    // earlier batches have had time to publish.
                    let strict_context_pairs = if config.context.strict {
                        Some(context_pairs_for_batch(&batch, &config).await)
                    } else {
                        None
                    };
                    if let Some(signal) = pause_signal.as_ref()
                        && signal.wait_until_running_or_stopped().await == PauseState::Stopped
                    {
                        return BatchWorkerOutput::stopped(batch, output_escalated);
                    }
                    let request_permit = loop {
                        if let Some(receiver) = runtime_settings.as_ref() {
                            let target = receiver.borrow().concurrency.max(1);
                            if request_limiter.current() != target {
                                request_limiter.set_target(target, "runtime_config");
                            }
                        }
                        if let Some(signal) = pause_signal.as_ref()
                            && signal.wait_until_running_or_stopped().await == PauseState::Stopped
                        {
                            return BatchWorkerOutput::stopped(batch, output_escalated);
                        }
                        match request_limiter.try_acquire() {
                            Ok(permit) => break permit,
                            Err(TryAcquireError::NoPermits) => {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                            Err(TryAcquireError::Closed) => {
                                return BatchWorkerOutput::failed_before_request(
                                    batch,
                                    output_escalated,
                                    LlmError::Provider(
                                        "batch request semaphore closed".to_string(),
                                    ),
                                    None,
                                );
                            }
                        }
                    };

                    let adaptive_concurrency = runtime_settings
                        .as_ref()
                        .map(|receiver| receiver.borrow().adaptive_concurrency)
                        // Existing library callers express the enabled state by
                        // supplying a controller and no runtime receiver.
                        .unwrap_or_else(|| rate_controller.is_some());
                    let permit = match rate_controller.as_ref().filter(|_| adaptive_concurrency) {
                        Some(controller) => match acquire_unless_stopped(
                            controller.acquire(),
                            pause_signal.as_ref(),
                        )
                        .await
                        {
                            None => return BatchWorkerOutput::stopped(batch, output_escalated),
                            Some(Ok(permit)) => Some(permit),
                            Some(Err(_)) => {
                                return BatchWorkerOutput::failed_before_request(
                                    batch,
                                    output_escalated,
                                    LlmError::Provider(
                                        "adaptive concurrency limiter closed".to_string(),
                                    ),
                                    Some(request_permit),
                                );
                            }
                        },
                        None => None,
                    };
                    // A pause that began while this worker waited for its
                    // permit must hold the request; a stop must abandon it.
                    if let Some(signal) = pause_signal.as_ref()
                        && signal.wait_until_running_or_stopped().await == PauseState::Stopped
                    {
                        return BatchWorkerOutput::stopped(batch, output_escalated);
                    }

                    let mut effective_config = config.as_ref().clone();
                    if let Some(receiver) = runtime_settings.as_ref() {
                        let runtime = receiver.borrow().clone();
                        effective_config.scheduler.concurrency = runtime.concurrency.max(1);
                        effective_config.batch_max_output_tokens = runtime.batch_max_output_tokens;
                        effective_config.runtime_settings = Some(runtime.frozen_receiver());
                    }
                    let config = Arc::new(effective_config);

                    let context_pairs = match strict_context_pairs {
                        Some(pairs) => pairs,
                        None => context_pairs_for_batch(&batch, &config).await,
                    };

                    let started = std::time::Instant::now();
                    let is_reasoning = provider.is_reasoning();
                    let default_max_output_tokens =
                        capped_batch_max_output_tokens(&batch, &config, is_reasoning);
                    let requested_max_output_tokens =
                        output_override.unwrap_or(default_max_output_tokens);

                    let request_id = format!("batch_{}", batch.id);
                    let (runtime_config_revision, provider_max_attempts) =
                        config.request_runtime_metadata();
                    let (_in_flight, active_request_count) =
                        InFlightRequestGuard::start(active_requests);
                    let _in_flight_batch = InFlightBatchGuard::register(
                        &in_flight_batches,
                        &batch.id,
                        batch.items.len(),
                    );
                    // The final allowance is known only once the prompt is
                    // rendered and measured, so the request is announced then.
                    let announce_request = |max_output_tokens: u32| {
                        let effective_timeout_seconds = configured_timeout_seconds(Some(
                            config.as_ref(),
                        ))
                        .and_then(|configured| {
                            crate::latency::effective_request_timeout_seconds(
                                configured,
                                Some(max_output_tokens),
                            )
                        });
                        progress.emit(bookforge_core::ProgressEvent::RequestStarted {
                            request_id: request_id.clone(),
                            batch_id: Some(batch.id.clone()),
                            segment_id: None,
                            provider: Some(config.provider.clone()),
                            model: Some(config.model.clone()),
                            prompt_template: None,
                            items: batch.items.len(),
                            estimated_input_tokens: batch.token_estimate,
                            max_output_tokens: Some(max_output_tokens),
                            active_requests: active_request_count,
                            target_concurrency: config.scheduler.concurrency,
                            runtime_config_revision,
                            provider_max_attempts,
                            effective_timeout_seconds,
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                    };

                    let attempt = translate_one_batch_with_evidence(
                        provider.clone(),
                        library.clone(),
                        batch.clone(),
                        BatchTranslationRequest {
                            config: &config,
                            max_output_tokens_override: Some(requested_max_output_tokens),
                            context_pairs,
                            validate_source_copy,
                            section_titles: &section_titles,
                            compact_retry_attempt,
                        },
                        announce_request,
                    )
                    .await;
                    let latency_ms = started.elapsed().as_millis() as u64;
                    let max_output_tokens = attempt.max_output_tokens;
                    // A reasoning model shares its allowance between thinking
                    // and the answer, so a single item may grow it repeatedly
                    // up to the ceiling before compact recovery; other
                    // batches escalate once and then split.
                    let next_max_output_tokens = (!output_escalated
                        || (batch.items.len() == 1 && is_reasoning))
                        .then_some(attempt.next_max_output_tokens)
                        .flatten();

                    let request_status = request_status_for_controller(&attempt.result);

                    drop(permit);
                    BatchWorkerOutput {
                        batch,
                        result: BatchWorkerResult::Provider(attempt.result),
                        request_status,
                        finish_reason: attempt.finish_reason,
                        returned_items: attempt.returned_items,
                        usage: attempt.usage,
                        latency_ms,
                        max_output_tokens,
                        output_escalated,
                        next_max_output_tokens,
                        request_permit: Some(request_permit),
                    }
                });
            }

            if tasks.is_empty() {
                if stop_dispatch || pending_queue.is_empty() {
                    continue;
                }
                if let Some(signal) = pause_signal.as_ref()
                    && signal.state() == PauseState::Paused
                    && wait_for_batch_resume_or_stop(signal, &mut on_control_boundary).await?
                        == PauseState::Stopped
                {
                    stop_dispatch = true;
                }
                continue;
            }

            let joined = match pause_signal.as_ref() {
                Some(signal) if signal.state() == PauseState::Paused => {
                    tokio::select! {
                        joined = tasks.join_next() => joined,
                        state = wait_for_batch_resume_or_stop(signal, &mut on_control_boundary) => {
                            if state? == PauseState::Stopped {
                                stop_dispatch = true;
                            }
                            tasks.join_next().await
                        }
                    }
                }
                _ => tasks.join_next().await,
            };
            let Some(joined) = joined else {
                continue;
            };
            let BatchWorkerOutput {
                batch,
                result,
                request_status,
                finish_reason,
                returned_items,
                usage,
                latency_ms,
                max_output_tokens,
                output_escalated,
                next_max_output_tokens,
                request_permit,
            } = joined
                .map_err(|err| LlmError::Provider(format!("batch worker task failed: {err}")))?;

            if let Some(signal) = pause_signal.as_ref() {
                on_control_boundary(signal)?;
                if signal.state() == PauseState::Stopped {
                    stop_dispatch = true;
                }
            }
            drop(request_permit);

            let result = match result {
                BatchWorkerResult::Provider(Err(LlmError::BudgetExceeded(_))) => {
                    stop_dispatch = true;
                    unattempted_segment_ids
                        .extend(batch.items.iter().map(|item| item.segment_id.0.clone()));
                    unblock_fence_for_batch_failure(
                        config.context_registry.as_deref(),
                        &segments_by_id,
                        &batch.items,
                    );
                    continue;
                }
                BatchWorkerResult::Provider(result) => result,
                BatchWorkerResult::StoppedUnfinished => {
                    stop_dispatch = true;
                    unattempted_segment_ids
                        .extend(batch.items.iter().map(|item| item.segment_id.0.clone()));
                    unblock_fence_for_batch_failure(
                        config.context_registry.as_deref(),
                        &segments_by_id,
                        &batch.items,
                    );
                    continue;
                }
            };
            record_batch_usage(&batch, usage, &mut usage_by_segment);
            let recorded_status =
                batch_request_metric_status(&result, batch.items.len(), returned_items);
            let recorded_finish_reason =
                finish_reason.map(|reason| finish_reason_label(reason).to_string());
            let recorded_status_code = result.as_ref().err().and_then(http_status_of_error);
            // Additive: 0 on a batch's first request, 1 on each repeat of it, so
            // summing events counts retries once. A split child starts its own
            // series; the ledger keeps the inherited history for backoff.
            let completed_requests = completed_requests_by_batch
                .entry(batch.id.clone())
                .or_insert(0usize);
            let recorded_retry_count = usize::from(*completed_requests > 0);
            *completed_requests += 1;
            let recorded_backoff_ms = retry_ledger.backoff_ms(&batch.id);
            let recorded_error_kind = result.as_ref().err().map(provider_error_kind);

            progress.emit(bookforge_core::ProgressEvent::RequestFinished {
                request_id: format!("batch_{}", batch.id),
                batch_id: Some(batch.id.clone()),
                segment_id: None,
                status: recorded_status.clone(),
                latency_ms,
                status_code: recorded_status_code,
                finish_reason: recorded_finish_reason.clone(),
                retry_count: recorded_retry_count,
                input_tokens: usage.input,
                output_tokens: usage.output,
                error_kind: result.as_ref().err().map(|e| format!("{e:?}")),
                timestamp_ms: bookforge_core::progress::now_ms(),
            });

            telemetry.record(ProviderRequestMetric {
                request_id: format!("batch_{}", batch.id),
                batch_id: Some(batch.id.clone()),
                provider: config.provider.clone(),
                model: config.model.clone(),
                profile: config.profile.namespace_str().to_string(),
                items: batch.items.len(),
                estimated_input_tokens: batch.token_estimate,
                max_output_tokens: Some(max_output_tokens),
                input_tokens: usage.input,
                output_tokens: usage.output,
                latency_ms,
                finish_reason: recorded_finish_reason,
                status: recorded_status,
                status_code: recorded_status_code,
                retry_count: recorded_retry_count,
                backoff_ms: recorded_backoff_ms,
                error_kind: recorded_error_kind,
            });

            let adaptive_concurrency = config
                .runtime_settings
                .as_ref()
                .map(|receiver| receiver.borrow().adaptive_concurrency)
                .unwrap_or_else(|| rate_controller.is_some());
            if let Some(controller) = rate_controller.as_ref().filter(|_| adaptive_concurrency) {
                controller.observe(request_status, latency_ms);
            }

            match result {
                Ok(batch_result) => {
                    for item in &batch.items {
                        compact_retry_attempts_by_item.remove(&item.item_id);
                    }
                    truncation_alert.observe_resolved();
                    if let Some(sizer) =
                        adaptive_sizer_mut(&mut runtime_sizer, batch_sizer.as_deref_mut())
                    {
                        sizer.on_success_for_mode(batch.mode, latency_ms);
                    }
                    // Publish completed segments to the context registry as
                    // soon as all of their blocks have landed. Repair batches
                    // don't participate (they're fixing prior translations,
                    // not producing new ones — and they carry the sentinel
                    // empty section_id).
                    if batch.kind == BatchKind::Translation {
                        for item in &batch_result.translations {
                            let key = item.segment_id.0.clone();
                            let Some(source_item) = all_items.get(item.item_id.as_str()) else {
                                continue;
                            };
                            let Some(segment) = segments_by_id.get(key.as_str()) else {
                                continue;
                            };
                            let entry = pending_segment_translations
                                .entry(key.clone())
                                .or_insert_with(|| SegmentTranslation {
                                    segment_id: segment.id.clone(),
                                    ordinal: segment.ordinal,
                                    block_ids: segment.block_ids.clone(),
                                    blocks: Vec::new(),
                                    checksum: segment.checksum.clone(),
                                    status: SegmentStatus::Succeeded,
                                    template: "batch".to_string(),
                                    error: None,
                                    input_tokens: None,
                                    input_cached_tokens: None,
                                    output_tokens: None,
                                    tokens_estimated: false,
                                    findings: Vec::new(),
                                });
                            add_usage(entry, item);
                            if let Some(warning) = &item.warning {
                                append_translation_error(entry, warning);
                            }
                            if !entry
                                .blocks
                                .iter()
                                .any(|block| block.block_id == source_item.block_id)
                            {
                                entry.blocks.push(BlockTranslation {
                                    block_id: source_item.block_id.clone(),
                                    text: item.text.clone(),
                                });
                            }
                            let expected = segment_block_expected
                                .get(&key)
                                .copied()
                                .unwrap_or(usize::MAX);
                            if entry.blocks.len() >= expected {
                                let mut completed = pending_segment_translations
                                    .remove(&key)
                                    .expect("completed segment accumulator");
                                let (blocks, missing, extra, duplicate) = order_blocks_by_segment(
                                    &completed.block_ids,
                                    std::mem::take(&mut completed.blocks),
                                );
                                if missing.is_empty() && extra.is_empty() && duplicate.is_empty() {
                                    completed.blocks = blocks;
                                    if let Some(usage) = usage_by_segment.get(&key) {
                                        usage.apply(&mut completed);
                                    }
                                    if let Some(registry) = config.context_registry.as_deref() {
                                        let joined = completed
                                            .blocks
                                            .iter()
                                            .map(|block| block.text.as_str())
                                            .collect::<Vec<_>>()
                                            .join("\n\n");
                                        registry.pre_populate_text(
                                            segment,
                                            joined,
                                            SegmentStatus::Succeeded,
                                        );
                                    }
                                    if let Some(ref tx) = finalized_tx {
                                        tx.send(completed.clone()).await.map_err(|_| {
                                            LlmError::Provider(
                                                "finalized segment channel closed".to_string(),
                                            )
                                        })?;
                                    }
                                    on_segment(&completed)?;
                                    incrementally_finalized_segment_ids.insert(key);
                                }
                            }
                        }
                        // Failures must also unblock the fence so downstream
                        // batches don't deadlock waiting on a segment that
                        // will never publish a Succeeded entry.
                        if let Some(registry) = config.context_registry.as_deref() {
                            for failure in &batch_result.failures {
                                if let Some(segment) =
                                    segments_by_id.get(failure.segment_id.0.as_str())
                                {
                                    registry.pre_populate_text(
                                        segment,
                                        String::new(),
                                        SegmentStatus::Failed,
                                    );
                                }
                            }
                        }
                    }
                    all_results.push(batch_result);
                }
                Err(ref error) if is_transient(error) && batch.kind == BatchKind::Translation => {
                    truncation_alert.observe_resolved();
                    let attempts =
                        increment_batch_item_attempts(&mut transient_attempts_by_item, &batch);
                    let attempt_limit =
                        transient_batch_attempt_limit(config.scheduler.max_attempts, error);
                    if attempts < attempt_limit {
                        // Space rounds out instead of hammering an already
                        // unhappy endpoint back-to-back (audit LLM-4).
                        let waited = transient_retry_delay(attempts - 1);
                        tokio::time::sleep(waited).await;
                        retry_ledger.record_round(&batch.id, waited.as_millis() as u64);
                        progress.emit(bookforge_core::ProgressEvent::Warning {
                            kind: "batch_transient_retry".to_string(),
                            message: format!(
                                "batch {} transient error on attempt {}; retrying in {:?}: {error}",
                                batch.id, attempts, waited
                            ),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                        pending_queue.push_back(batch);
                    } else if batch.items.len() > 1 && should_bisect_transient_batch(error) {
                        if let Some(sizer) =
                            adaptive_sizer_mut(&mut runtime_sizer, batch_sizer.as_deref_mut())
                        {
                            sizer.on_invalid_json_for_mode(batch.mode);
                        }
                        for item in &batch.items {
                            transient_attempts_by_item.remove(&item.item_id);
                        }
                        // Bisection also fires fresh requests at the same
                        // struggling endpoint; give it the same breathing
                        // room as a plain retry round.
                        let waited = transient_retry_delay(attempts - 1);
                        tokio::time::sleep(waited).await;
                        let split = split_batch_with_config(&batch, Some(config.as_ref()));
                        let child_ids: Vec<String> =
                            split.iter().map(|part| part.id.clone()).collect();
                        retry_ledger.inherit_history(&batch.id, &child_ids);
                        if split.len() == 2 {
                            progress.emit(bookforge_core::ProgressEvent::BatchSplit {
                                batch_id: batch.id.clone(),
                                left_items: split[0].items.len(),
                                right_items: split[1].items.len(),
                                timestamp_ms: bookforge_core::progress::now_ms(),
                            });
                        }
                        progress.emit(bookforge_core::ProgressEvent::Warning {
                            kind: "batch_transient_split".to_string(),
                            message: format!(
                                "batch {} still failed after {} transient attempts; splitting (waited {:?}): {error}",
                                batch.id, attempts, waited
                            ),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                        pending_queue.extend(split);
                    } else {
                        progress.emit(bookforge_core::ProgressEvent::Warning {
                            kind: "batch_transient_exhausted".to_string(),
                            message: format!(
                                "batch {} failed after {} transient attempts: {error}",
                                batch.id, attempts
                            ),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                        unblock_fence_for_batch_failure(
                            config.context_registry.as_deref(),
                            &segments_by_id,
                            &batch.items,
                        );
                        // One compact summary per failure, reused for every
                        // item — not an 8 KiB provider dump per segment row.
                        let persisted_error = summarize_error_for_items(error);
                        all_results.push(BatchTranslationResult {
                            batch_id: batch.id.clone(),
                            translations: Vec::new(),
                            failures: batch
                                .items
                                .iter()
                                .map(|item| BatchItemFailure {
                                    item_id: item.item_id.clone(),
                                    segment_id: item.segment_id.clone(),
                                    error: persisted_error.clone(),
                                    input_tokens: None,
                                    input_cached_tokens: None,
                                    output_tokens: None,
                                    tokens_estimated: false,
                                    findings: Vec::new(),
                                })
                                .collect(),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                    }
                }
                Err(LlmError::RequestTooLarge(_)) if batch.items.len() > 1 => {
                    // Nothing was sent: the rendered prompt left no output
                    // allowance. Smaller halves carry less prompt.
                    let split = split_batch_with_config(&batch, Some(config.as_ref()));
                    if split.len() == 2 {
                        progress.emit(bookforge_core::ProgressEvent::BatchSplit {
                            batch_id: batch.id.clone(),
                            left_items: split[0].items.len(),
                            right_items: split[1].items.len(),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                    }
                    pending_queue.extend(split);
                }
                Err(LlmError::InvalidResponse(_))
                    if batch.kind == BatchKind::Translation
                        && request_status == RequestStatus::Truncated
                        && batch.items.len() == 1
                        && (!provider.is_reasoning() || next_max_output_tokens.is_none())
                        && batch
                            .items
                            .iter()
                            .filter_map(|item| {
                                compact_retry_attempts_by_item.get(&item.item_id).copied()
                            })
                            .max()
                            .unwrap_or(0)
                            < 3 =>
                {
                    let attempt = batch
                        .items
                        .iter()
                        .filter_map(|item| {
                            compact_retry_attempts_by_item.get(&item.item_id).copied()
                        })
                        .max()
                        .unwrap_or(0)
                        .saturating_add(1);
                    for item in &batch.items {
                        compact_retry_attempts_by_item.insert(item.item_id.clone(), attempt);
                    }
                    set_batch_output_override(
                        &mut escalated_output_tokens_by_item,
                        &batch,
                        max_output_tokens,
                    );
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "single_item_batch_compact_retry".to_string(),
                        message: format!(
                            "single-item batch {} exhausted max_output_tokens {}; compact anti-repetition retry {attempt}/3",
                            batch.id, max_output_tokens,
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    pending_queue.push_back(batch);
                }
                Err(LlmError::InvalidResponse(_))
                    if batch.kind == BatchKind::Translation
                        && request_status == RequestStatus::Truncated
                        && (!output_escalated
                            || (batch.items.len() == 1 && provider.is_reasoning()))
                        && next_max_output_tokens.is_some() =>
                {
                    let next_max_output_tokens =
                        next_max_output_tokens.expect("checked Some above");
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "batch_truncation_escalated_retry".to_string(),
                        message: format!(
                            "batch {} exhausted max_output_tokens {}; retrying with {} before splitting or compact recovery",
                            batch.id, max_output_tokens, next_max_output_tokens
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    set_batch_output_override(
                        &mut escalated_output_tokens_by_item,
                        &batch,
                        next_max_output_tokens,
                    );
                    pending_queue.push_back(batch);
                }
                Err(error @ LlmError::InvalidResponse(_)) if batch.kind == BatchKind::Repair => {
                    if !is_incomplete_response_error(&error)
                        && request_status != RequestStatus::Truncated
                    {
                        truncation_alert.observe_resolved();
                    }
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "repair_batch_invalid_response".to_string(),
                        message: format!(
                            "repair batch {} failed; marking {} items NeedsReview",
                            batch.id,
                            batch.items.len()
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    // Repair batches don't participate in the fence — but
                    // their underlying segments may not be otherwise
                    // resolved, so still unblock anyone waiting on them.
                    unblock_fence_for_batch_failure(
                        config.context_registry.as_deref(),
                        &segments_by_id,
                        &batch.items,
                    );
                    all_results.push(BatchTranslationResult {
                        batch_id: batch.id.clone(),
                        translations: Vec::new(),
                        failures: batch
                            .items
                            .iter()
                            .map(|item| BatchItemFailure {
                                item_id: item.item_id.clone(),
                                segment_id: item.segment_id.clone(),
                                error: "repair batch invalid response".to_string(),
                                input_tokens: None,
                                input_cached_tokens: None,
                                output_tokens: None,
                                tokens_estimated: false,
                                findings: Vec::new(),
                            })
                            .collect(),
                        input_tokens: None,
                        input_cached_tokens: None,
                        output_tokens: None,
                    });
                }
                Err(error @ LlmError::InvalidResponse(_))
                    if request_status == RequestStatus::Truncated && batch.items.len() == 1 =>
                {
                    if let Some(sizer) =
                        adaptive_sizer_mut(&mut runtime_sizer, batch_sizer.as_deref_mut())
                    {
                        sizer.on_truncation_for_mode(batch.mode);
                    }
                    truncation_alert.observe_unresolved(&progress);
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "single_item_batch_truncated".to_string(),
                        message: format!(
                            "single-item batch {} still exhausted max_output_tokens {}; not splitting further",
                            batch.id, max_output_tokens
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    unblock_fence_for_batch_failure(
                        config.context_registry.as_deref(),
                        &segments_by_id,
                        &batch.items,
                    );
                    all_results.push(BatchTranslationResult {
                        batch_id: batch.id.clone(),
                        translations: Vec::new(),
                        failures: batch
                            .items
                            .iter()
                            .map(|item| BatchItemFailure {
                                item_id: item.item_id.clone(),
                                segment_id: item.segment_id.clone(),
                                error: format!(
                                    "single-item batch truncated: {}",
                                    friendly_persisted_error(&error)
                                ),
                                input_tokens: None,
                                input_cached_tokens: None,
                                output_tokens: None,
                                tokens_estimated: false,
                                findings: Vec::new(),
                            })
                            .collect(),
                        input_tokens: None,
                        input_cached_tokens: None,
                        output_tokens: None,
                    });
                }
                Err(error @ LlmError::InvalidResponse(_)) if batch.items.len() == 1 => {
                    if !is_incomplete_response_error(&error) {
                        truncation_alert.observe_resolved();
                    }
                    let attempts =
                        increment_batch_item_attempts(&mut single_invalid_attempts_by_item, &batch);
                    let compact_retry_limit =
                        if bookforge_core::style::built_in_sizing_policy_for_target(
                            &config.target_language,
                        )
                        .is_some()
                        {
                            4
                        } else {
                            // An item that can no longer be bisected gets one
                            // fresh sample even when the profile allows a single
                            // attempt: bisection already gave the rest of its
                            // batch several, and malformed JSON rarely repeats.
                            config.scheduler.max_attempts.max(2)
                        };
                    if attempts < compact_retry_limit {
                        for item in &batch.items {
                            compact_retry_attempts_by_item
                                .insert(item.item_id.clone(), attempts.min(3));
                        }
                        set_batch_output_override(
                            &mut escalated_output_tokens_by_item,
                            &batch,
                            max_output_tokens,
                        );
                        progress.emit(bookforge_core::ProgressEvent::Warning {
                            kind: "single_item_batch_invalid_response_retry".to_string(),
                            message: format!(
                                "single-item batch {} returned invalid response on attempt {}; retrying: {}",
                                batch.id,
                                attempts,
                                friendly_error_text(&error)
                            ),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                        pending_queue.push_back(batch);
                    } else {
                        progress.emit(bookforge_core::ProgressEvent::Warning {
                            kind: "single_item_batch_invalid_response".to_string(),
                            message: format!(
                                "single-item batch {} failed after {} attempts; not splitting further",
                                batch.id, attempts
                            ),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                        unblock_fence_for_batch_failure(
                            config.context_registry.as_deref(),
                            &segments_by_id,
                            &batch.items,
                        );
                        all_results.push(BatchTranslationResult {
                            batch_id: batch.id.clone(),
                            translations: Vec::new(),
                            failures: batch
                                .items
                                .iter()
                                .map(|item| BatchItemFailure {
                                    item_id: item.item_id.clone(),
                                    segment_id: item.segment_id.clone(),
                                    error: format!(
                                        "single-item batch invalid response: {}",
                                        friendly_persisted_error(&error)
                                    ),
                                    input_tokens: None,
                                    input_cached_tokens: None,
                                    output_tokens: None,
                                    tokens_estimated: false,
                                    findings: Vec::new(),
                                })
                                .collect(),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                    }
                }
                Err(error @ LlmError::InvalidResponse(_)) if batch.items.len() > 1 => {
                    let incomplete = is_incomplete_response_error(&error);
                    if let Some(sizer) =
                        adaptive_sizer_mut(&mut runtime_sizer, batch_sizer.as_deref_mut())
                    {
                        if request_status == RequestStatus::Truncated {
                            sizer.on_truncation_for_mode(batch.mode);
                        } else {
                            sizer.on_invalid_json_for_mode(batch.mode);
                        }
                    }
                    if request_status == RequestStatus::Truncated {
                        truncation_alert.observe_unresolved(&progress);
                    } else if !incomplete {
                        truncation_alert.observe_resolved();
                    }
                    let split = split_batch_with_config(&batch, Some(config.as_ref()));
                    if split.len() == 2 {
                        progress.emit(bookforge_core::ProgressEvent::BatchSplit {
                            batch_id: batch.id.clone(),
                            left_items: split[0].items.len(),
                            right_items: split[1].items.len(),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                    }
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: if request_status == RequestStatus::Truncated {
                            "batch_truncated_split"
                        } else if incomplete {
                            "batch_incomplete_response_split"
                        } else {
                            "batch_invalid_response_split"
                        }
                        .to_string(),
                        message: format!(
                            "batch {} failed with {}, splitting",
                            batch.id,
                            if request_status == RequestStatus::Truncated {
                                "truncated output"
                            } else if incomplete {
                                "incomplete output"
                            } else {
                                "invalid response"
                            }
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    pending_queue.extend(split);
                }
                Err(error) => {
                    truncation_alert.observe_resolved();
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "batch_failed".to_string(),
                        message: format!("batch {} failed: {error}", batch.id),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    unblock_fence_for_batch_failure(
                        config.context_registry.as_deref(),
                        &segments_by_id,
                        &batch.items,
                    );
                    let persisted_error = summarize_error_for_items(&error);
                    all_results.push(BatchTranslationResult {
                        batch_id: batch.id.clone(),
                        translations: Vec::new(),
                        failures: batch
                            .items
                            .iter()
                            .map(|item| BatchItemFailure {
                                item_id: item.item_id.clone(),
                                segment_id: item.segment_id.clone(),
                                error: persisted_error.clone(),
                                input_tokens: None,
                                input_cached_tokens: None,
                                output_tokens: None,
                                tokens_estimated: false,
                                findings: Vec::new(),
                            })
                            .collect(),
                        input_tokens: None,
                        input_cached_tokens: None,
                        output_tokens: None,
                    });
                }
            }
        }
        // Record any remaining undispatched batches when dispatch stopped early
        // so partial multi-batch segments stay pending for resume instead of
        // being misclassified as NeedsReview block mismatches.
        for batch in pending_queue.drain(..) {
            unattempted_segment_ids.extend(batch.items.into_iter().map(|item| item.segment_id.0));
        }
    }

    progress.emit(bookforge_core::ProgressEvent::Warning {
        kind: "batch_finalize_started".to_string(),
        message: format!(
            "batch provider requests complete; aggregating {} batch results",
            all_results.len()
        ),
        timestamp_ms: bookforge_core::progress::now_ms(),
    });

    let mut segment_translations: HashMap<String, SegmentTranslation> = HashMap::new();

    // (Reuses the borrowed `segments_by_id` map built at the top of the run.)

    let make_entry = |seg_id: &str,
                      status: SegmentStatus,
                      error: Option<String>,
                      input_tokens: Option<u64>,
                      input_cached_tokens: Option<u64>,
                      output_tokens: Option<u64>,
                      tokens_estimated: bool|
     -> SegmentTranslation {
        if let Some(seg) = segments_by_id.get(seg_id) {
            SegmentTranslation {
                segment_id: SegmentId(seg_id.to_string()),
                ordinal: seg.ordinal,
                block_ids: seg.block_ids.clone(),
                blocks: Vec::new(),
                checksum: seg.checksum.clone(),
                status,
                template: "batch".to_string(),
                error,
                input_tokens,
                input_cached_tokens,
                output_tokens,
                tokens_estimated,
                findings: Vec::new(),
            }
        } else {
            SegmentTranslation {
                segment_id: SegmentId(seg_id.to_string()),
                ordinal: 0,
                block_ids: Vec::new(),
                blocks: Vec::new(),
                checksum: String::new(),
                status,
                template: "batch".to_string(),
                error,
                input_tokens,
                input_cached_tokens,
                output_tokens,
                tokens_estimated,
                findings: Vec::new(),
            }
        }
    };

    // H-3: when the model echoes one item ID twice, the response parser
    // keeps the first occurrence and flags each later echo as a
    // BatchItemFailure whose segment_id is the placeholder "unknown" —
    // rendering has no request context to attribute it. Left alone that
    // phantom segment is aggregated as NeedsReview, reaches persistence,
    // and its INSERT violates the segments FK, aborting the whole run.
    // Re-point the failure at the requested item's real segment so it
    // flows through NeedsReview aggregation and the repair list like any
    // other retryable failure. Echoes of IDs that were never requested
    // cannot be attributed; drop those with a warning rather than letting
    // the phantom segment escape this crate.
    for batch_result in &mut all_results {
        let batch_id = batch_result.batch_id.clone();
        batch_result.failures.retain_mut(|failure| {
            if failure.segment_id.0 != "unknown" {
                return true;
            }
            match all_items.get(failure.item_id.as_str()) {
                Some(item) => {
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "batch_unknown_segment_failure_reattributed".to_string(),
                        message: format!(
                            "batch {} failure for item {} carried placeholder segment \
                             \"unknown\"; re-attributed to segment {}",
                            batch_id, failure.item_id, item.segment_id.0
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    failure.segment_id = item.segment_id.clone();
                    true
                }
                None => {
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "batch_unknown_segment_failure_dropped".to_string(),
                        message: format!(
                            "batch {} failure for unrecognized item {} carried placeholder \
                             segment \"unknown\"; dropping it instead of creating a phantom \
                             segment",
                            batch_id, failure.item_id
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    false
                }
            }
        });
    }

    for batch_result in &all_results {
        for translation in &batch_result.translations {
            let seg_id = translation.segment_id.0.clone();
            let entry = segment_translations
                .entry(seg_id.clone())
                .or_insert_with(|| {
                    make_entry(
                        &seg_id,
                        SegmentStatus::Succeeded,
                        None,
                        None,
                        None,
                        None,
                        false,
                    )
                });
            add_usage(entry, translation);
            if let Some(warning) = &translation.warning {
                append_translation_error(entry, warning);
            }
            if let Some(source_item) = all_items.get(&translation.item_id) {
                entry.blocks.push(BlockTranslation {
                    block_id: source_item.block_id.clone(),
                    text: translation.text.clone(),
                });
            } else {
                progress.emit(bookforge_core::ProgressEvent::Warning {
                    kind: "batch_internal_missing_item".to_string(),
                    message: format!(
                        "batch translation item_id {} missing from all_items; skipping (internal state bug)",
                        translation.item_id
                    ),
                    timestamp_ms: bookforge_core::progress::now_ms(),
                });
            }
        }

        for failure in &batch_result.failures {
            let seg_id = failure.segment_id.0.clone();
            let entry = match segment_translations.entry(seg_id.clone()) {
                Entry::Occupied(entry) => {
                    let entry = entry.into_mut();
                    entry.status = SegmentStatus::NeedsReview;
                    append_translation_error(entry, &failure.error);
                    entry
                }
                Entry::Vacant(entry) => entry.insert(make_entry(
                    &seg_id,
                    SegmentStatus::NeedsReview,
                    Some(failure.error.clone()),
                    None,
                    None,
                    None,
                    false,
                )),
            };
            add_failure_usage(entry, failure);
            // Carry the engine's structured, block-attributed findings onto
            // the segment record so the checkpoint persists real attribution
            // instead of re-parsing the legacy error string downstream.
            entry.findings.extend(failure.findings.iter().cloned());
        }
    }

    let repair_items: Vec<(BatchItemFailure, TranslationBatchItem)> = all_results
        .iter()
        .flat_map(|r| &r.failures)
        .filter(|f| f.segment_id.0 != "unknown")
        .filter(|f| repairable_batch_failure(f))
        .filter_map(|f| {
            all_items
                .get(f.item_id.as_str())
                .map(|item| (f.clone(), (*item).clone()))
        })
        .collect();

    progress.emit(bookforge_core::ProgressEvent::Warning {
        kind: "batch_aggregation_finished".to_string(),
        message: format!(
            "batch aggregation produced {} segment records and {} repair candidates",
            segment_translations.len(),
            repair_items.len()
        ),
        timestamp_ms: bookforge_core::progress::now_ms(),
    });

    if !repair_items.is_empty() {
        progress.emit(bookforge_core::ProgressEvent::BatchRepairStarted {
            failed_item_count: repair_items.len(),
            timestamp_ms: bookforge_core::progress::now_ms(),
        });

        let repair_errors: Arc<HashMap<String, String>> = Arc::new(
            repair_items
                .iter()
                .map(|(failure, _)| (failure.item_id.clone(), failure.error.clone()))
                .collect(),
        );
        let repair_batch_item_limit = repair_batch_item_limit(&config.target_language);
        let mut repair_batches: VecDeque<TranslationBatch> = repair_items
            .iter()
            .map(|(_, item)| item.clone())
            .collect::<Vec<_>>()
            .chunks(repair_batch_item_limit)
            .enumerate()
            .map(|(idx, items)| {
                let items = items.to_vec();
                TranslationBatch {
                    id: format!("repair_{idx:04}"),
                    ordinal: idx,
                    mode: BatchMode::Plain,
                    kind: BatchKind::Repair,
                    token_estimate: items
                        .iter()
                        .map(|item| token_estimate(&item.source_text))
                        .sum(),
                    items,
                    // Repair batches don't participate in the sliding-
                    // context fence (they fix JSON syntax, not translation
                    // content); the sentinel section_id is harmless.
                    section_id: bookforge_core::ir::SectionId(String::new()),
                }
            })
            .collect();

        let mut repaired_count = 0usize;
        let mut repair_attempts_by_batch: HashMap<String, usize> = HashMap::new();
        let mut repair_tasks = JoinSet::<RepairWorkerOutput>::new();
        let mut repair_stopped = false;

        while !repair_batches.is_empty() || !repair_tasks.is_empty() {
            // Audit LLM-3: the repair phase used to barrel straight through
            // pause/stop transitions, ignore the request limiter and the
            // adaptive rate controller — unlike every other stage that
            // issues provider calls. It now observes the exact same control
            // boundaries.
            //
            // Audit LLM-P2: `Paused` used to fall through to a bare `break`,
            // dropping this JoinSet with repair batches still in flight —
            // billed completions were discarded while queued-not-started
            // items silently stayed NeedsReview. Mirror the translation
            // phase instead: on Paused stop dispatching NEW repair batches
            // but keep selecting finished tasks until the JoinSet drains,
            // then block in the resume/stop wait below. Only an actual
            // Stopped keeps its abort-with-skips behavior.
            let paused_with_inflight = if let Some(signal) = pause_signal.as_ref() {
                on_control_boundary(signal)?;
                match signal.state() {
                    PauseState::Running => false,
                    PauseState::Stopped => {
                        repair_stopped = true;
                        break;
                    }
                    PauseState::Paused if repair_tasks.is_empty() => {
                        if wait_for_batch_resume_or_stop(signal, &mut on_control_boundary).await?
                            == PauseState::Stopped
                        {
                            repair_stopped = true;
                            break;
                        }
                        false
                    }
                    PauseState::Paused => true,
                }
            } else {
                false
            };
            if !paused_with_inflight {
                loop {
                    let runtime_snapshot = config
                        .runtime_settings
                        .as_ref()
                        .map(|receiver| receiver.borrow().clone());
                    let concurrency = runtime_snapshot
                        .as_ref()
                        .map(|runtime| runtime.concurrency)
                        .unwrap_or(config.scheduler.concurrency)
                        .max(1);
                    if repair_tasks.len() >= concurrency {
                        break;
                    }
                    let Some(repair_batch) = repair_batches.pop_front() else {
                        break;
                    };
                    progress.emit(bookforge_core::ProgressEvent::BatchQueued {
                        batch_id: repair_batch.id.clone(),
                        item_count: repair_batch.items.len(),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });

                    let provider = provider.clone();
                    let library = library.clone();
                    let mut task_config = config.as_ref().clone();
                    if let Some(runtime) = runtime_snapshot {
                        task_config.scheduler.concurrency = runtime.concurrency.max(1);
                        task_config.batch_max_output_tokens = runtime.batch_max_output_tokens;
                        task_config.runtime_settings = Some(runtime.frozen_receiver());
                    }
                    let config = Arc::new(task_config);
                    let repair_errors = repair_errors.clone();
                    let progress = progress.clone();
                    let section_titles = section_titles.clone();
                    let active_requests = active_requests.clone();
                    let request_limiter = request_limiter.clone();
                    let rate_controller = rate_controller.clone();
                    let pause_signal = pause_signal.clone();
                    let in_flight_batches = in_flight_batches.clone();

                    repair_tasks.spawn(async move {
                    // Never start new provider traffic for a stopped run.
                    if let Some(signal) = pause_signal.as_ref()
                        && signal.wait_until_running_or_stopped().await == PauseState::Stopped
                    {
                        return RepairWorkerOutput::skipped(repair_batch, "repair stopped");
                    }
                    // Share the run-wide request limiter with translation
                    // workers instead of bypassing it.
                    let request_permit = loop {
                        match request_limiter.try_acquire() {
                            Ok(permit) => break permit,
                            Err(TryAcquireError::NoPermits) => {
                                tokio::time::sleep(Duration::from_millis(25)).await;
                            }
                            Err(TryAcquireError::Closed) => {
                                return RepairWorkerOutput::skipped(
                                    repair_batch,
                                    "batch request semaphore closed",
                                );
                            }
                        }
                    };
                    // And honor the adaptive controller's gate.
                    let adaptive_concurrency = config
                        .runtime_settings
                        .as_ref()
                        .map(|receiver| receiver.borrow().adaptive_concurrency)
                        .unwrap_or_else(|| rate_controller.is_some());
                    let controller_permit =
                        match rate_controller.as_ref().filter(|_| adaptive_concurrency) {
                            Some(controller) => match acquire_unless_stopped(
                                controller.acquire(),
                                pause_signal.as_ref(),
                            )
                            .await
                            {
                                None => {
                                    return RepairWorkerOutput::skipped(
                                        repair_batch,
                                        "repair stopped",
                                    );
                                }
                                Some(Ok(permit)) => Some(permit),
                                Some(Err(_)) => {
                                    return RepairWorkerOutput::skipped(
                                        repair_batch,
                                        "adaptive concurrency limiter closed",
                                    );
                                }
                            },
                            None => None,
                        };
                    if let Some(signal) = pause_signal.as_ref()
                        && signal.wait_until_running_or_stopped().await == PauseState::Stopped
                    {
                        return RepairWorkerOutput::skipped(repair_batch, "repair stopped");
                    }

                    let started = std::time::Instant::now();
                    let is_reasoning = provider.is_reasoning();
                    let mut max_output_tokens =
                        capped_batch_max_output_tokens(&repair_batch, &config, is_reasoning);
                    let request_id = format!("batch_{}", repair_batch.id);
                    let (runtime_config_revision, provider_max_attempts) =
                        config.request_runtime_metadata();
                    let (_in_flight, active_request_count) =
                        InFlightRequestGuard::start(active_requests);
                    let _in_flight_batch = InFlightBatchGuard::register(
                        &in_flight_batches,
                        &repair_batch.id,
                        repair_batch.items.len(),
                    );
                    let prompt_ids = prompt_item_ids(&repair_batch);
                    let items_json: Vec<serde_json::Value> = repair_batch
                        .items
                        .iter()
                        .zip(&prompt_ids)
                        .map(|(item, prompt_id)| {
                            let protected = item
                                .protected_spans
                                .iter()
                                .map(|span| span.text.as_str())
                                .collect::<Vec<_>>();
                            serde_json::json!({
                                "id": prompt_id,
                                "source_text": item.source_text,
                                "required_markers": item.required_markers,
                                "protected": protected,
                            })
                        })
                        .collect();

                    let errors_json: Vec<serde_json::Value> = repair_batch
                        .items
                        .iter()
                        .zip(&prompt_ids)
                        .map(|(item, prompt_id)| {
                            serde_json::json!({
                                "id": prompt_id,
                                "error": repair_errors
                                    .get(&item.item_id)
                                    .map(|error| provider_safe_validation_error(error))
                                    .unwrap_or_else(|| "invalid batch item".to_string()),
                            })
                        })
                        .collect();
                    let guidance_json: Vec<serde_json::Value> = repair_batch
                        .items
                        .iter()
                        .zip(&prompt_ids)
                        .filter_map(|(item, prompt_id)| {
                            config
                                .glossary
                                .guidance_by_segment
                                .get(&item.segment_id.0)
                                .map(|guidance| {
                                    serde_json::json!({
                                        "id": prompt_id,
                                        "guidance": guidance,
                                    })
                                })
                        })
                        .collect();

                    let mut vars = Substitutions::new();
                    vars.raw(
                        "items_json",
                        serde_json::to_string(&items_json).unwrap_or_default(),
                    )
                    .raw(
                        "errors_json",
                        serde_json::to_string(&errors_json).unwrap_or_default(),
                    )
                    .raw(
                        "guidance_json",
                        serde_json::to_string(&guidance_json).unwrap_or_default(),
                    )
                    .raw(
                        "source_language",
                        bookforge_core::language::prompt_language_name(config
                            .source_language
                            .as_deref()
                            .unwrap_or("source language")),
                    )
                    .raw("target_language", bookforge_core::language::prompt_language_name(&config.target_language))
                    .raw(
                        "style_block",
                        config
                            .style
                            .as_ref()
                            .map(|style| style.rendered_block.as_str())
                            .unwrap_or(""),
                    );

                    let repair_template = if config.compact_prompts {
                        &library.batch_repair_compact
                    } else {
                        &library.batch_repair
                    };

                    let mut finish_reason = None;
                    let mut returned_items = None;
                    let mut usage = TokenUsage::default();
                    // Measure the rendered repair prompt before announcing the
                    // request: an allowance of zero is never sent.
                    let rendered = repair_template
                        .render(&vars)
                        .map_err(|error| {
                            LlmError::Provider(format!("failed to render repair prompt: {error}"))
                        })
                        .and_then(|rendered| {
                            max_output_tokens = cap_rendered_batch_output_tokens(
                                max_output_tokens,
                                &rendered,
                                &config,
                            );
                            if max_output_tokens == 0 {
                                Err(no_output_budget_error())
                            } else {
                                Ok(rendered)
                            }
                        });
                    let effective_timeout_seconds = configured_timeout_seconds(Some(config.as_ref()))
                        .and_then(|configured| {
                            crate::latency::effective_request_timeout_seconds(
                                configured,
                                Some(max_output_tokens),
                            )
                        });
                    progress.emit(bookforge_core::ProgressEvent::RequestStarted {
                        request_id: request_id.clone(),
                        batch_id: Some(repair_batch.id.clone()),
                        segment_id: None,
                        provider: Some(config.provider.clone()),
                        model: Some(config.model.clone()),
                        prompt_template: Some("batch_repair".to_string()),
                        items: repair_batch.items.len(),
                        estimated_input_tokens: repair_batch.token_estimate,
                        max_output_tokens: Some(max_output_tokens),
                        active_requests: active_request_count,
                        target_concurrency: config.scheduler.concurrency,
                        runtime_config_revision,
                        provider_max_attempts,
                        effective_timeout_seconds,
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    let result = match rendered {
                        Ok(rendered) => {
                            let captured_prompt = prompt_for_capture(&rendered);
                            match provider
                                .complete(CompletionRequest {
                                    system: rendered.system,
                                    user: rendered.user,
                                    response_format: ResponseFormat::Json,
                                    temperature: 0.1,
                                    max_output_tokens: Some(max_output_tokens),
                                    metadata: RequestMetadata {
                                        segment_id: Some(format!("batch_{}", repair_batch.id)),
                                        block_ids: repair_batch
                                            .items
                                            .iter()
                                            .map(|item| item.block_id.0.clone())
                                            .collect(),
                                        prompt_template: Some(repair_template.name.clone()),
                                        prompt_version: Some(repair_template.version.clone()),
                                        provider: Some(config.provider.clone()),
                                        model: Some(config.model.clone()),
                                        source_checksum: None,
                                        runtime_config_revision,
                                        provider_max_attempts,
                                        batch_id: Some(repair_batch.id.clone()),
                                        segment_ids: repair_batch
                                            .items
                                            .iter()
                                            .map(|item| item.segment_id.0.clone())
                                            .collect(),
                                        phase: Some(crate::AttemptPhase::Repair),
                                    },
                                })
                                .await
                            {
                                Ok(response) => {
                                    usage = TokenUsage::from(&response);
                                    finish_reason = Some(response.finish_reason);
                                    returned_items =
                                        batch_response_item_count(&repair_batch, &response.content);
                                    if response.finish_reason == FinishReason::Length {
                                        Err(LlmError::InvalidResponse(
                                            "repair batch output was truncated: max_output_tokens limit reached"
                                                .to_string(),
                                        ))
                                    } else {
                                        match parse_batch_response_with_validation(
                                            &repair_batch,
                                            &response.content,
                                            validate_source_copy,
                                            Some(&section_titles),
                                            (!config.provider.eq_ignore_ascii_case("mock"))
                                                .then_some(config.target_language.as_str()),
                                        ) {
                                            Ok(mut repaired) => {
                                                if !repaired.failures.is_empty() {
                                                    capture_failed_batch_response(
                                                        &repair_batch,
                                                        captured_prompt.as_ref(),
                                                        &response.content,
                                                        "items rejected by validation",
                                                        &repaired.failures,
                                                    );
                                                }
                                                repaired.input_tokens = response.input_tokens;
                                                repaired.input_cached_tokens =
                                                    response.input_cached_tokens;
                                                repaired.output_tokens = response.output_tokens;
                                                Ok(repaired)
                                            }
                                            Err(error) => {
                                                capture_failed_batch_response(
                                                    &repair_batch,
                                                    captured_prompt.as_ref(),
                                                    &response.content,
                                                    &error,
                                                    &[],
                                                );
                                                Err(LlmError::InvalidResponse(error))
                                            }
                                        }
                                    }
                                }
                                Err(error) => Err(error),
                            }
                        }
                        Err(error) => Err(error),
                    };

                    drop(controller_permit);
                    drop(request_permit);
                    RepairWorkerOutput {
                        batch: repair_batch,
                        result,
                        finish_reason,
                        returned_items,
                        usage,
                        latency_ms: started.elapsed().as_millis() as u64,
                        max_output_tokens,
                        skipped: false,
                    }
                });
                }
            }

            let joined = match pause_signal.as_ref() {
                Some(signal) if signal.state() == PauseState::Paused => {
                    tokio::select! {
                        joined = repair_tasks.join_next() => joined,
                        state = wait_for_batch_resume_or_stop(signal, &mut on_control_boundary) => {
                            if state? == PauseState::Stopped {
                                repair_stopped = true;
                            }
                            repair_tasks.join_next().await
                        }
                    }
                }
                _ => repair_tasks.join_next().await,
            };
            let Some(joined) = joined else {
                continue;
            };
            let RepairWorkerOutput {
                batch,
                result,
                finish_reason,
                returned_items,
                usage,
                latency_ms,
                max_output_tokens,
                skipped,
            } = joined
                .map_err(|err| LlmError::Provider(format!("repair worker task failed: {err}")))?;

            if skipped {
                // The run was stopped (or a control gate closed): no provider
                // request happened, so there is nothing to observe or record.
                progress.emit(bookforge_core::ProgressEvent::Warning {
                    kind: "batch_repair_cancelled".to_string(),
                    message: format!(
                        "repair batch {} was not attempted: the run stopped or a control gate closed; {} items stay NeedsReview",
                        batch.id,
                        batch.items.len()
                    ),
                    timestamp_ms: bookforge_core::progress::now_ms(),
                });
                continue;
            }
            if matches!(result, Err(LlmError::BudgetExceeded(_))) {
                repair_stopped = true;
                continue;
            }

            record_batch_usage(&batch, usage, &mut usage_by_segment);
            let recorded_status =
                batch_request_metric_status(&result, batch.items.len(), returned_items);
            let recorded_finish_reason =
                finish_reason.map(|reason| finish_reason_label(reason).to_string());
            let repair_retry_count = repair_attempts_by_batch
                .get(&batch.id)
                .copied()
                .unwrap_or(0);
            let repair_status_code = result.as_ref().err().and_then(http_status_of_error);
            let repair_error_kind = result.as_ref().err().map(provider_error_kind);

            progress.emit(bookforge_core::ProgressEvent::RequestFinished {
                request_id: format!("batch_{}", batch.id),
                batch_id: Some(batch.id.clone()),
                segment_id: None,
                status: recorded_status.clone(),
                latency_ms,
                status_code: repair_status_code,
                finish_reason: recorded_finish_reason.clone(),
                retry_count: repair_retry_count,
                input_tokens: usage.input,
                output_tokens: usage.output,
                error_kind: result.as_ref().err().map(|e| format!("{e:?}")),
                timestamp_ms: bookforge_core::progress::now_ms(),
            });

            telemetry.record(ProviderRequestMetric {
                request_id: format!("batch_{}", batch.id),
                batch_id: Some(batch.id.clone()),
                provider: config.provider.clone(),
                model: config.model.clone(),
                profile: config.profile.namespace_str().to_string(),
                items: batch.items.len(),
                estimated_input_tokens: batch.token_estimate,
                max_output_tokens: Some(max_output_tokens),
                input_tokens: usage.input,
                output_tokens: usage.output,
                latency_ms,
                finish_reason: recorded_finish_reason,
                status: recorded_status,
                status_code: repair_status_code,
                retry_count: repair_retry_count,
                backoff_ms: 0,
                error_kind: repair_error_kind,
            });

            let adaptive_concurrency = config
                .runtime_settings
                .as_ref()
                .map(|receiver| receiver.borrow().adaptive_concurrency)
                .unwrap_or_else(|| rate_controller.is_some());
            if let Some(controller) = rate_controller.as_ref().filter(|_| adaptive_concurrency) {
                controller.observe(request_status_for_controller(&result), latency_ms);
            }

            match result {
                Ok(repaired) => {
                    if !repaired.failures.is_empty() {
                        progress.emit(bookforge_core::ProgressEvent::Warning {
                            kind: "repair_batch_item_failures".to_string(),
                            message: format!(
                                "repair batch {} returned {} present-but-invalid items; keeping them NeedsReview",
                                batch.id,
                                repaired.failures.len()
                            ),
                            timestamp_ms: bookforge_core::progress::now_ms(),
                        });
                    }
                    for translation in repaired.translations {
                        let Some(source_item) = all_items.get(&translation.item_id) else {
                            continue;
                        };
                        let mut completed_segment = None;
                        if let Some(existing) =
                            segment_translations.get_mut(&translation.segment_id.0)
                        {
                            existing.status = SegmentStatus::Succeeded;
                            let retained_warnings =
                                existing.error.as_deref().and_then(warning_findings_only);
                            existing.error = retained_warnings;
                            // Same treatment as the error string above: the
                            // repaired block's error findings are stale, but
                            // warning-severity findings from the failed
                            // attempt stay visible on the now-succeeded
                            // segment.
                            existing
                                .findings
                                .retain(|finding| finding.severity == QaFindingSeverity::Warning);
                            if let Some(warning) = &translation.warning {
                                append_translation_error(existing, warning);
                            }
                            if let Some(block) = existing
                                .blocks
                                .iter_mut()
                                .find(|b| b.block_id == source_item.block_id)
                            {
                                block.text = translation.text;
                            } else {
                                existing.blocks.push(BlockTranslation {
                                    block_id: source_item.block_id.clone(),
                                    text: translation.text,
                                });
                            }
                            repaired_count += 1;

                            if !incrementally_finalized_segment_ids
                                .contains(&translation.segment_id.0)
                            {
                                let mut candidate = existing.clone();
                                let (blocks, missing, extra, duplicate) = order_blocks_by_segment(
                                    &candidate.block_ids,
                                    std::mem::take(&mut candidate.blocks),
                                );
                                if missing.is_empty() && extra.is_empty() && duplicate.is_empty() {
                                    candidate.blocks = blocks;
                                    if let Some(usage) =
                                        usage_by_segment.get(&candidate.segment_id.0)
                                    {
                                        usage.apply(&mut candidate);
                                    }
                                    completed_segment = Some(candidate);
                                }
                            }
                        }
                        if let Some(completed) = completed_segment {
                            if let Some(ref tx) = finalized_tx {
                                tx.send(completed.clone()).await.map_err(|_| {
                                    LlmError::Provider(
                                        "finalized segment channel closed".to_string(),
                                    )
                                })?;
                            }
                            on_segment(&completed)?;
                            incrementally_finalized_segment_ids
                                .insert(completed.segment_id.0.clone());
                        }
                    }
                }
                Err(error @ LlmError::InvalidResponse(_)) if repair_retry_count < 1 => {
                    repair_attempts_by_batch.insert(batch.id.clone(), repair_retry_count + 1);
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "repair_batch_invalid_response_retry".to_string(),
                        message: format!(
                            "repair batch {} returned an invalid or incomplete response; retrying once for {} items: {error}",
                            batch.id,
                            batch.items.len()
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                    repair_batches.push_back(batch);
                }
                Err(error) => {
                    progress.emit(bookforge_core::ProgressEvent::Warning {
                        kind: "repair_batch_failed".to_string(),
                        message: format!(
                            "repair batch {} failed for {} items: {error}",
                            batch.id,
                            batch.items.len()
                        ),
                        timestamp_ms: bookforge_core::progress::now_ms(),
                    });
                }
            }
        }

        if repair_stopped {
            let pending_items: usize = repair_batches.iter().map(|batch| batch.items.len()).sum();
            progress.emit(bookforge_core::ProgressEvent::Warning {
                kind: "batch_repair_stopped".to_string(),
                message: format!(
                    "repair phase stopped by control signal with {pending_items} items left un-repaired; they stay NeedsReview"
                ),
                timestamp_ms: bookforge_core::progress::now_ms(),
            });
        }

        progress.emit(bookforge_core::ProgressEvent::BatchRepairFinished {
            repaired_items: repaired_count,
            still_failed_items: repair_items.len().saturating_sub(repaired_count),
            timestamp_ms: bookforge_core::progress::now_ms(),
        });
    }

    let raw_translations: Vec<SegmentTranslation> = segment_translations.into_values().collect();
    let mut translations = Vec::with_capacity(raw_translations.len());

    for mut translation in raw_translations {
        if let Some(usage) = usage_by_segment.get(&translation.segment_id.0) {
            usage.apply(&mut translation);
        }
        let (ordered_blocks, missing, extra, duplicate) = order_blocks_by_segment(
            &translation.block_ids,
            std::mem::take(&mut translation.blocks),
        );
        translation.blocks = ordered_blocks;

        if !missing.is_empty()
            && extra.is_empty()
            && duplicate.is_empty()
            && translation.status == SegmentStatus::Succeeded
            && unattempted_segment_ids.contains(&translation.segment_id.0)
        {
            continue;
        }

        if (!missing.is_empty() || !extra.is_empty() || !duplicate.is_empty())
            && (translation.status == SegmentStatus::Succeeded || !translation.blocks.is_empty())
        {
            translation.status = SegmentStatus::NeedsReview;
            let error = format!(
                "batch translation block mismatch: missing={missing:?}, extra={extra:?}, duplicate={duplicate:?}",
            );
            append_translation_error(&mut translation, &error);
            // A whole-segment structural failure gets the same block-level
            // vocabulary the per-item validation failures carry: one finding
            // per affected block plus the unattributed summary line.
            translation.findings.extend(block_mismatch_findings(
                &missing, &extra, &duplicate, &error,
            ));
        }
        translations.push(translation);
    }

    progress.emit(bookforge_core::ProgressEvent::Warning {
        kind: "batch_finalized_segments".to_string(),
        message: format!(
            "batch finalization produced {} segment translations",
            translations.len()
        ),
        timestamp_ms: bookforge_core::progress::now_ms(),
    });

    for translation in &mut translations {
        if incrementally_finalized_segment_ids.contains(&translation.segment_id.0) {
            continue;
        }
        if let Some(ref tx) = finalized_tx {
            tx.send(translation.clone())
                .await
                .map_err(|_| LlmError::Provider("finalized segment channel closed".to_string()))?;
        }
        on_segment(translation)?;
    }

    Ok(translations)
}

/// Await `future` (an adaptive-permit wait) unless the run is stopped first.
/// A pause alone keeps waiting, so the permit can still be used on resume;
/// a stop must not wait for another request to release its permit.
async fn acquire_unless_stopped<F: std::future::Future>(
    future: F,
    signal: Option<&PauseSignal>,
) -> Option<F::Output> {
    let Some(signal) = signal else {
        return Some(future.await);
    };
    let stopped = async {
        while !signal.is_stopped() {
            tokio::time::sleep(Duration::from_millis(25)).await;
        }
    };
    tokio::select! {
        biased;
        _ = stopped => None,
        output = future => Some(output),
    }
}

async fn wait_for_batch_resume_or_stop<C>(
    signal: &PauseSignal,
    on_control_boundary: &mut C,
) -> Result<PauseState, LlmError>
where
    C: FnMut(&PauseSignal) -> Result<(), LlmError>,
{
    loop {
        on_control_boundary(signal)?;
        match signal.state() {
            PauseState::Running => return Ok(PauseState::Running),
            PauseState::Stopped => return Ok(PauseState::Stopped),
            PauseState::Paused => tokio::time::sleep(Duration::from_millis(100)).await,
        }
    }
}

pub(super) struct BatchTranslationRequest<'a> {
    pub config: &'a TranslationRunConfig,
    pub max_output_tokens_override: Option<u32>,
    pub context_pairs: Vec<crate::scheduler::CompletedContext>,
    pub validate_source_copy: bool,
    pub section_titles: &'a HashMap<String, String>,
    pub compact_retry_attempt: usize,
}

#[cfg(test)]
pub(super) async fn translate_one_batch(
    provider: Arc<impl LlmProvider>,
    library: Arc<PromptLibrary>,
    batch: TranslationBatch,
    request: BatchTranslationRequest<'_>,
) -> Result<BatchTranslationResult, LlmError> {
    translate_one_batch_with_evidence(provider, library, batch, request, |_| {})
        .await
        .result
}

/// Render, size and send one batch request. `on_request` receives the final
/// output allowance once the rendered prompt has been measured, just before
/// the provider is called (or the request is rejected for lack of budget).
async fn translate_one_batch_with_evidence(
    provider: Arc<impl LlmProvider>,
    library: Arc<PromptLibrary>,
    batch: TranslationBatch,
    request: BatchTranslationRequest<'_>,
    on_request: impl FnOnce(u32),
) -> BatchRequestOutput {
    let BatchTranslationRequest {
        config,
        max_output_tokens_override,
        context_pairs,
        validate_source_copy,
        section_titles,
        compact_retry_attempt,
    } = request;
    let context_block = crate::scheduler::render_context_pairs(&context_pairs);
    let template = batch_prompt_template(&batch, config, &library);
    let rendered = match render_batch_prompt(
        &batch,
        config,
        &library,
        &context_block,
        compact_retry_attempt,
    ) {
        Ok(rendered) => rendered,
        Err(error) => {
            let requested = max_output_tokens_override.unwrap_or_default();
            on_request(requested);
            return BatchRequestOutput {
                result: Err(LlmError::Provider(error.to_string())),
                finish_reason: None,
                returned_items: None,
                usage: TokenUsage::default(),
                max_output_tokens: requested,
                next_max_output_tokens: None,
            };
        }
    };

    let captured_prompt = prompt_for_capture(&rendered);
    let reasoning = provider.is_reasoning();
    // The planner sized the batch from its source estimate; the rendered
    // prompt also carries the style guide, entities, glossary, prior context
    // and retry guidance, so the allowance is measured against it again.
    let max_tokens = cap_rendered_batch_output_tokens(
        max_output_tokens_override
            .unwrap_or_else(|| capped_batch_max_output_tokens(&batch, config, reasoning)),
        &rendered,
        config,
    );
    let next_max_output_tokens =
        next_escalated_batch_max_output_tokens(max_tokens, &batch, config, reasoning)
            .map(|next| cap_rendered_batch_output_tokens(next, &rendered, config))
            .filter(|next| *next > max_tokens);
    on_request(max_tokens);
    if max_tokens == 0 {
        return BatchRequestOutput {
            result: Err(no_output_budget_error()),
            finish_reason: None,
            returned_items: None,
            usage: TokenUsage::default(),
            max_output_tokens: 0,
            next_max_output_tokens: None,
        };
    }
    let (runtime_config_revision, provider_max_attempts) = config.request_runtime_metadata();

    let response = provider
        .complete(CompletionRequest {
            system: rendered.system,
            user: rendered.user,
            response_format: ResponseFormat::Json,
            temperature: match compact_retry_attempt {
                0 => 0.2,
                1 => 0.0,
                2 => 0.4,
                _ => 0.7,
            },
            max_output_tokens: Some(max_tokens),
            metadata: RequestMetadata {
                segment_id: Some(format!("batch_{}", batch.id)),
                block_ids: batch.items.iter().map(|i| i.block_id.0.clone()).collect(),
                prompt_template: Some(template.name.clone()),
                prompt_version: Some(template.version.clone()),
                provider: Some(config.provider.clone()),
                model: Some(config.model.clone()),
                source_checksum: None,
                runtime_config_revision,
                provider_max_attempts,
                batch_id: Some(batch.id.clone()),
                segment_ids: batch.items.iter().map(|i| i.segment_id.0.clone()).collect(),
                phase: None,
            },
        })
        .await;

    match response {
        Ok(resp) => {
            let usage = TokenUsage::from(&resp);
            let finish_reason = Some(resp.finish_reason);
            let returned_items = batch_response_item_count(&batch, &resp.content);
            if resp.finish_reason == FinishReason::Length {
                return BatchRequestOutput {
                    result: Err(LlmError::InvalidResponse(
                        "batch output was truncated: max_output_tokens limit reached".to_string(),
                    )),
                    finish_reason,
                    returned_items,
                    usage,
                    max_output_tokens: max_tokens,
                    next_max_output_tokens,
                };
            }

            let result = parse_batch_response_with_validation(
                &batch,
                &resp.content,
                validate_source_copy,
                Some(section_titles),
                (!config.provider.eq_ignore_ascii_case("mock"))
                    .then_some(config.target_language.as_str()),
            )
            .inspect_err(|error| {
                capture_failed_batch_response(
                    &batch,
                    captured_prompt.as_ref(),
                    &resp.content,
                    error,
                    &[],
                )
            })
            .map_err(LlmError::InvalidResponse)
            .map(|mut result| {
                if !result.failures.is_empty() {
                    capture_failed_batch_response(
                        &batch,
                        captured_prompt.as_ref(),
                        &resp.content,
                        "items rejected by validation",
                        &result.failures,
                    );
                }
                result.input_tokens = resp.input_tokens;
                result.input_cached_tokens = resp.input_cached_tokens;
                result.output_tokens = resp.output_tokens;
                apportion_batch_usage(&batch, &mut result);
                result
            });
            BatchRequestOutput {
                result,
                finish_reason,
                returned_items,
                usage,
                max_output_tokens: max_tokens,
                next_max_output_tokens,
            }
        }
        Err(error) => BatchRequestOutput {
            result: Err(error),
            finish_reason: None,
            returned_items: None,
            usage: TokenUsage::default(),
            max_output_tokens: max_tokens,
            next_max_output_tokens,
        },
    }
}

/// Measure a rendered batch prompt against the context window and the
/// configured output caps. A result of `0` means nothing can be requested.
fn cap_rendered_batch_output_tokens(
    computed: u32,
    rendered: &crate::Rendered,
    config: &TranslationRunConfig,
) -> u32 {
    crate::scheduler::clamped_output_budget(
        computed,
        crate::budget::estimate_rendered_tokens(rendered),
        config.model_context_tokens,
        config.batch_max_output_tokens.or(config.max_output_tokens),
    )
}

fn no_output_budget_error() -> LlmError {
    LlmError::RequestTooLarge(
        "no output-token budget remains within the configured model context window".to_string(),
    )
}

/// Record one provider response's usage against the segments it covered,
/// independently of whether its result was accepted. Request telemetry keeps
/// the exact totals; segment accounting apportions them by source size, so
/// truncated, rejected and repaired attempts reach the saved checkpoints too.
fn record_batch_usage(
    batch: &TranslationBatch,
    usage: TokenUsage,
    by_segment: &mut HashMap<String, SegmentUsage>,
) {
    if batch.items.is_empty() {
        return;
    }
    let weights = batch
        .items
        .iter()
        .map(|item| usage_weight(&item.source_text))
        .collect::<Vec<_>>();
    let input = apportion(usage.input, &weights);
    let cached = apportion_cached(usage.cached_input, &weights, &input);
    let output = apportion(usage.output, &weights);
    let estimated = batch.items.len() > 1;
    for (index, item) in batch.items.iter().enumerate() {
        let entry = by_segment.entry(item.segment_id.0.clone()).or_default();
        entry.tokens.add(TokenUsage {
            input: input[index],
            cached_input: cached[index],
            output: output[index],
        });
        entry.estimated |= estimated;
    }
}

/// Weight used to split one response's usage across its items. It depends
/// only on the item's source text, never on capacity overheads such as retry
/// guidance or prompt scaffolding, so changing request planning does not
/// move usage between segments. Provider totals remain authoritative.
fn usage_weight(text: &str) -> u64 {
    token_estimate(text).max(1) as u64
}

async fn context_pairs_for_batch(
    batch: &TranslationBatch,
    config: &TranslationRunConfig,
) -> Vec<crate::scheduler::CompletedContext> {
    // Sliding-context fence (ROADMAP §6.4 — PR5 makes this work in batch
    // mode). build_translation_batches guarantees no batch crosses a
    // section boundary, so awaiting the batch's earliest segment is safe:
    // its prior-N dependencies are necessarily in *earlier* batches of
    // the same section (or earlier sections, depending on scope) and
    // can't deadlock on a sibling item in this same batch. In strict mode
    // the scheduler calls this before acquiring request concurrency so
    // context waiters cannot starve prerequisite split batches; in
    // best-effort mode it is called after permits are held and returns
    // without waiting.
    match (config.context_registry.as_deref(), batch.kind) {
        (Some(registry), BatchKind::Translation) if config.context.enabled() => {
            let earliest = batch
                .items
                .iter()
                .min_by_key(|item| item.ordinal)
                .map(|item| item.segment_id.clone());
            match earliest {
                Some(segment_id) => {
                    registry
                        .await_context_for(&segment_id, config.context)
                        .await
                }
                None => Vec::new(),
            }
        }
        _ => Vec::new(),
    }
}

fn apportion_batch_usage(batch: &TranslationBatch, result: &mut BatchTranslationResult) {
    let total_input = result.input_tokens;
    let total_cached = result.input_cached_tokens;
    let total_output = result.output_tokens;
    if total_input.is_none() && total_cached.is_none() && total_output.is_none() {
        return;
    }

    let weights = batch
        .items
        .iter()
        .map(|item| usage_weight(&item.source_text))
        .collect::<Vec<_>>();
    if weights.is_empty() {
        return;
    }

    let input = apportion(total_input, &weights);
    let cached = apportion_cached(total_cached, &weights, &input);
    let output = apportion(total_output, &weights);
    let estimated = batch.items.len() > 1;

    let usage_by_item = batch
        .items
        .iter()
        .enumerate()
        .map(|(index, item)| {
            (
                item.item_id.as_str(),
                (input[index], cached[index], output[index]),
            )
        })
        .collect::<HashMap<_, _>>();

    for translation in &mut result.translations {
        if let Some((input, cached, output)) = usage_by_item.get(translation.item_id.as_str()) {
            translation.input_tokens = *input;
            translation.input_cached_tokens = *cached;
            translation.output_tokens = *output;
            translation.tokens_estimated = estimated;
        }
    }

    for failure in &mut result.failures {
        if let Some((input, cached, output)) = usage_by_item.get(failure.item_id.as_str()) {
            failure.input_tokens = *input;
            failure.input_cached_tokens = *cached;
            failure.output_tokens = *output;
            failure.tokens_estimated = estimated;
        }
    }
}

fn add_usage(entry: &mut SegmentTranslation, item: &BatchItemTranslation) {
    entry.input_tokens = add_optional(entry.input_tokens, item.input_tokens);
    entry.input_cached_tokens = add_optional(entry.input_cached_tokens, item.input_cached_tokens);
    entry.output_tokens = add_optional(entry.output_tokens, item.output_tokens);
    entry.tokens_estimated |= item.tokens_estimated;
}

fn add_failure_usage(entry: &mut SegmentTranslation, item: &BatchItemFailure) {
    entry.input_tokens = add_optional(entry.input_tokens, item.input_tokens);
    entry.input_cached_tokens = add_optional(entry.input_cached_tokens, item.input_cached_tokens);
    entry.output_tokens = add_optional(entry.output_tokens, item.output_tokens);
    entry.tokens_estimated |= item.tokens_estimated;
}

fn append_translation_error(entry: &mut SegmentTranslation, error: &str) {
    match entry.error.as_mut() {
        Some(existing) if existing == error => {}
        Some(existing) => {
            existing.push_str("; ");
            existing.push_str(error);
        }
        None => entry.error = Some(error.to_string()),
    }
}

fn warning_findings_only(error: &str) -> Option<String> {
    let warnings = error
        .split("; ")
        .filter(|fragment| fragment.starts_with("warning: "))
        .collect::<Vec<_>>()
        .join("; ");
    (!warnings.is_empty()).then_some(warnings)
}

fn provider_safe_validation_error(error: &str) -> String {
    let mut message = error.to_string();
    while let Some(start) = message.find(" [kind=") {
        let Some(relative_end) = message[start..].find(']') else {
            break;
        };
        message.replace_range(start..=start + relative_end, "");
    }
    message
}

fn repairable_batch_failure(failure: &BatchItemFailure) -> bool {
    !matches!(
        failure.error.as_str(),
        error if error.starts_with("HTTP status ")
            || error.starts_with("HTTP error:")
            || error.starts_with("provider error:")
            || error.contains("semaphore closed")
            || error.contains("concurrency limiter closed")
    )
}

fn order_blocks_by_segment(
    block_ids: &[BlockId],
    blocks: Vec<BlockTranslation>,
) -> (Vec<BlockTranslation>, Vec<String>, Vec<String>, Vec<String>) {
    let mut by_id: HashMap<BlockId, Vec<BlockTranslation>> = HashMap::new();
    for block in blocks {
        by_id.entry(block.block_id.clone()).or_default().push(block);
    }

    let mut ordered = Vec::with_capacity(block_ids.len());
    let mut missing = Vec::new();
    let mut duplicate = Vec::new();
    for block_id in block_ids {
        match by_id.remove(block_id) {
            Some(mut matches) => {
                if matches.len() > 1 {
                    duplicate.push(block_id.0.clone());
                }
                ordered.push(matches.remove(0));
            }
            None => missing.push(block_id.0.clone()),
        }
    }

    let mut extra = by_id.keys().map(|id| id.0.clone()).collect::<Vec<_>>();
    extra.sort();
    for mut extras in by_id.into_values() {
        ordered.append(&mut extras);
    }

    missing.sort();
    duplicate.sort();
    (ordered, missing, extra, duplicate)
}

fn add_optional(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.saturating_add(right)),
        (Some(left), None) => Some(left),
        (None, Some(right)) => Some(right),
        (None, None) => None,
    }
}

/// Apportion cached input tokens like [`apportion`], without ever giving an
/// item more cached tokens than its share of the input, while keeping the
/// total. Independent rounding of the two splits could otherwise do both.
fn apportion_cached(
    total: Option<u64>,
    weights: &[u64],
    input: &[Option<u64>],
) -> Vec<Option<u64>> {
    let mut cached = apportion(total, weights);
    let mut excess = 0_u64;
    for (cached, input) in cached.iter_mut().zip(input) {
        if let (Some(cached), Some(input)) = (cached, input) {
            excess = excess.saturating_add(cached.saturating_sub(*input));
            *cached = (*cached).min(*input);
        }
    }
    // Move any remainder into other items' unused input allocation.
    for (cached, input) in cached.iter_mut().zip(input) {
        if let (Some(cached), Some(input)) = (cached, input) {
            let moved = excess.min(input.saturating_sub(*cached));
            *cached += moved;
            excess -= moved;
        }
    }
    cached
}

fn apportion(total: Option<u64>, weights: &[u64]) -> Vec<Option<u64>> {
    let Some(total) = total else {
        return vec![None; weights.len()];
    };
    let weight_sum = weights.iter().sum::<u64>().max(1);
    let mut values = Vec::with_capacity(weights.len());
    let mut used = 0_u64;
    for (index, weight) in weights.iter().enumerate() {
        let value = if index + 1 == weights.len() {
            total.saturating_sub(used)
        } else {
            total.saturating_mul(*weight) / weight_sum
        };
        used = used.saturating_add(value);
        values.push(Some(value));
    }
    values
}

fn request_status_from_error(error: &LlmError) -> &'static str {
    match error {
        LlmError::HttpStatus { status: 429, .. } => "rate_limited",
        // Both are transient timing conditions; surface them as such so the
        // timeout counter tells the truth instead of hiding in `error`.
        LlmError::HttpStatus { status: 408, .. } => "timeout",
        LlmError::HttpStatus { status: 425, .. } => "too_early",
        LlmError::HttpStatus { status, .. } if *status >= 500 => "server_error",
        LlmError::Http(e) if e.is_timeout() => "timeout",
        LlmError::Http(e) if e.is_connect() => "connect_error",
        LlmError::InvalidResponse(msg) if msg.contains("truncated") => "truncated",
        LlmError::InvalidResponse(_) => "invalid_response",
        LlmError::Json(_) => "json_error",
        _ => "error",
    }
}

fn batch_request_metric_status<T>(
    result: &Result<T, LlmError>,
    requested_items: usize,
    returned_items: Option<usize>,
) -> String {
    match result {
        Ok(_) => "ok".to_string(),
        Err(error) if is_incomplete_response_error(error) => returned_items.map_or_else(
            || "incomplete".to_string(),
            |returned| format!("incomplete:{returned}/{requested_items}"),
        ),
        Err(error) => request_status_from_error(error).to_string(),
    }
}

fn is_incomplete_response_error(error: &LlmError) -> bool {
    matches!(
        error,
        LlmError::InvalidResponse(message) if message.starts_with("batch response incomplete:")
    )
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

pub(super) fn request_status_for_controller<T>(result: &Result<T, LlmError>) -> RequestStatus {
    match result {
        Ok(_) => RequestStatus::Ok,
        Err(LlmError::HttpStatus { status: 429, .. }) => RequestStatus::RateLimited,
        Err(LlmError::HttpStatus { status: 408, .. }) => RequestStatus::Timeout,
        Err(LlmError::HttpStatus { status: 425, .. }) => RequestStatus::ServerError,
        Err(LlmError::HttpStatus { status, .. }) if *status >= 500 => RequestStatus::ServerError,
        Err(LlmError::Http(error)) if error.is_timeout() => RequestStatus::Timeout,
        Err(LlmError::Http(error)) if error.is_connect() => RequestStatus::ConnectError,
        Err(LlmError::InvalidResponse(message)) if message.contains("truncated") => {
            RequestStatus::Truncated
        }
        Err(LlmError::InvalidResponse(_)) | Err(LlmError::Json(_)) => RequestStatus::InvalidJson,
        Err(_) => RequestStatus::OtherError,
    }
}

#[cfg(test)]
mod tests {
    use super::{apportion, apportion_cached, provider_safe_validation_error, usage_weight};

    #[test]
    fn cached_apportionment_preserves_totals_without_exceeding_item_input() {
        for weights in [&[1, 1, 1][..], &[1, 2, 10][..]] {
            for total_input in 0..30 {
                let input = apportion(Some(total_input), weights);
                for total_cached in 0..=total_input {
                    let cached = apportion_cached(Some(total_cached), weights, &input);
                    assert_eq!(cached.iter().flatten().sum::<u64>(), total_cached);
                    assert!(
                        cached
                            .iter()
                            .zip(&input)
                            .all(|(cached, input)| cached <= input)
                    );
                }
            }
        }
        assert_eq!(
            apportion_cached(Some(2), &[1, 1, 1], &[Some(1), Some(1), Some(1)]),
            vec![Some(1), Some(0), Some(1)],
        );
        assert_eq!(
            apportion_cached(None, &[1, 1], &[Some(1), Some(1)]),
            vec![None, None]
        );
    }

    #[test]
    fn usage_weights_depend_only_on_source_text() {
        assert_eq!(usage_weight(""), 1);
        assert_eq!(usage_weight("abcdefgh"), 2);
        assert_eq!(usage_weight("春天的雨"), 4);
    }

    #[test]
    fn provider_validation_errors_omit_protected_span_kinds() {
        let error = "error: protected span missing: https://example.com [kind=url]; \
                     warning: protected span missing: E=mc^2 [kind=math]";

        assert_eq!(
            provider_safe_validation_error(error),
            "error: protected span missing: https://example.com; \
             warning: protected span missing: E=mc^2"
        );
    }
}

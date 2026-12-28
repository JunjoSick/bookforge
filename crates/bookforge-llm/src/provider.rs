use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::time::Instant;
use tokio::time::{Duration, sleep};
use tokio_util::sync::CancellationToken;
use tracing::{info, warn};

use bookforge_core::{RetryAfterPolicy, marker::is_marker_token};

pub type Result<T> = std::result::Result<T, LlmError>;

/// Translation responses are request-bounded in normal use; 4 MiB leaves
/// ample room for provider metadata while preventing hostile endpoints from
/// growing the process without limit.
const MAX_PROVIDER_RESPONSE_BODY_BYTES: usize = 4 * 1024 * 1024;
/// Provider error bodies can be verbose, but only a short diagnostic belongs
/// in errors and logs.
const MAX_PROVIDER_ERROR_BODY_BYTES: usize = 8 * 1024;

/// Upper bound on a `Retry-After` hint we are willing to honor, whether the
/// server sent delay-seconds or an HTTP-date. A hostile or buggy endpoint can
/// otherwise stall one request (and with it a whole worker) for hours. Five
/// minutes is generous enough for every documented rate-limit window we have
/// seen in practice while staying far below the old 60s cap's loss of intent:
/// hints beyond the cap are clamped rather than discarded, so the spirit of
/// the header survives.
const MAX_HONORED_RETRY_AFTER_SECS: u64 = 300;

#[derive(Debug, thiserror::Error)]
pub enum LlmError {
    /// The rendered request leaves no output allowance within the configured
    /// context window or output limits. It is detected before dispatch, so no
    /// provider request was sent; splitting the request can resolve it.
    #[error("request exceeds configured budget: {0}")]
    RequestTooLarge(String),

    /// Whole-job request, token, or spend budget ceiling was reached before
    /// sending a new request. Non-retryable and non-splittable.
    #[error("job budget exceeded: {0}")]
    BudgetExceeded(String),

    #[error("provider error: {0}")]
    Provider(String),

    #[error("invalid response: {0}")]
    InvalidResponse(String),

    #[error("JSON error: {0}")]
    Json(#[from] serde_json::Error),

    #[error("HTTP error: {0}")]
    Http(#[from] reqwest::Error),

    #[error("HTTP status {status}: {body}")]
    HttpStatus { status: u16, body: String },
}

pub trait LlmProvider: Send + Sync + 'static {
    fn complete(
        &self,
        request: CompletionRequest,
    ) -> impl std::future::Future<Output = Result<CompletionResponse>> + Send;

    fn capabilities(&self) -> ProviderCapabilities;

    /// Whether this provider/model is a reasoning (chain-of-thought) model
    /// that consumes part of the `max_tokens` budget for internal reasoning.
    /// Defaults to `false`.
    fn is_reasoning(&self) -> bool {
        false
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ProviderCapabilities {
    pub supports_json_response_format: bool,
    pub supports_usage_tokens: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionRequest {
    pub system: String,
    pub user: String,
    pub response_format: ResponseFormat,
    pub temperature: f32,
    pub max_output_tokens: Option<u32>,
    pub metadata: RequestMetadata,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ResponseFormat {
    Text,
    Json,
}

/// Pipeline phase of an actual provider wire attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AttemptPhase {
    Primary,
    Fallback,
    Repair,
    Qa,
    DoubleCheck,
}

/// Terminal outcome of an actual provider wire attempt.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WireAttemptOutcome {
    Success,
    Failure,
    Partial,
    Cancelled,
    Unknown,
}

/// Non-secret metadata recorded right before a wire send begins.
#[derive(Debug, Clone)]
pub struct WireAttemptStart {
    pub provider: String,
    pub model: String,
    pub phase: Option<AttemptPhase>,
    pub batch_id: Option<String>,
    pub segment_ids: Vec<String>,
    pub attempt_in_call: usize,
    pub retry_reason: Option<String>,
    pub estimated_input_tokens: u64,
    pub max_output_tokens: Option<u32>,
}

/// Non-secret metadata recorded once an actual wire send completes, fails, or
/// is cancelled. Never contains API keys, prompt text, or model prose.
#[derive(Debug, Clone)]
pub struct WireAttemptFinish {
    pub outcome: WireAttemptOutcome,
    pub http_status: Option<u16>,
    pub finish_reason: Option<FinishReason>,
    pub retry_reason: Option<String>,
    pub latency_ms: u64,
    pub error_summary: Option<String>,
    pub input_tokens: Option<u64>,
    pub input_cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
}

/// Observer invoked once per actual provider wire send (including retries,
/// batch splits, repairs, fallback, QA, and double-check). Returning
/// `Err(LlmError::BudgetExceeded(..))` from `begin_attempt` prevents the send.
pub trait WireAttemptObserver: Send + Sync + 'static {
    fn begin_attempt<'a>(
        &'a self,
        start: WireAttemptStart,
    ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>>;

    fn finish_attempt(&self, attempt_uid: &str, finish: WireAttemptFinish);
}

struct WireAttemptGuard {
    observer: Option<Arc<dyn WireAttemptObserver>>,
    attempt_uid: Option<String>,
    started: Instant,
}

impl WireAttemptGuard {
    async fn begin(
        observer: &Option<Arc<dyn WireAttemptObserver>>,
        start: WireAttemptStart,
    ) -> Result<Self> {
        let started = Instant::now();
        let Some(obs) = observer.as_ref() else {
            return Ok(Self {
                observer: None,
                attempt_uid: None,
                started,
            });
        };
        let uid = obs.begin_attempt(start).await?;
        Ok(Self {
            observer: Some(Arc::clone(obs)),
            attempt_uid: Some(uid),
            started,
        })
    }

    fn finish(mut self, finish: WireAttemptFinish) {
        if let (Some(observer), Some(uid)) = (self.observer.take(), self.attempt_uid.take()) {
            observer.finish_attempt(&uid, finish);
        }
    }
}

impl Drop for WireAttemptGuard {
    fn drop(&mut self) {
        if let (Some(observer), Some(uid)) = (self.observer.take(), self.attempt_uid.take()) {
            observer.finish_attempt(
                &uid,
                WireAttemptFinish {
                    outcome: WireAttemptOutcome::Cancelled,
                    http_status: None,
                    finish_reason: None,
                    retry_reason: Some("cancelled_or_dropped".to_string()),
                    latency_ms: self.started.elapsed().as_millis() as u64,
                    error_summary: Some("request cancelled while in flight".to_string()),
                    input_tokens: None,
                    input_cached_tokens: None,
                    output_tokens: None,
                },
            );
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct RequestMetadata {
    pub segment_id: Option<String>,
    pub block_ids: Vec<String>,
    pub prompt_template: Option<String>,
    pub prompt_version: Option<String>,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub source_checksum: Option<String>,
    /// Runtime override revision frozen at the request boundary. `None` is
    /// retained for library callers that do not opt into live settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub runtime_config_revision: Option<u64>,
    /// Provider-internal attempt limit frozen for this complete call.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider_max_attempts: Option<usize>,
    /// Optional batch identifier for multi-segment or repair/review calls.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub batch_id: Option<String>,
    /// Real segment IDs served by this request (1 for single-segment calls,
    /// N for batch/repair/QA/double-check calls).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub segment_ids: Vec<String>,
    /// Explicit pipeline phase when known by the caller.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub phase: Option<AttemptPhase>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CompletionResponse {
    pub content: String,
    pub input_tokens: Option<u64>,
    pub input_cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub finish_reason: FinishReason,
    pub provider_latency_ms: u64,
    pub raw: serde_json::Value,
}

/// Provider-reported token usage for one or more responses.
///
/// `None` means the provider reported nothing for that field; once any
/// response reports a value, sums treat the missing ones as zero.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct TokenUsage {
    pub input: Option<u64>,
    pub cached_input: Option<u64>,
    pub output: Option<u64>,
}

impl TokenUsage {
    pub(crate) fn add(&mut self, other: Self) {
        fn sum(left: Option<u64>, right: Option<u64>) -> Option<u64> {
            match (left, right) {
                (None, None) => None,
                (left, right) => Some(left.unwrap_or(0).saturating_add(right.unwrap_or(0))),
            }
        }
        self.input = sum(self.input, other.input);
        self.cached_input = sum(self.cached_input, other.cached_input);
        self.output = sum(self.output, other.output);
    }
}

impl From<&CompletionResponse> for TokenUsage {
    fn from(response: &CompletionResponse) -> Self {
        Self {
            input: response.input_tokens,
            cached_input: response.input_cached_tokens,
            output: response.output_tokens,
        }
    }
}

impl CompletionResponse {
    /// Whether the response reports reasoning text, reasoning details, or
    /// reasoning token usage. Some gateways hide the reasoning text and expose
    /// only its usage, which still consumes the `max_tokens` budget.
    pub fn is_reasoning_response(&self) -> bool {
        response_has_reasoning(&self.raw)
    }
}

fn response_has_reasoning(raw: &Value) -> bool {
    ["reasoning_content", "reasoning"].iter().any(|field| {
        raw.pointer(&format!("/choices/0/message/{field}"))
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    }) || raw
        .pointer("/choices/0/message/reasoning_details")
        .and_then(Value::as_array)
        .is_some_and(|details| !details.is_empty())
        || raw
            .get("content")
            .and_then(Value::as_array)
            .is_some_and(|blocks| {
                blocks.iter().any(|block| {
                    block.get("type").and_then(Value::as_str) == Some("thinking")
                        && block
                            .get("thinking")
                            .and_then(Value::as_str)
                            .is_some_and(|text| !text.is_empty())
                })
            })
        || raw
            .pointer("/candidates/0/content/parts")
            .and_then(Value::as_array)
            .is_some_and(|parts| {
                parts
                    .iter()
                    .any(|part| part.get("thought").and_then(Value::as_bool) == Some(true))
            })
        || raw
            .pointer("/usageMetadata/thoughtsTokenCount")
            .and_then(Value::as_u64)
            .is_some_and(|tokens| tokens > 0)
        || reasoning_tokens(raw).is_some_and(|tokens| tokens > 0)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum FinishReason {
    Stop,
    Length,
    ContentFilter,
    ToolCalls,
    Unknown,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MockMode {
    Identity,
    PrefixTarget,
    Uppercase,
    MalformedJson,
    WrongSegmentId,
}

#[derive(Clone)]
pub struct MockProvider {
    mode: MockMode,
    target_language: String,
    attempt_observer: Option<Arc<dyn WireAttemptObserver>>,
    cancel_token: CancellationToken,
}

impl std::fmt::Debug for MockProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("MockProvider")
            .field("mode", &self.mode)
            .field("target_language", &self.target_language)
            .finish()
    }
}

impl MockProvider {
    pub fn new(mode: MockMode, target_language: impl Into<String>) -> Self {
        Self {
            mode,
            target_language: target_language.into(),
            attempt_observer: None,
            cancel_token: CancellationToken::new(),
        }
    }

    pub fn with_attempt_observer(mut self, observer: Arc<dyn WireAttemptObserver>) -> Self {
        self.attempt_observer = Some(observer);
        self
    }

    pub fn with_cancel(mut self, cancel_token: CancellationToken) -> Self {
        self.cancel_token = cancel_token;
        self
    }
}

fn resolved_segment_ids(metadata: &RequestMetadata) -> Vec<String> {
    if !metadata.segment_ids.is_empty() {
        return metadata.segment_ids.clone();
    }
    match metadata.segment_id.as_deref() {
        Some(id) if !id.starts_with("batch_") => vec![id.to_owned()],
        _ => Vec::new(),
    }
}

fn resolved_attempt_phase(metadata: &RequestMetadata) -> Option<AttemptPhase> {
    if metadata.phase.is_some() {
        return metadata.phase;
    }
    match metadata.prompt_template.as_deref() {
        Some("qa_batch" | "qa_segment") => Some(AttemptPhase::Qa),
        Some(
            "double_check_batch" | "correct_batch" | "editorial_consistency" | "editorial_audit",
        ) => Some(AttemptPhase::DoubleCheck),
        Some("batch_repair") => Some(AttemptPhase::Repair),
        _ => None,
    }
}

impl LlmProvider for MockProvider {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        if self.cancel_token.is_cancelled() {
            return Err(LlmError::Provider("interrupted by user".to_string()));
        }
        let started = Instant::now();
        let template = request
            .metadata
            .prompt_template
            .as_deref()
            .unwrap_or("translate_segment");
        let estimated_input_tokens =
            estimate_tokens(&request.system).saturating_add(estimate_tokens(&request.user));
        let guard = WireAttemptGuard::begin(
            &self.attempt_observer,
            WireAttemptStart {
                provider: request
                    .metadata
                    .provider
                    .clone()
                    .unwrap_or_else(|| "mock".to_string()),
                model: request
                    .metadata
                    .model
                    .clone()
                    .unwrap_or_else(|| format!("mock-{:?}", self.mode).to_ascii_lowercase()),
                phase: resolved_attempt_phase(&request.metadata),
                batch_id: request.metadata.batch_id.clone(),
                segment_ids: resolved_segment_ids(&request.metadata),
                attempt_in_call: 1,
                retry_reason: None,
                estimated_input_tokens,
                max_output_tokens: request.max_output_tokens,
            },
        )
        .await?;

        if let Some(delay_ms) = mock_delay_ms(template)
            && cancelable(
                &self.cancel_token,
                tokio::time::sleep(Duration::from_millis(delay_ms)),
            )
            .await
            .is_err()
        {
            guard.finish(WireAttemptFinish {
                outcome: WireAttemptOutcome::Cancelled,
                http_status: None,
                finish_reason: None,
                retry_reason: Some("cancelled".to_string()),
                latency_ms: started.elapsed().as_millis() as u64,
                error_summary: Some("cancelled while mock request in flight".to_string()),
                input_tokens: None,
                input_cached_tokens: None,
                output_tokens: None,
            });
            return Err(LlmError::Provider("interrupted by user".to_string()));
        }
        if cancelable(&self.cancel_token, await_mock_release_gate())
            .await
            .is_err()
        {
            guard.finish(WireAttemptFinish {
                outcome: WireAttemptOutcome::Cancelled,
                http_status: None,
                finish_reason: None,
                retry_reason: Some("cancelled".to_string()),
                latency_ms: started.elapsed().as_millis() as u64,
                error_summary: Some("cancelled while mock request in flight".to_string()),
                input_tokens: None,
                input_cached_tokens: None,
                output_tokens: None,
            });
            return Err(LlmError::Provider("interrupted by user".to_string()));
        }

        if self.mode == MockMode::MalformedJson {
            let input_tokens = Some(estimate_tokens(&request.user));
            let latency_ms = started.elapsed().as_millis() as u64;
            guard.finish(WireAttemptFinish {
                outcome: WireAttemptOutcome::Success,
                http_status: None,
                finish_reason: Some(FinishReason::Stop),
                retry_reason: None,
                latency_ms,
                error_summary: None,
                input_tokens,
                input_cached_tokens: Some(0),
                output_tokens: None,
            });
            return Ok(CompletionResponse {
                content: "{not valid json".to_string(),
                input_tokens,
                input_cached_tokens: Some(0),
                output_tokens: None,
                finish_reason: FinishReason::Stop,
                provider_latency_ms: latency_ms,
                raw: json!({"provider": "mock", "mode": "malformed_json"}),
            });
        }

        let block_ids = &request.metadata.block_ids;

        let content = if template == "glossary_propose" {
            let proposals = extract_json_array_after_label(&request.user, "Candidates:")
                .into_iter()
                .filter_map(|entry| {
                    let id = entry.get("id")?.as_i64()?;
                    let source = entry
                        .get("source_text")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    Some(json!({
                        "id": id,
                        "target_text": transform_text(
                            self.mode,
                            &self.target_language,
                            source,
                        ),
                        "policy": "recreate",
                        "reason": "Mock proposal for offline testing.",
                    }))
                })
                .collect::<Vec<_>>();
            serde_json::to_string(&json!({ "proposals": proposals }))?
        } else if template == "qa_batch" {
            let reviews = extract_qa_batch_item_ids(&request.user)
                .into_iter()
                .map(|id| {
                    let review_id = if self.mode == MockMode::WrongSegmentId {
                        "wrong_segment".to_string()
                    } else {
                        id
                    };
                    json!({
                        "id": review_id,
                        "verdict": "pass",
                        "issues": [],
                    })
                })
                .collect::<Vec<_>>();
            serde_json::to_string(&json!({ "reviews": reviews }))?
        } else if template == "double_check_batch" {
            let force_fail = std::env::var("BOOKFORGE_MOCK_DOUBLE_CHECK_FAIL").is_ok();
            let items = extract_batch_items(&request.user)
                .into_iter()
                .filter_map(|entry| {
                    let id = entry.get("id")?.as_str()?.to_string();
                    let issues = if force_fail {
                        vec![json!({
                            "severity": "major",
                            "kind": "mock_double_check",
                            "message": "mock double-check requested correction",
                            "source_excerpt": null,
                            "translation_excerpt": null,
                            "needs_correction": true,
                        })]
                    } else {
                        Vec::new()
                    };
                    Some(json!({
                        "id": id,
                        "verdict": if force_fail { "fail" } else { "pass" },
                        "issues": issues,
                    }))
                })
                .collect::<Vec<_>>();
            serde_json::to_string(&json!({ "items": items }))?
        } else if template == "book_bible" {
            serde_json::to_string(&json!({
                "summary": format!("Offline mock Book Bible prepared for {}.", self.target_language),
                "entities": [{
                    "source_name": "Captain Vera",
                    "target_name": "Captain Vera",
                    "gender_target": "f",
                    "role": "protagonist",
                    "notes": "Keep spelling consistent across every chapter."
                }],
                "glossary_terms": [{
                    "source_text": "Harbor Watch",
                    "target_text": format!("Harbor Watch ({})", self.target_language),
                    "category": "place",
                    "notes": "Canonical institutional rendering.",
                    "case_sensitive": false
                }],
                "style": {
                    "narration": format!("Natural literary prose in {}.", self.target_language),
                    "narration_tense": "consistent narrative past tense",
                    "dialogue_default": "natural direct speech matching character register",
                    "loanword_policy": "translate conceptual terms; preserve proper names",
                    "narrator_register": "measured and clear",
                    "preserve_anglicisms": false,
                    "target_audience": "general readers",
                    "do_not_translate": ["BookForge"],
                    "preserve_punctuation": ["« »", "’"],
                    "free_text_instructions": "Maintain consistent quotation marks, apostrophes, and terminology from Chapter 1 onward."
                }
            }))?
        } else if template == "editorial_consistency" {
            serde_json::to_string(&json!({
                "summary": "Mock editorial consistency check completed with 1 canonical convention.",
                "consistency_rules": [{
                    "topic": "Typography",
                    "canonical_form": "Consistent quotation style across chapters",
                    "variants_found": ["straight quotes", "guillemets"],
                    "guidance": "Keep consistent quotation marks and terminology across every chapter."
                }],
                "inconsistencies": []
            }))?
        } else if template == "editorial_audit" {
            let items = extract_json_array_after_label(
                &request.user,
                "Review these translated blocks in reading order:",
            );
            let mut emitted_sample = false;
            let audited = items
                .into_iter()
                .filter_map(|entry| {
                    let id = entry.get("id")?.as_str()?.to_string();
                    let source = entry
                        .get("source")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    let translation = entry
                        .get("translation")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    if !emitted_sample
                        && !translation.trim().is_empty()
                        && !translation.trim_end().ends_with("(reviewed)")
                    {
                        emitted_sample = true;
                        let suggested = format!("{} (reviewed)", translation.trim_end());
                        Some(json!({
                            "id": id,
                            "verdict": "issue",
                            "issues": [{
                                "severity": "high",
                                "kind": "inconsistency",
                                "message": "Mock editorial reviewer suggested a canonical phrasing fix.",
                                "source_excerpt": source.chars().take(80).collect::<String>(),
                                "translation_excerpt": translation.chars().take(80).collect::<String>(),
                                "suggested_translation": suggested,
                            }]
                        }))
                    } else {
                        Some(json!({
                            "id": id,
                            "verdict": "ok",
                            "issues": []
                        }))
                    }
                })
                .collect::<Vec<_>>();
            serde_json::to_string(&json!({ "items": audited }))?
        } else if template == "correct_batch" {
            let items = extract_json_array_after_label(&request.user, "Items:")
                .into_iter()
                .filter_map(|entry| {
                    let id = entry.get("id")?.as_str()?.to_string();
                    let current = entry
                        .get("current_translation")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or_default();
                    Some(json!({
                        "id": id,
                        "corrected_translation": format!("{current} [corrected]"),
                    }))
                })
                .collect::<Vec<_>>();
            serde_json::to_string(&json!({ "items": items }))?
        } else if template.starts_with("translate_batch_") {
            let items = extract_batch_items(&request.user)
                .into_iter()
                .filter_map(|entry| {
                    let id = entry.get("id")?.as_str()?.to_string();
                    let response_id = if self.mode == MockMode::WrongSegmentId {
                        "wrong_segment".to_string()
                    } else {
                        id
                    };
                    if template.contains("run_preserving") {
                        let runs = entry
                            .get("runs")
                            .and_then(serde_json::Value::as_array)
                            .map(|runs| {
                                runs.iter()
                                    .filter_map(|run| {
                                        let id = run.get("id")?.as_str()?;
                                        let source = run.get("text")?.as_str().unwrap_or_default();
                                        Some(json!({
                                            "id": id,
                                            "text": transform_run_text(
                                                self.mode,
                                                &self.target_language,
                                                source,
                                            ),
                                        }))
                                    })
                                    .collect::<Vec<_>>()
                            })
                            .unwrap_or_default();
                        Some(json!({
                            "id": response_id,
                            "runs": runs,
                        }))
                    } else {
                        let source = entry
                            .get("text")
                            .and_then(serde_json::Value::as_str)
                            .unwrap_or_default();
                        Some(json!({
                            "id": response_id,
                            "translation": transform_text(
                                self.mode,
                                &self.target_language,
                                source,
                            ),
                        }))
                    }
                })
                .collect::<Vec<_>>();
            serde_json::to_string(&json!({ "items": items }))?
        } else {
            let segment_id = request.metadata.segment_id.clone().ok_or_else(|| {
                LlmError::Provider("mock request is missing segment_id".to_string())
            })?;
            let response_segment_id = if self.mode == MockMode::WrongSegmentId {
                "wrong_segment".to_string()
            } else {
                segment_id
            };

            match template {
                "translate_marker_safe" => {
                    let block_sources = extract_block_sources_from_json(&request.user, block_ids);
                    let blocks = block_ids
                        .iter()
                        .map(|block_id| {
                            let source = block_sources
                                .get(block_id.as_str())
                                .cloned()
                                .unwrap_or_default();
                            let translated =
                                transform_text(self.mode, &self.target_language, &source);
                            json!({
                                "block_id": block_id,
                                "translation": translated,
                            })
                        })
                        .collect::<Vec<_>>();
                    serde_json::to_string(&json!({
                        "segment_id": response_segment_id,
                        "blocks": blocks,
                    }))?
                }
                "translate_run_preserving" => {
                    let run_sources = extract_run_sources_from_json(&request.user, block_ids);
                    let blocks = block_ids
                        .iter()
                        .map(|block_id| {
                            let runs = run_sources
                                .get(block_id.as_str())
                                .cloned()
                                .unwrap_or_default()
                                .into_iter()
                                .map(|(id, source)| {
                                    json!({
                                        "id": id,
                                        "text": transform_run_text(
                                            self.mode,
                                            &self.target_language,
                                            &source,
                                        ),
                                    })
                                })
                                .collect::<Vec<_>>();
                            json!({
                                "block_id": block_id,
                                "translated_runs": runs,
                            })
                        })
                        .collect::<Vec<_>>();
                    serde_json::to_string(&json!({
                        "segment_id": response_segment_id,
                        "blocks": blocks,
                    }))?
                }
                "qa_segment" => serde_json::to_string(&json!({
                    "segment_id": response_segment_id,
                    "verdict": "pass",
                    "issues": [],
                }))?,
                _ => {
                    let source =
                        extract_plain_source(&request.user).unwrap_or_else(|| request.user.clone());
                    let translation = transform_text(self.mode, &self.target_language, &source);
                    serde_json::to_string(&json!({
                        "segment_id": response_segment_id,
                        "translation": translation,
                    }))?
                }
            }
        };

        let input_tokens = Some(estimate_tokens(&request.user));
        let output_tokens = Some(estimate_tokens(&content));
        let latency_ms = started.elapsed().as_millis() as u64;
        guard.finish(WireAttemptFinish {
            outcome: WireAttemptOutcome::Success,
            http_status: None,
            finish_reason: Some(FinishReason::Stop),
            retry_reason: None,
            latency_ms,
            error_summary: None,
            input_tokens,
            input_cached_tokens: Some(0),
            output_tokens,
        });

        Ok(CompletionResponse {
            input_tokens,
            input_cached_tokens: Some(0),
            output_tokens,
            finish_reason: FinishReason::Stop,
            provider_latency_ms: latency_ms,
            raw: json!({
                "provider": "mock",
                "mode": format!("{:?}", self.mode),
                "template": template,
            }),
            content,
        })
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_json_response_format: true,
            supports_usage_tokens: true,
        }
    }
}

fn transform_run_text(mode: MockMode, target_language: &str, source: &str) -> String {
    if is_marker_token(source) {
        source.to_string()
    } else {
        transform_text(mode, target_language, source)
    }
}

fn transform_text(mode: MockMode, target_language: &str, source: &str) -> String {
    match mode {
        MockMode::Identity | MockMode::WrongSegmentId => source.to_string(),
        MockMode::PrefixTarget => format!("[{target_language}] {source}"),
        MockMode::Uppercase => source.to_uppercase(),
        MockMode::MalformedJson => unreachable!("handled above"),
    }
}

/// Park every mock request until the file named by `BOOKFORGE_MOCK_RELEASE_FILE`
/// exists.
///
/// `BOOKFORGE_MOCK_DELAY_MS` only widens a timing window; a lifecycle test that
/// needs a provider request to still be in flight while it drives a control-file
/// transition has to guess how much of that window the machine will eat, which
/// makes it flaky under parallel load. This gate turns the window into a
/// handshake: the run emits `RequestStarted`, blocks here, and the test releases
/// it once it has observed the state it wanted to set up. The elapsed bound only
/// exists so a test that panics before writing the release file cannot leave an
/// immortal child process behind.
async fn await_mock_release_gate() {
    let Ok(path) = std::env::var("BOOKFORGE_MOCK_RELEASE_FILE") else {
        return;
    };
    let path = std::path::PathBuf::from(path);
    let deadline = Instant::now() + Duration::from_secs(120);
    while !path.exists() {
        if Instant::now() >= deadline {
            warn!(
                path = %path.display(),
                "mock release gate timed out; continuing without release"
            );
            return;
        }
        sleep(Duration::from_millis(10)).await;
    }
}

fn mock_delay_ms(template: &str) -> Option<u64> {
    let stage_env = match template {
        "qa_batch" | "qa_segment" => Some("BOOKFORGE_MOCK_QA_DELAY_MS"),
        "double_check_batch" => Some("BOOKFORGE_MOCK_DOUBLE_CHECK_DELAY_MS"),
        "correct_batch" => Some("BOOKFORGE_MOCK_CORRECTION_DELAY_MS"),
        _ => None,
    };
    stage_env
        .and_then(|name| std::env::var(name).ok())
        .or_else(|| std::env::var("BOOKFORGE_MOCK_DELAY_MS").ok())
        .and_then(|value| value.parse::<u64>().ok())
}

/// Recover per-block source strings from a rendered marker-safe user prompt.
/// The caller embeds blocks as a JSON array under `Source blocks:`; the mock
/// parses it back so test translations transform the actual source text rather
/// than the whole rendered prompt.
fn extract_block_sources_from_json<'a>(
    user_prompt: &str,
    block_ids: &'a [String],
) -> std::collections::BTreeMap<&'a str, String> {
    let mut sources = std::collections::BTreeMap::new();
    let Some(marker) = user_prompt.find("Source blocks:") else {
        return sources;
    };
    let after = &user_prompt[marker..];
    let Some(start) = after.find('[') else {
        return sources;
    };
    let array_slice = &after[start..];
    let mut depth = 0usize;
    let mut end_index = None;
    for (offset, ch) in array_slice.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    end_index = Some(offset + ch.len_utf8());
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end) = end_index else {
        return sources;
    };
    let array_text = &array_slice[..end];
    let parsed: Vec<serde_json::Value> = match serde_json::from_str(array_text) {
        Ok(value) => value,
        Err(_) => return sources,
    };
    for entry in parsed {
        let Some(block_id) = entry.get("block_id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let text = entry
            .get("text")
            .and_then(serde_json::Value::as_str)
            .unwrap_or("")
            .to_string();
        if let Some(known) = block_ids.iter().find(|known| known.as_str() == block_id) {
            sources.insert(known.as_str(), text);
        }
    }
    sources
}

fn extract_run_sources_from_json<'a>(
    user_prompt: &str,
    block_ids: &'a [String],
) -> std::collections::BTreeMap<&'a str, Vec<(String, String)>> {
    let mut sources = std::collections::BTreeMap::new();
    let Some(marker) = user_prompt.find("Source blocks and runs:") else {
        return sources;
    };
    let after = &user_prompt[marker..];
    let Some(start) = after.find('[') else {
        return sources;
    };
    let array_slice = &after[start..];
    let mut depth = 0usize;
    let mut end_index = None;
    for (offset, ch) in array_slice.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    end_index = Some(offset + ch.len_utf8());
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end) = end_index else {
        return sources;
    };
    let array_text = &array_slice[..end];
    let parsed: Vec<serde_json::Value> = match serde_json::from_str(array_text) {
        Ok(value) => value,
        Err(_) => return sources,
    };

    for entry in parsed {
        let Some(block_id) = entry.get("block_id").and_then(serde_json::Value::as_str) else {
            continue;
        };
        let Some(known) = block_ids.iter().find(|known| known.as_str() == block_id) else {
            continue;
        };
        let runs = entry
            .get("runs")
            .and_then(serde_json::Value::as_array)
            .map(|runs| {
                runs.iter()
                    .filter_map(|run| {
                        Some((
                            run.get("id")?.as_str()?.to_string(),
                            run.get("text")?.as_str()?.to_string(),
                        ))
                    })
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        sources.insert(known.as_str(), runs);
    }

    sources
}

fn extract_qa_batch_item_ids(user_prompt: &str) -> Vec<String> {
    user_prompt
        .lines()
        .rev()
        .find_map(|line| {
            let trimmed = line.trim_start();
            if !trimmed.starts_with('[') {
                return None;
            }
            let parsed: Vec<serde_json::Value> = serde_json::from_str(trimmed).ok()?;
            let ids = parsed
                .into_iter()
                .filter_map(|entry| {
                    entry
                        .get("id")
                        .and_then(serde_json::Value::as_str)
                        .map(ToString::to_string)
                })
                .collect::<Vec<_>>();
            if ids.is_empty() { None } else { Some(ids) }
        })
        .unwrap_or_default()
}

fn extract_batch_items(user_prompt: &str) -> Vec<serde_json::Value> {
    user_prompt
        .lines()
        .rev()
        .find_map(|line| {
            let trimmed = line.trim_start();
            if !trimmed.starts_with('[') {
                return None;
            }
            let parsed: Vec<serde_json::Value> = serde_json::from_str(trimmed).ok()?;
            if parsed.is_empty() {
                None
            } else {
                Some(parsed)
            }
        })
        .unwrap_or_default()
}

fn extract_json_array_after_label(user_prompt: &str, label: &str) -> Vec<serde_json::Value> {
    let Some(label_index) = user_prompt.find(label) else {
        return Vec::new();
    };
    let after_label = &user_prompt[label_index + label.len()..];
    let Some(start) = after_label.find('[') else {
        return Vec::new();
    };
    let array_slice = &after_label[start..];
    let mut depth = 0usize;
    let mut end_index = None;
    for (offset, ch) in array_slice.char_indices() {
        match ch {
            '[' => depth += 1,
            ']' => {
                depth = depth.saturating_sub(1);
                if depth == 0 {
                    end_index = Some(offset + ch.len_utf8());
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(end) = end_index else {
        return Vec::new();
    };
    serde_json::from_str(&array_slice[..end]).unwrap_or_default()
}

/// Recover the plain-mode source segment from a rendered prompt by reading
/// the contents of the ` ```txt ... ``` ` block that follows `Source segment:`.
fn extract_plain_source(user_prompt: &str) -> Option<String> {
    let header = user_prompt.find("Source segment:")?;
    let after_header = &user_prompt[header..];
    let fence = after_header.find("```txt")?;
    let after_fence = &after_header[fence + "```txt".len()..];
    let body_start = after_fence.find('\n').map(|n| n + 1)?;
    let body = &after_fence[body_start..];
    let end = body.find("```")?;
    Some(body[..end].trim_end_matches('\n').to_string())
}

fn estimate_tokens(text: &str) -> u64 {
    bookforge_core::segment::estimate_tokens(text).max(1) as u64
}

fn cached_input_tokens(raw: &Value) -> Option<u64> {
    raw.pointer("/usage/prompt_tokens_details/cached_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            raw.pointer("/usage/input_tokens_details/cached_tokens")
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            raw.pointer("/usage/input_token_details/cache_read")
                .and_then(Value::as_u64)
        })
        .or_else(|| {
            raw.pointer("/usage/cache_read_input_tokens")
                .and_then(Value::as_u64)
        })
        .or(Some(0))
}

fn reasoning_tokens(raw: &Value) -> Option<u64> {
    raw.pointer("/usage/completion_tokens_details/reasoning_tokens")
        .and_then(Value::as_u64)
        .or_else(|| {
            raw.pointer("/usage/output_tokens_details/reasoning_tokens")
                .and_then(Value::as_u64)
        })
}

/// Return the provider's billable output-token aggregate.
///
/// OpenAI, OpenRouter, and DeepSeek define reasoning tokens as a subset of
/// `completion_tokens`, so adding the detailed count would double-count them.
/// A few OpenAI-compatible gateways have returned visible completion tokens
/// separately while keeping `total_tokens` correct, however. Taking the larger
/// of `completion_tokens` and `total_tokens - prompt_tokens` handles both shapes
/// without double-counting standards-compliant responses. The reasoning detail
/// is a final fallback for partial usage objects.
fn billable_output_tokens(raw: &Value) -> Option<u64> {
    let completion_tokens = raw
        .pointer("/usage/completion_tokens")
        .and_then(Value::as_u64);
    let output_from_total = raw
        .pointer("/usage/total_tokens")
        .and_then(Value::as_u64)
        .zip(raw.pointer("/usage/prompt_tokens").and_then(Value::as_u64))
        .map(|(total, prompt)| total.saturating_sub(prompt));

    completion_tokens
        .into_iter()
        .chain(output_from_total)
        .max()
        .or_else(|| reasoning_tokens(raw))
}

#[derive(Debug, Clone)]
pub struct OpenAiCompatibleConfig {
    pub base_url: String,
    pub api_key_env: String,
    pub model: String,
    pub timeout_seconds: u64,
    pub provider_max_attempts: usize,
    pub reasoning_mode: bookforge_core::ReasoningMode,
    pub retry_after_policy: RetryAfterPolicy,
    pub max_backoff_seconds: u64,
    pub max_idle_per_host: usize,
    pub json_mode: bookforge_core::JsonMode,
}

impl OpenAiCompatibleConfig {
    pub fn deepseek(model: Option<String>) -> Self {
        Self {
            base_url: "https://api.deepseek.com/v1".to_string(),
            api_key_env: "DEEPSEEK_API_KEY".to_string(),
            model: model.unwrap_or_else(|| "deepseek-v4-flash".to_string()),
            timeout_seconds: 120,
            provider_max_attempts: 6,
            reasoning_mode: bookforge_core::ReasoningMode::Auto,
            retry_after_policy: RetryAfterPolicy::JitteredExponential,
            max_backoff_seconds: 60,
            max_idle_per_host: 32,
            json_mode: bookforge_core::JsonMode::Auto,
        }
    }
}

pub struct OpenAiCompatibleProvider {
    config: OpenAiCompatibleConfig,
    dialect: crate::provider_dialects::WireDialect,
    client: reqwest::Client,
    /// The total timeout actually baked into `client` (the configured timeout,
    /// raised to the ≥300s reasoning floor when applicable). Per-request
    /// timeout extensions are computed against this value so they can never
    /// accidentally *shorten* the client default.
    client_timeout_seconds: u64,
    reasoning_detected: AtomicBool,
    response_format_supported: AtomicBool,
    thinking_warning_emitted: AtomicBool,
    collapsed_budget_warning_emitted: AtomicBool,
    timeout_extension_emitted: AtomicBool,
    attempt_observer: Option<Arc<dyn WireAttemptObserver>>,
    bearer_credential: Option<String>,
    pub cancel_token: CancellationToken,
}

impl std::fmt::Debug for OpenAiCompatibleProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("OpenAiCompatibleProvider")
            .field("config", &self.config)
            .field("dialect", &self.dialect)
            .field("client_timeout_seconds", &self.client_timeout_seconds)
            .field("has_attempt_observer", &self.attempt_observer.is_some())
            .finish()
    }
}

impl Clone for OpenAiCompatibleProvider {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            dialect: self.dialect,
            client: self.client.clone(),
            client_timeout_seconds: self.client_timeout_seconds,
            reasoning_detected: AtomicBool::new(self.reasoning_detected.load(Ordering::Relaxed)),
            response_format_supported: AtomicBool::new(
                self.response_format_supported.load(Ordering::Relaxed),
            ),
            thinking_warning_emitted: AtomicBool::new(
                self.thinking_warning_emitted.load(Ordering::Relaxed),
            ),
            collapsed_budget_warning_emitted: AtomicBool::new(
                self.collapsed_budget_warning_emitted
                    .load(Ordering::Relaxed),
            ),
            timeout_extension_emitted: AtomicBool::new(
                self.timeout_extension_emitted.load(Ordering::Relaxed),
            ),
            attempt_observer: self.attempt_observer.clone(),
            bearer_credential: self.bearer_credential.clone(),
            cancel_token: self.cancel_token.clone(),
        }
    }
}

impl OpenAiCompatibleProvider {
    pub fn new(config: OpenAiCompatibleConfig) -> Result<Self> {
        Self::new_with_cancel(config, CancellationToken::new())
    }

    pub fn new_with_cancel(
        config: OpenAiCompatibleConfig,
        cancel_token: CancellationToken,
    ) -> Result<Self> {
        // Names alone are not the whole story (see `model_ships_with_thinking`):
        // a request that explicitly disables thinking never spends its output
        // budget on hidden chain-of-thought, so it needs neither the x3
        // multiplier nor the ≥300s timeout floor. Runtime detection on
        // `reasoning_content` still flips this back on if an endpoint thinks
        // anyway.
        let bootstrapped_reasoning = bootstrapped_reasoning(&config);
        let effective_timeout = if bootstrapped_reasoning {
            config.timeout_seconds.max(300)
        } else {
            config.timeout_seconds
        };
        let client = reqwest::Client::builder()
            .connect_timeout(Duration::from_secs(30))
            .timeout(Duration::from_secs(effective_timeout))
            .pool_idle_timeout(Duration::from_secs(90))
            .pool_max_idle_per_host(config.max_idle_per_host)
            .tcp_keepalive(Duration::from_secs(60))
            .build()?;
        let dialect =
            crate::provider_dialects::WireDialect::infer(&config.base_url, &config.api_key_env);
        Ok(Self {
            config,
            dialect,
            client,
            client_timeout_seconds: effective_timeout,
            reasoning_detected: AtomicBool::new(bootstrapped_reasoning),
            response_format_supported: AtomicBool::new(true),
            thinking_warning_emitted: AtomicBool::new(false),
            collapsed_budget_warning_emitted: AtomicBool::new(false),
            timeout_extension_emitted: AtomicBool::new(false),
            attempt_observer: None,
            bearer_credential: None,
            cancel_token,
        })
    }

    pub fn with_attempt_observer(mut self, observer: Arc<dyn WireAttemptObserver>) -> Self {
        self.attempt_observer = Some(observer);
        self
    }

    /// Supply an in-memory bearer credential directly without mutating process
    /// environment variables (used by the local dashboard server for remembered
    /// session credentials). Never logged or formatted in `Debug`.
    pub fn with_bearer_credential(mut self, credential: Option<String>) -> Self {
        self.bearer_credential = credential.filter(|v| !v.trim().is_empty());
        self
    }

    /// Explicitly override the inferred wire protocol dialect (e.g. for custom
    /// Anthropic or Gemini proxy endpoints).
    pub fn with_dialect(mut self, dialect: crate::provider_dialects::WireDialect) -> Self {
        self.dialect = dialect;
        self
    }

    pub fn dialect(&self) -> crate::provider_dialects::WireDialect {
        self.dialect
    }

    pub fn model(&self) -> &str {
        &self.config.model
    }

    fn request_body(&self, request: &CompletionRequest) -> Value {
        let use_response_format = request.response_format == ResponseFormat::Json
            && match self.config.json_mode {
                bookforge_core::JsonMode::PromptOnly => false,
                bookforge_core::JsonMode::ResponseFormat => true,
                bookforge_core::JsonMode::Auto => {
                    self.response_format_supported.load(Ordering::Relaxed)
                }
            };
        match self.dialect {
            crate::provider_dialects::WireDialect::Anthropic => {
                return crate::provider_dialects::build_anthropic_body(&self.config, request);
            }
            crate::provider_dialects::WireDialect::Gemini => {
                return crate::provider_dialects::build_gemini_body(
                    &self.config,
                    request,
                    use_response_format,
                );
            }
            crate::provider_dialects::WireDialect::OpenAiCompatible => {}
        }

        let mut body = json!({
            "model": self.config.model,
            "temperature": request.temperature,
            "messages": [
                {"role": "system", "content": request.system},
                {"role": "user", "content": request.user}
            ]
        });

        if let Some(max_tokens) = request.max_output_tokens {
            // Audit LLM-P3c: a degenerate plan (context remainder clamped to
            // zero, e.g. a pathological segment bigger than the whole window)
            // must never serialize a zero-token request — that is a guaranteed
            // opaque HTTP 400 on most endpoints. Floor the wire value at 1 and
            // surface a plan warning so oversized segments are visible instead
            // of vanishing into a silent 400 chase.
            let limit = max_tokens.max(1);
            if max_tokens == 0
                && !self
                    .collapsed_budget_warning_emitted
                    .swap(true, Ordering::Relaxed)
            {
                warn!(
                    base_url = %self.config.base_url,
                    model = %self.config.model,
                    segment_id = ?request.metadata.segment_id,
                    "plan warning: output budget collapsed to 1 token — segment exceeds its \
                     context window; request sent with max_tokens=1 and will likely truncate"
                );
            }
            body["max_tokens"] = json!(limit);
        }

        match self.config.reasoning_mode {
            bookforge_core::ReasoningMode::Auto => {}
            bookforge_core::ReasoningMode::Off => {
                match reasoning_control_for_config(&self.config) {
                    ReasoningControl::OpenRouter => {
                        body["reasoning"] = json!({"enabled": false});
                    }
                    ReasoningControl::OpenAi => {
                        body["reasoning_effort"] = json!("none");
                    }
                    ReasoningControl::DeepSeek => {
                        body["thinking"] = json!({"type": "disabled"});
                    }
                    ReasoningControl::Unsupported => {
                        if !self.thinking_warning_emitted.swap(true, Ordering::Relaxed) {
                            warn!(
                                base_url = %self.config.base_url,
                                model = %self.config.model,
                                "provider: thinking suppression was requested, but this \
                                 OpenAI-compatible endpoint has no recognized suppression \
                                 parameter; sending no thinking/reasoning field"
                            );
                        }
                    }
                }
            }
            mode @ (bookforge_core::ReasoningMode::On
            | bookforge_core::ReasoningMode::Low
            | bookforge_core::ReasoningMode::Medium
            | bookforge_core::ReasoningMode::High) => {
                match reasoning_control_for_config(&self.config) {
                    ReasoningControl::OpenRouter => {
                        body["reasoning"] = match mode {
                            bookforge_core::ReasoningMode::On => json!({"enabled": true}),
                            bookforge_core::ReasoningMode::Low => json!({"effort": "low"}),
                            bookforge_core::ReasoningMode::Medium => json!({"effort": "medium"}),
                            bookforge_core::ReasoningMode::High => json!({"effort": "high"}),
                            bookforge_core::ReasoningMode::Auto
                            | bookforge_core::ReasoningMode::Off => unreachable!(),
                        };
                    }
                    ReasoningControl::OpenAi => {
                        body["reasoning_effort"] = match mode {
                            bookforge_core::ReasoningMode::On
                            | bookforge_core::ReasoningMode::Medium => json!("medium"),
                            bookforge_core::ReasoningMode::Low => json!("low"),
                            bookforge_core::ReasoningMode::High => json!("high"),
                            bookforge_core::ReasoningMode::Auto
                            | bookforge_core::ReasoningMode::Off => unreachable!(),
                        };
                    }
                    ReasoningControl::DeepSeek => {
                        body["thinking"] = json!({"type": "enabled"});
                    }
                    ReasoningControl::Unsupported => {
                        if !self.thinking_warning_emitted.swap(true, Ordering::Relaxed) {
                            warn!(
                                base_url = %self.config.base_url,
                                model = %self.config.model,
                                reasoning_mode = mode.as_str(),
                                "provider: explicit reasoning was requested, but this \
                                 OpenAI-compatible endpoint has no recognized reasoning \
                                 parameter; sending no thinking/reasoning field"
                            );
                        }
                    }
                }
            }
        }

        let use_response_format = request.response_format == ResponseFormat::Json
            && match self.config.json_mode {
                bookforge_core::JsonMode::PromptOnly => false,
                bookforge_core::JsonMode::ResponseFormat => true,
                bookforge_core::JsonMode::Auto => {
                    self.response_format_supported.load(Ordering::Relaxed)
                }
            };

        if use_response_format {
            body["response_format"] = json!({"type": "json_object"});
        }

        body
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ReasoningControl {
    OpenRouter,
    OpenAi,
    DeepSeek,
    Unsupported,
}

fn reasoning_control_for_config(config: &OpenAiCompatibleConfig) -> ReasoningControl {
    let host = reqwest::Url::parse(&config.base_url)
        .ok()
        .and_then(|url| url.host_str().map(str::to_ascii_lowercase));

    match host.as_deref() {
        Some(host) if host == "openrouter.ai" || host.ends_with(".openrouter.ai") => {
            ReasoningControl::OpenRouter
        }
        Some("api.openai.com") => ReasoningControl::OpenAi,
        Some("api.deepseek.com") => ReasoningControl::DeepSeek,
        _ => match config.api_key_env.as_str() {
            "OPENROUTER_API_KEY" => ReasoningControl::OpenRouter,
            "DEEPSEEK_API_KEY" => ReasoningControl::DeepSeek,
            _ => ReasoningControl::Unsupported,
        },
    }
}

impl LlmProvider for OpenAiCompatibleProvider {
    async fn complete(&self, request: CompletionRequest) -> Result<CompletionResponse> {
        if self.cancel_token.is_cancelled() {
            return Err(LlmError::Provider("interrupted by user".to_string()));
        }
        let mut body = self.request_body(&request);
        let api_key = if let Some(value) = self.bearer_credential.as_ref() {
            Some(value.clone())
        } else {
            match std::env::var(&self.config.api_key_env) {
                Ok(value) => Some(value),
                Err(_) if local_api_key_is_optional(&self.config.api_key_env) => None,
                Err(_) => {
                    return Err(LlmError::Provider(format!(
                        "environment variable '{}' is not set",
                        self.config.api_key_env
                    )));
                }
            }
        };
        let started = Instant::now();
        let endpoint = self
            .dialect
            .endpoint_url(&self.config.base_url, &self.config.model);

        let use_response_format = request.response_format == ResponseFormat::Json
            && match self.config.json_mode {
                bookforge_core::JsonMode::PromptOnly => false,
                bookforge_core::JsonMode::ResponseFormat => true,
                bookforge_core::JsonMode::Auto => {
                    self.response_format_supported.load(Ordering::Relaxed)
                }
            };

        let max_attempts = request
            .metadata
            .provider_max_attempts
            .unwrap_or(self.config.provider_max_attempts)
            .max(1);
        // Latency-aware per-request timeout (see crate::latency): a request's
        // own output budget implies a minimum generation time, so the preset
        // client timeout is extended for it — never shortened. Silently
        // failing a legitimate 6-minute generation is worse than a bounded,
        // explained extension; the extension is derived from the request, not
        // from wall-clock observation.
        let (request_timeout, timeout_extended) = crate::latency::effective_request_timeout(
            Duration::from_secs(self.client_timeout_seconds),
            request.max_output_tokens,
        );
        if timeout_extended && !self.timeout_extension_emitted.swap(true, Ordering::Relaxed) {
            info!(
                model = %self.config.model,
                configured_seconds = self.client_timeout_seconds,
                effective_seconds = request_timeout.as_secs(),
                max_output_tokens = ?request.max_output_tokens,
                "provider: per-request timeout extended beyond the configured timeout to cover \
                 this request's output budget; legitimate long generations are given a bounded \
                 window derived from the request itself instead of being failed at the preset"
            );
        }
        let body_len = serde_json::to_string(&body).map(|s| s.len()).unwrap_or(0);
        let estimated_input_tokens =
            estimate_tokens(&request.system).saturating_add(estimate_tokens(&request.user));
        let wire_provider = request
            .metadata
            .provider
            .clone()
            .unwrap_or_else(|| "openai-compatible".to_string());
        let wire_model = request
            .metadata
            .model
            .clone()
            .unwrap_or_else(|| self.config.model.clone());
        let wire_phase = resolved_attempt_phase(&request.metadata);
        let wire_batch_id = request.metadata.batch_id.clone();
        let wire_segment_ids = resolved_segment_ids(&request.metadata);
        let max_backoff = Duration::from_secs(self.config.max_backoff_seconds);
        let policy = self.config.retry_after_policy;
        let mut last_error = None;
        let mut tried_response_format_fallback = false;
        let mut attempt = 0usize;
        let mut wire_attempt_index = 0usize;
        let mut next_retry_reason: Option<String> = None;
        while attempt < max_attempts {
            if self.cancel_token.is_cancelled() {
                return Err(LlmError::Provider("interrupted by user".to_string()));
            }
            wire_attempt_index += 1;
            let attempt_started = Instant::now();
            let retry_reason_for_start = next_retry_reason.take();
            let guard = WireAttemptGuard::begin(
                &self.attempt_observer,
                WireAttemptStart {
                    provider: wire_provider.clone(),
                    model: wire_model.clone(),
                    phase: wire_phase,
                    batch_id: wire_batch_id.clone(),
                    segment_ids: wire_segment_ids.clone(),
                    attempt_in_call: wire_attempt_index,
                    retry_reason: retry_reason_for_start.clone(),
                    estimated_input_tokens,
                    max_output_tokens: request.max_output_tokens,
                },
            )
            .await?;

            // RequestBuilder::timeout overrides the client default for this
            // request only, and covers the whole cycle including the response
            // body — so slow-trickling bodies are bounded by it too.
            let request_builder = self.dialect.apply_auth(
                self.client
                    .post(&endpoint)
                    .timeout(request_timeout)
                    .json(&body),
                api_key.as_deref(),
            );
            let send_future = request_builder.send();

            let response = match cancelable(&self.cancel_token, send_future).await {
                Ok(Ok(resp)) => resp,
                Ok(Err(error)) => {
                    let kind = if error.is_timeout() {
                        "timeout"
                    } else if error.is_connect() {
                        "connect"
                    } else if error.is_decode() {
                        "decode"
                    } else if error.is_body() {
                        "body"
                    } else {
                        "other"
                    };
                    let outcome = if error.is_connect() {
                        WireAttemptOutcome::Failure
                    } else {
                        WireAttemptOutcome::Unknown
                    };
                    guard.finish(WireAttemptFinish {
                        outcome,
                        http_status: None,
                        finish_reason: None,
                        retry_reason: retry_reason_for_start,
                        latency_ms: attempt_started.elapsed().as_millis() as u64,
                        error_summary: Some(format!("http transport {kind}")),
                        input_tokens: None,
                        input_cached_tokens: None,
                        output_tokens: None,
                    });
                    warn!(
                        "provider: attempt {}/{} [{kind}] body={body_len}bytes: {error}",
                        attempt + 1,
                        max_attempts,
                    );
                    let retryable = is_retryable_http_error(&error);
                    let attempt_limit = attempt_limit_for_http_error(&error, max_attempts);
                    last_error = Some(LlmError::Http(error));
                    if !retryable {
                        return Err(last_error.expect("set above"));
                    }
                    attempt += 1;
                    if attempt >= attempt_limit {
                        return Err(last_error.expect("set above"));
                    }
                    next_retry_reason = Some(format!("transport_{kind}"));
                    apply_retry_delay(
                        &self.cancel_token,
                        policy,
                        attempt - 1,
                        None,
                        max_backoff,
                        last_error.take().expect("set above"),
                    )
                    .await?;
                    continue;
                }
                Err(_) => {
                    guard.finish(WireAttemptFinish {
                        outcome: WireAttemptOutcome::Cancelled,
                        http_status: None,
                        finish_reason: None,
                        retry_reason: retry_reason_for_start
                            .or_else(|| Some("cancelled".to_string())),
                        latency_ms: attempt_started.elapsed().as_millis() as u64,
                        error_summary: Some("cancelled while request in flight".to_string()),
                        input_tokens: None,
                        input_cached_tokens: None,
                        output_tokens: None,
                    });
                    return Err(LlmError::Provider("interrupted by user".to_string()));
                }
            };
            let status = response.status();
            let status_code = status.as_u16();

            if status.is_success() {
                let response_bytes = match cancelable(
                    &self.cancel_token,
                    read_provider_response_body(response),
                )
                .await
                {
                    Ok(Ok(b)) => b,
                    Ok(Err(LlmError::Http(error))) => {
                        guard.finish(WireAttemptFinish {
                            outcome: WireAttemptOutcome::Unknown,
                            http_status: Some(status_code),
                            finish_reason: None,
                            retry_reason: retry_reason_for_start,
                            latency_ms: attempt_started.elapsed().as_millis() as u64,
                            error_summary: Some(format!("http {status_code} body read error")),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                        warn!(
                            "provider: attempt {}/{} body read failed (status={status:#}): {error}",
                            attempt + 1,
                            max_attempts,
                        );
                        let retryable = is_retryable_http_error(&error);
                        let attempt_limit = attempt_limit_for_http_error(&error, max_attempts);
                        last_error = Some(LlmError::Http(error));
                        if !retryable {
                            return Err(last_error.expect("set above"));
                        }
                        attempt += 1;
                        if attempt >= attempt_limit {
                            return Err(last_error.expect("set above"));
                        }
                        next_retry_reason = Some("body_read_error".to_string());
                        apply_retry_delay(
                            &self.cancel_token,
                            policy,
                            attempt - 1,
                            None,
                            max_backoff,
                            last_error.take().expect("set above"),
                        )
                        .await?;
                        continue;
                    }
                    Ok(Err(error)) => {
                        guard.finish(WireAttemptFinish {
                            outcome: WireAttemptOutcome::Failure,
                            http_status: Some(status_code),
                            finish_reason: None,
                            retry_reason: retry_reason_for_start,
                            latency_ms: attempt_started.elapsed().as_millis() as u64,
                            error_summary: Some(format!(
                                "http {status_code} response body rejected"
                            )),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                        return Err(error);
                    }
                    Err(_) => {
                        guard.finish(WireAttemptFinish {
                            outcome: WireAttemptOutcome::Cancelled,
                            http_status: Some(status_code),
                            finish_reason: None,
                            retry_reason: retry_reason_for_start
                                .or_else(|| Some("cancelled".to_string())),
                            latency_ms: attempt_started.elapsed().as_millis() as u64,
                            error_summary: Some(format!(
                                "cancelled while reading http {status_code} body"
                            )),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                        return Err(LlmError::Provider("interrupted by user".to_string()));
                    }
                };
                match serde_json::from_slice::<Value>(&response_bytes) {
                    Ok(raw) => {
                        let attempt_latency_ms = attempt_started.elapsed().as_millis() as u64;
                        let (
                            finish_reason,
                            input_tokens,
                            input_cached_tokens,
                            output_tokens,
                            extracted_content,
                            detected_reasoning,
                        ) = match self.dialect {
                            crate::provider_dialects::WireDialect::OpenAiCompatible => {
                                let finish_reason = raw
                                    .pointer("/choices/0/finish_reason")
                                    .and_then(Value::as_str)
                                    .map(parse_finish_reason)
                                    .unwrap_or(FinishReason::Unknown);
                                let input_tokens =
                                    raw.pointer("/usage/prompt_tokens").and_then(Value::as_u64);
                                let input_cached_tokens = cached_input_tokens(&raw);
                                let output_tokens = billable_output_tokens(&raw);
                                let extracted = raw
                                    .pointer("/choices/0/message/content")
                                    .and_then(Value::as_str)
                                    .map(str::to_string);
                                (
                                    finish_reason,
                                    input_tokens,
                                    input_cached_tokens,
                                    output_tokens,
                                    extracted,
                                    response_has_reasoning(&raw),
                                )
                            }
                            crate::provider_dialects::WireDialect::Anthropic => {
                                let p = crate::provider_dialects::parse_anthropic_response(&raw);
                                (
                                    p.finish_reason,
                                    p.input_tokens,
                                    p.input_cached_tokens,
                                    p.output_tokens,
                                    p.content,
                                    p.has_reasoning,
                                )
                            }
                            crate::provider_dialects::WireDialect::Gemini => {
                                let p = crate::provider_dialects::parse_gemini_response(&raw);
                                (
                                    p.finish_reason,
                                    p.input_tokens,
                                    p.input_cached_tokens,
                                    p.output_tokens,
                                    p.content,
                                    p.has_reasoning,
                                )
                            }
                        };

                        // A reasoning model can spend its entire output budget before emitting
                        // any text. Keep that a length-finished response, with its usage, so
                        // callers treat it as truncation and can raise the budget, instead of
                        // a generic failure that is retried unchanged and never recorded.
                        let content = match extracted_content {
                            Some(content) => content,
                            None if finish_reason == FinishReason::Length => String::new(),
                            None => {
                                guard.finish(WireAttemptFinish {
                                    outcome: WireAttemptOutcome::Failure,
                                    http_status: Some(status_code),
                                    finish_reason: Some(finish_reason),
                                    retry_reason: retry_reason_for_start,
                                    latency_ms: attempt_latency_ms,
                                    error_summary: Some(format!(
                                        "http {status_code} empty_content ({finish_reason:?})"
                                    )),
                                    input_tokens,
                                    input_cached_tokens,
                                    output_tokens,
                                });
                                return Err(match self.dialect {
                                    crate::provider_dialects::WireDialect::OpenAiCompatible => {
                                        LlmError::InvalidResponse(empty_content_diagnosis(
                                            &raw,
                                            finish_reason,
                                        ))
                                    }
                                    other => crate::provider_dialects::dialect_empty_content_error(
                                        other,
                                        finish_reason,
                                    ),
                                });
                            }
                        };

                        guard.finish(WireAttemptFinish {
                            outcome: WireAttemptOutcome::Success,
                            http_status: Some(status_code),
                            finish_reason: Some(finish_reason),
                            retry_reason: retry_reason_for_start,
                            latency_ms: attempt_latency_ms,
                            error_summary: None,
                            input_tokens,
                            input_cached_tokens,
                            output_tokens,
                        });

                        // Detect reasoning models from their first response so subsequent
                        // requests can use a higher max_output_tokens budget.
                        if detected_reasoning {
                            self.reasoning_detected.store(true, Ordering::Relaxed);
                        }

                        return Ok(CompletionResponse {
                            content,
                            input_tokens,
                            input_cached_tokens,
                            output_tokens,
                            finish_reason,
                            provider_latency_ms: started.elapsed().as_millis() as u64,
                            raw,
                        });
                    }
                    Err(error) => {
                        guard.finish(WireAttemptFinish {
                            outcome: WireAttemptOutcome::Failure,
                            http_status: Some(status_code),
                            finish_reason: None,
                            retry_reason: retry_reason_for_start,
                            latency_ms: attempt_started.elapsed().as_millis() as u64,
                            error_summary: Some(format!(
                                "http {status_code} invalid json response"
                            )),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                        let preview = String::from_utf8_lossy(if response_bytes.len() > 500 {
                            &response_bytes[..500]
                        } else {
                            &response_bytes
                        });
                        warn!(
                            "provider: attempt {}/{} json parse failed ({status:#}): {error}\n  body: {preview}",
                            attempt + 1,
                            max_attempts,
                        );
                        attempt += 1;
                        if attempt >= max_attempts {
                            return Err(LlmError::InvalidResponse(format!(
                                "JSON parse failed after {max_attempts} attempts: {error}"
                            )));
                        }
                        next_retry_reason = Some("invalid_json".to_string());
                        apply_retry_delay(
                            &self.cancel_token,
                            policy,
                            attempt - 1,
                            None,
                            max_backoff,
                            LlmError::InvalidResponse(format!("JSON parse failed: {error}")),
                        )
                        .await?;
                        continue;
                    }
                }
            }

            let retry_after = parse_retry_after(response.headers());
            let response_bytes =
                match cancelable(&self.cancel_token, read_provider_response_body(response)).await {
                    Ok(Ok(b)) => b,
                    Ok(Err(LlmError::Http(error))) => {
                        guard.finish(WireAttemptFinish {
                            outcome: if status_code == 504 {
                                WireAttemptOutcome::Unknown
                            } else {
                                WireAttemptOutcome::Failure
                            },
                            http_status: Some(status_code),
                            finish_reason: None,
                            retry_reason: retry_reason_for_start,
                            latency_ms: attempt_started.elapsed().as_millis() as u64,
                            error_summary: Some(format!(
                                "http {status_code} error body read failed"
                            )),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                        last_error = Some(LlmError::Http(error));
                        attempt += 1;
                        if attempt >= max_attempts {
                            return Err(last_error.expect("set above"));
                        }
                        next_retry_reason = Some(format!("http_{status_code}"));
                        apply_retry_delay(
                            &self.cancel_token,
                            policy,
                            attempt - 1,
                            None,
                            max_backoff,
                            last_error.take().expect("set above"),
                        )
                        .await?;
                        continue;
                    }
                    Ok(Err(error)) => {
                        guard.finish(WireAttemptFinish {
                            outcome: WireAttemptOutcome::Failure,
                            http_status: Some(status_code),
                            finish_reason: None,
                            retry_reason: retry_reason_for_start,
                            latency_ms: attempt_started.elapsed().as_millis() as u64,
                            error_summary: Some(format!("http {status_code} error body rejected")),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                        return Err(error);
                    }
                    Err(_) => {
                        guard.finish(WireAttemptFinish {
                            outcome: WireAttemptOutcome::Cancelled,
                            http_status: Some(status_code),
                            finish_reason: None,
                            retry_reason: retry_reason_for_start
                                .or_else(|| Some("cancelled".to_string())),
                            latency_ms: attempt_started.elapsed().as_millis() as u64,
                            error_summary: Some(format!(
                                "cancelled while reading http {status_code} error body"
                            )),
                            input_tokens: None,
                            input_cached_tokens: None,
                            output_tokens: None,
                        });
                        return Err(LlmError::Provider("interrupted by user".to_string()));
                    }
                };
            let response_body = provider_error_body_preview(&response_bytes);

            // Auto-detect unsupported response_format: 400 with response_format
            // enabled in Auto mode -> retry once without it. Do NOT count
            // this as a normal attempt.
            if status_code == 400
                && self.config.json_mode == bookforge_core::JsonMode::Auto
                && use_response_format
                && !tried_response_format_fallback
                && self.dialect.strip_json_mode(&mut body)
            {
                guard.finish(WireAttemptFinish {
                    outcome: WireAttemptOutcome::Failure,
                    http_status: Some(status_code),
                    finish_reason: None,
                    retry_reason: retry_reason_for_start,
                    latency_ms: attempt_started.elapsed().as_millis() as u64,
                    error_summary: Some("http 400 response_format unsupported".to_string()),
                    input_tokens: None,
                    input_cached_tokens: None,
                    output_tokens: None,
                });
                warn!("provider: response_format unsupported (400), retrying without it");
                self.response_format_supported
                    .store(false, Ordering::Relaxed);
                tried_response_format_fallback = true;
                next_retry_reason = Some("response_format_fallback".to_string());
                continue; // Does not increment attempt
            }

            guard.finish(WireAttemptFinish {
                outcome: if status_code == 504 {
                    WireAttemptOutcome::Unknown
                } else {
                    WireAttemptOutcome::Failure
                },
                http_status: Some(status_code),
                finish_reason: None,
                retry_reason: retry_reason_for_start,
                latency_ms: attempt_started.elapsed().as_millis() as u64,
                error_summary: Some(if status_code == 429 {
                    "http 429 rate_limited".to_string()
                } else {
                    format!("http {status_code}")
                }),
                input_tokens: None,
                input_cached_tokens: None,
                output_tokens: None,
            });

            last_error = Some(LlmError::HttpStatus {
                status: status_code,
                body: response_body,
            });

            if !is_retryable_status(status_code) {
                return Err(last_error.expect("set above"));
            }
            attempt += 1;
            if attempt >= max_attempts {
                return Err(last_error.expect("set above"));
            }

            next_retry_reason = Some(if status_code == 429 {
                "rate_limit_429".to_string()
            } else {
                format!("http_{status_code}")
            });
            apply_retry_delay(
                &self.cancel_token,
                policy,
                attempt - 1,
                retry_after,
                max_backoff,
                last_error.take().expect("set above"),
            )
            .await?;
        }
        Err(last_error.unwrap_or_else(|| {
            LlmError::Provider("OpenAI-compatible request did not run".to_string())
        }))
    }

    fn is_reasoning(&self) -> bool {
        self.reasoning_detected.load(Ordering::Relaxed)
    }

    fn capabilities(&self) -> ProviderCapabilities {
        ProviderCapabilities {
            supports_json_response_format: true,
            supports_usage_tokens: true,
        }
    }
}

async fn read_provider_response_body(mut response: reqwest::Response) -> Result<Vec<u8>> {
    if response
        .content_length()
        .is_some_and(|length| length > MAX_PROVIDER_RESPONSE_BODY_BYTES as u64)
    {
        return Err(provider_response_body_too_large());
    }

    let initial_capacity = response
        .content_length()
        .map_or(0, |length| length as usize);
    let mut body = Vec::with_capacity(initial_capacity);
    while let Some(chunk) = response.chunk().await? {
        let Some(new_len) = body.len().checked_add(chunk.len()) else {
            return Err(provider_response_body_too_large());
        };
        if new_len > MAX_PROVIDER_RESPONSE_BODY_BYTES {
            return Err(provider_response_body_too_large());
        }
        body.extend_from_slice(&chunk);
    }
    Ok(body)
}

fn provider_response_body_too_large() -> LlmError {
    LlmError::InvalidResponse(format!(
        "provider response body exceeded the {MAX_PROVIDER_RESPONSE_BODY_BYTES}-byte limit"
    ))
}

fn provider_error_body_preview(body: &[u8]) -> String {
    let preview_len = body.len().min(MAX_PROVIDER_ERROR_BODY_BYTES);
    let mut preview = String::from_utf8_lossy(&body[..preview_len]).into_owned();
    if body.len() > preview_len {
        preview.push_str("\u{2026} [truncated]");
    }
    preview
}

async fn cancelable<T>(
    token: &CancellationToken,
    fut: impl std::future::Future<Output = T>,
) -> Result<T> {
    tokio::select! {
        value = fut => Ok(value),
        _ = token.cancelled() => Err(LlmError::Provider(
            "interrupted by user".to_string()
        )),
    }
}

async fn cancelable_sleep(token: &CancellationToken, duration: Duration) -> Result<()> {
    tokio::select! {
        _ = sleep(duration) => Ok(()),
        _ = token.cancelled() => Err(LlmError::Provider(
            "interrupted by user".to_string()
        )),
    }
}

async fn apply_retry_delay(
    token: &CancellationToken,
    policy: RetryAfterPolicy,
    attempt: usize,
    retry_after: Option<Duration>,
    max_backoff: Duration,
    error: LlmError,
) -> Result<()> {
    match retry_delay(policy, attempt, retry_after, max_backoff) {
        Some(delay) => cancelable_sleep(token, delay).await,
        None => Err(error),
    }
}

fn is_retryable_status(status: u16) -> bool {
    // 408 (Request Timeout) and 425 (Too Early) are transient by
    // specification: both describe timing conditions that a later retry can
    // resolve, unlike the permanent 4xx family around them.
    status == 429 || status == 408 || status == 425 || (500..=599).contains(&status)
}

/// Parse a `Retry-After` header value, honoring both defined forms.
///
/// RFC 7231 allows either `delay-seconds` or an HTTP-date. The seconds form
/// was already handled; the date form was silently dropped before, which made
/// polite servers look like they had sent nothing. A date in the past means
/// "retry now" and yields a zero delay. Both forms are clamped to
/// [`MAX_HONORED_RETRY_AFTER_SECS`]; the clamp is a durability guard against
/// hostile values, not a policy judgment about small hints.
fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<Duration> {
    let raw = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let raw = raw.trim();
    if let Ok(secs) = raw.parse::<u64>() {
        return Some(Duration::from_secs(secs.min(MAX_HONORED_RETRY_AFTER_SECS)));
    }
    let target_unix = parse_http_date_unix(raw)?;
    let now_unix = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_secs();
    Some(Duration::from_secs(
        target_unix
            .saturating_sub(now_unix)
            .min(MAX_HONORED_RETRY_AFTER_SECS),
    ))
}

/// Parse an HTTP-date into Unix seconds. Supports IMF-fixdate
/// (`Sun, 06 Nov 1994 08:49:37 GMT`) and the obsolete RFC 850 form
/// (`Sunday, 06-Nov-94 08:49:37 GMT`); asctime is rare enough on the wire
/// that falling back to the exponential backoff for it is acceptable.
fn parse_http_date_unix(input: &str) -> Option<u64> {
    const MONTHS: [&str; 12] = [
        "jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec",
    ];

    let body = input.split(',').nth(1)?.trim_start();
    let tokens: Vec<&str> = body.split_whitespace().collect();

    // IMF-fixdate carries five tokens ("06 Nov 1994 08:49:37 GMT"); RFC 850
    // folds the date into one hyphenated token ("06-Nov-94 08:49:37 GMT").
    let (day_token, month_token, year_token, time_token) = match tokens.as_slice() {
        [date_token, time_token, zone] if zone.eq_ignore_ascii_case("GMT") => {
            let (day, rest) = date_token.split_once('-')?;
            let (month, year) = rest.split_once('-')?;
            (day, month, year.to_string(), *time_token)
        }
        [day_token, month_token, year_token, time_token, zone]
            if zone.eq_ignore_ascii_case("GMT") =>
        {
            (
                *day_token,
                *month_token,
                (*year_token).to_string(),
                *time_token,
            )
        }
        _ => return None,
    };

    let day: u32 = day_token.parse().ok()?;
    let month_index = MONTHS
        .iter()
        .position(|name| month_token.eq_ignore_ascii_case(name))? as u32
        + 1;
    let year: i64 = match year_token.parse::<i64>() {
        // Two-digit years only appear in the RFC 850 form; the pivot follows
        // the common two-digit-year convention (00–68 => 20xx).
        Ok(short @ 0..=99) if year_token.len() == 2 => {
            if short < 70 {
                2000 + short
            } else {
                1900 + short
            }
        }
        Ok(full) => full,
        Err(_) => return None,
    };
    let mut clock = time_token.split(':');
    let hour: u32 = clock.next()?.parse().ok()?;
    let minute: u32 = clock.next()?.parse().ok()?;
    let second: u32 = clock.next()?.parse().ok()?;
    // Audit LLM-P3d: bound the year like every other field above. Years
    // below 1600 predate any sane HTTP semantics and can wrap the unsigned
    // Unix result negative-side (days-from-civil goes negative); years
    // beyond 9999 are nonsense on the wire and could overflow the day math.
    // Both collapse to `None` — the same rejection style as the other
    // bounds — so a hostile header falls back to exponential backoff.
    if clock.next().is_some()
        || !(1..=31).contains(&day)
        || hour > 23
        || minute > 59
        || second > 60
        || !(1600..=9999).contains(&year)
    {
        return None;
    }

    // Days-from-civil (Howard Hinnant's algorithm); Gregorian, leap-safe.
    let shifted_year = year - i64::from(month_index <= 2);
    let era = shifted_year.div_euclid(400);
    let year_of_era = shifted_year - era * 400;
    let month_of_season = if month_index > 2 {
        month_index - 3
    } else {
        month_index + 9
    };
    let day_of_season = (153 * month_of_season + 2) / 5 + day - 1;
    let day_of_era =
        year_of_era * 365 + year_of_era / 4 - year_of_era / 100 + i64::from(day_of_season);
    let days = era * 146_097 + day_of_era - 719_468;

    Some((days * 86_400 + hour as i64 * 3_600 + minute as i64 * 60 + second as i64) as u64)
}

fn is_retryable_http_error(error: &reqwest::Error) -> bool {
    error.is_timeout()
        || error.is_connect()
        || error.is_request()
        || error.is_body()
        || error.is_decode()
}

fn attempt_limit_for_http_error(error: &reqwest::Error, max_attempts: usize) -> usize {
    if error.is_timeout() {
        max_attempts.min(2)
    } else {
        max_attempts
    }
}

pub(crate) fn exponential_delay(attempt: usize) -> Duration {
    let millis: u64 = 500u64.saturating_mul(2u64.saturating_pow(attempt as u32));
    Duration::from_millis(millis.min(60_000))
}

/// Widen `base` into a ±20% window around it and pick a point inside.
///
/// The offset is mixed from wall-clock nanoseconds and the process id on
/// every call instead of derived only from the attempt index. A purely
/// attempt-derived sequence made every concurrent worker compute the *same*
/// delay for the same retry round — a thundering herd re-synchronized onto
/// the exact moment the rate limiter was least able to absorb them
/// (audit LLM-10).
pub(crate) fn apply_jitter(base: Duration, attempt: usize) -> Duration {
    let millis = base.as_millis() as u64;
    if millis < 2 {
        return base;
    }
    let spread = millis / 5;
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|now| now.subsec_nanos() as u64)
        .unwrap_or(0);
    let seed = nanos
        ^ (std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15)
        ^ (attempt as u64).wrapping_mul(1103515245);
    let offset = seed
        .wrapping_mul(6364136223846793005)
        .wrapping_add(1442695040888963407);
    let offset = (offset >> 33) % spread.max(1);
    Duration::from_millis(millis.saturating_sub(spread / 2).saturating_add(offset))
}

fn retry_delay(
    policy: RetryAfterPolicy,
    attempt: usize,
    retry_after: Option<Duration>,
    max_backoff: Duration,
) -> Option<Duration> {
    match policy {
        RetryAfterPolicy::None => None,

        RetryAfterPolicy::RespectHeader => {
            retry_after.or_else(|| Some(exponential_delay(attempt).min(max_backoff)))
        }

        RetryAfterPolicy::Fixed => Some(Duration::from_millis(750).min(max_backoff)),

        // A server-provided hint outranks our own curve even under the
        // jittered policy; when absent the exponential estimate applies.
        // The hint is still honored through its clamp in `parse_retry_after`.
        RetryAfterPolicy::JitteredExponential => {
            let base = retry_after.unwrap_or_else(|| exponential_delay(attempt).min(max_backoff));
            // Re-clamp after jittering so the ±20% window can never push a
            // delay past the operator's ceiling.
            Some(apply_jitter(base, attempt).min(max_backoff))
        }
    }
}

/// Explain a 200 response that carried no message content.
///
/// Almost always this is a reasoning model that spent its entire output budget
/// thinking and had nothing left to answer with — seen three separate times on
/// Kimi K3, in the QA pass, the flag judge, and glossary proposal, each time
/// costing a paid request and surfacing only as a bare parse error. When the
/// evidence points that way, say so and name the remedy; otherwise stay
/// generic rather than mislabelling a genuinely different failure.
fn empty_content_diagnosis(raw: &Value, finish_reason: FinishReason) -> String {
    let reasoning_only = [
        "/choices/0/message/reasoning_content",
        "/choices/0/message/reasoning",
    ]
    .iter()
    .any(|pointer| {
        raw.pointer(pointer)
            .and_then(Value::as_str)
            .is_some_and(|text| !text.is_empty())
    });

    if finish_reason == FinishReason::Length || reasoning_only {
        let used = raw
            .pointer("/usage/completion_tokens")
            .and_then(Value::as_u64)
            .map(|tokens| format!(" after {tokens} output tokens"))
            .unwrap_or_default();
        return format!(
            "the model produced no content{used}: it exhausted its output budget \
             before answering. Raise the output-token limit for this request \
             (--qa-max-output-tokens on `translate` and `glossary propose`, \
             --max-output-tokens on the `judge_flags` example)."
        );
    }

    "OpenAI-compatible response missing choices[0].message.content".to_string()
}

fn parse_finish_reason(value: &str) -> FinishReason {
    match value {
        "stop" => FinishReason::Stop,
        "length" => FinishReason::Length,
        "content_filter" => FinishReason::ContentFilter,
        "tool_calls" => FinishReason::ToolCalls,
        _ => FinishReason::Unknown,
    }
}

/// Heuristic: which model names imply chain-of-thought output budget?
///
/// Two distinct families live here deliberately:
///
/// * Dedicated reasoners (`deepseek-reasoner`-style IDs, the OpenAI
///   o-series) always consume output tokens for hidden reasoning, toggle or
///   no toggle, and keep their unconditional treatment.
/// * DeepSeek V4 chat tiers (`v4-flash`, `v4.1-flash`, `v4-pro`, `v4.1-pro`)
///   merely **default** to thinking per DeepSeek's published docs
///   (api-docs.deepseek.com, "Models & Pricing" / "Thinking Mode", checked
///   2026-08-26), toggled via `{"thinking": {"type": ...}}`. For those the
///   caller must confirm thinking wasn't disabled before treating the model as
///   reasoning — see `new_with_cancel` and the BookForge presets that ship
///   `reasoning_mode: ReasoningMode::Off`.
///
/// Gateway IDs (`deepseek/deepseek-v4-pro`, `deepseek/deepseek-v4.1-flash`,
/// `openai/o3-mini`) are classified by their final path component. The
/// `deepseek-flash` / `deepseek-pro` aliases and the GPT-5/GPT-6 families also
/// default to reasoning and honor the disable toggle.
pub fn model_ships_with_thinking(model: &str) -> bool {
    let lower = model.to_lowercase();
    let name = model_base_name(&lower);
    model_is_dedicated_reasoner(name)
        || lower.contains("v4-flash")
        || lower.contains("v4-pro")
        || lower.contains("v4.1-flash")
        || lower.contains("v4.1-pro")
        || name
            .strip_prefix("deepseek-v4")
            .is_some_and(|rest| rest.is_empty() || rest.starts_with('-') || rest.starts_with('.'))
        || matches!(name, "deepseek-flash" | "deepseek-pro")
        || name.starts_with("gpt-5")
        || name.starts_with("gpt-6")
        || name.starts_with("gemini-2.5-pro")
        || name.starts_with("gemini-3.1-pro")
        || name.starts_with("gemini-4-")
}

/// Whether a full (possibly gateway-prefixed) model ID names a dedicated
/// reasoner whose output budget always includes reasoning regardless of a
/// disable toggle.
pub fn model_is_dedicated_reasoner_id(model: &str) -> bool {
    let lower = model.to_lowercase();
    model_is_dedicated_reasoner(model_base_name(&lower))
}

/// Final path component of a (lowercased) model ID.
fn model_base_name(lower: &str) -> &str {
    lower.rsplit('/').next().unwrap_or(lower)
}

/// Reasoner-named IDs and the OpenAI o-series (`o3`, `o4-mini`, but not an
/// unrelated `o123-other`) reason regardless of any disable toggle.
fn model_is_dedicated_reasoner(name: &str) -> bool {
    name.contains("reasoner")
        || ["o1", "o3", "o4"].iter().any(|prefix| {
            name == *prefix
                || name
                    .strip_prefix(prefix)
                    .is_some_and(|rest| rest.starts_with('-'))
        })
}

/// Whether the initial classification treats this config as a reasoning
/// deployment. Dedicated reasoners ignore the disable toggle (their budget
/// is spent regardless of whether the suppression parameter lands);
/// default-thinking chat tiers honor `Off`, and explicit opt-in modes (`On`,
/// `Low`, `Medium`, `High`) pre-classify as reasoning on supported endpoints
/// so the first request gets the reasoning timeout floor and output budget.
fn bootstrapped_reasoning(config: &OpenAiCompatibleConfig) -> bool {
    let lower = config.model.to_lowercase();
    let dedicated = model_is_dedicated_reasoner(model_base_name(&lower));
    dedicated
        || match config.reasoning_mode {
            bookforge_core::ReasoningMode::Off => false,
            bookforge_core::ReasoningMode::Auto => model_ships_with_thinking(&config.model),
            bookforge_core::ReasoningMode::On
            | bookforge_core::ReasoningMode::Low
            | bookforge_core::ReasoningMode::Medium
            | bookforge_core::ReasoningMode::High => {
                reasoning_control_for_config(config) != ReasoningControl::Unsupported
                    || crate::provider_dialects::WireDialect::infer(
                        &config.base_url,
                        &config.api_key_env,
                    ) != crate::provider_dialects::WireDialect::OpenAiCompatible
                    || model_ships_with_thinking(&config.model)
            }
        }
}

fn local_api_key_is_optional(name: &str) -> bool {
    matches!(name, "OLLAMA_API_KEY" | "LLAMACPP_API_KEY")
}

#[cfg(test)]
mod tests {
    use super::*;
    use bookforge_core::RetryAfterPolicy;
    use tokio::time::Duration;

    /// Read one HTTP request off a mock connection: headers plus the declared
    /// body. A single read is not enough under load: requests arrive split
    /// across segments, and closing with unread inbound data makes Windows
    /// answer with RST instead of FIN, which surfaces to clients as decode
    /// errors.
    async fn read_mock_request<S>(stream: &mut S) -> Vec<u8>
    where
        S: tokio::io::AsyncRead + Unpin,
    {
        use tokio::io::AsyncReadExt;
        let mut request = Vec::new();
        let mut scratch = [0u8; 8192];
        loop {
            match stream.read(&mut scratch).await {
                Ok(0) | Err(_) => break,
                Ok(read) => request.extend_from_slice(&scratch[..read]),
            }
            let Some(header_end) = request.windows(4).position(|part| part == b"\r\n\r\n") else {
                continue;
            };
            let headers = String::from_utf8_lossy(&request[..header_end]).to_ascii_lowercase();
            let declared = headers
                .lines()
                .find_map(|line| line.strip_prefix("content-length:"))
                .and_then(|value| value.trim().parse::<usize>().ok())
                .unwrap_or(0);
            if request.len() >= header_end + 4 + declared {
                break;
            }
        }
        request
    }

    #[test]
    fn offline_usage_estimate_is_script_aware() {
        assert_eq!(estimate_tokens("矛盾是普遍存在的"), 8);
        assert_eq!(estimate_tokens("The quick brown fox."), 5);
        assert_eq!(estimate_tokens(""), 1);
    }

    fn offline_provider(base_url: &str, model: &str) -> OpenAiCompatibleProvider {
        offline_provider_with_reasoning(
            base_url,
            "BOOKFORGE_OFFLINE_TEST_API_KEY",
            model,
            bookforge_core::ReasoningMode::Off,
        )
    }

    fn offline_provider_with_key(
        base_url: &str,
        api_key_env: &str,
        model: &str,
    ) -> OpenAiCompatibleProvider {
        offline_provider_with_reasoning(
            base_url,
            api_key_env,
            model,
            bookforge_core::ReasoningMode::Off,
        )
    }

    fn offline_provider_with_reasoning(
        base_url: &str,
        api_key_env: &str,
        model: &str,
        reasoning_mode: bookforge_core::ReasoningMode,
    ) -> OpenAiCompatibleProvider {
        OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: base_url.to_string(),
            api_key_env: api_key_env.to_string(),
            model: model.to_string(),
            timeout_seconds: 10,
            provider_max_attempts: 1,
            reasoning_mode,
            retry_after_policy: RetryAfterPolicy::None,
            max_backoff_seconds: 1,
            max_idle_per_host: 1,
            json_mode: bookforge_core::JsonMode::PromptOnly,
        })
        .expect("offline provider config should be valid")
    }

    fn offline_request() -> CompletionRequest {
        CompletionRequest {
            system: "translate".to_string(),
            user: "hello".to_string(),
            response_format: ResponseFormat::Json,
            temperature: 0.2,
            max_output_tokens: Some(256),
            metadata: RequestMetadata::default(),
        }
    }

    #[test]
    fn openrouter_request_uses_unified_reasoning_suppression() {
        let provider = offline_provider("https://openrouter.ai/api/v1", "anthropic/claude-opus-5");

        let body = provider.request_body(&offline_request());

        assert_eq!(body["reasoning"], json!({"enabled": false}));
        assert!(body.get("reasoning_effort").is_none());
        assert!(body.get("thinking").is_none());
    }

    #[test]
    fn openai_request_uses_chat_completions_reasoning_effort() {
        let provider = offline_provider("https://api.openai.com/v1", "gpt-5.6-terra");

        let body = provider.request_body(&offline_request());

        assert_eq!(body["reasoning_effort"], json!("none"));
        assert!(body.get("reasoning").is_none());
        assert!(body.get("thinking").is_none());
    }

    #[test]
    fn deepseek_request_uses_documented_thinking_toggle() {
        let provider = offline_provider("https://api.deepseek.com/v1", "deepseek-v4-flash");

        let body = provider.request_body(&offline_request());

        assert_eq!(body["thinking"], json!({"type": "disabled"}));
        assert!(body.get("reasoning").is_none());
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn deepseek_preset_identity_survives_a_base_url_proxy() {
        let provider = offline_provider_with_key(
            "https://gateway.example.test/deepseek/v1",
            "DEEPSEEK_API_KEY",
            "deepseek-v4-flash",
        );

        let body = provider.request_body(&offline_request());

        assert_eq!(body["thinking"], json!({"type": "disabled"}));
        assert!(body.get("reasoning").is_none());
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn recognized_base_url_wins_over_credential_identity() {
        let provider = offline_provider_with_key(
            "https://api.deepseek.com/v1",
            "OPENROUTER_API_KEY",
            "deepseek-v4-flash",
        );

        let body = provider.request_body(&offline_request());

        assert_eq!(body["thinking"], json!({"type": "disabled"}));
        assert!(body.get("reasoning").is_none());
        assert!(body.get("reasoning_effort").is_none());
    }

    #[test]
    fn unknown_compatible_endpoint_omits_suppression_and_marks_warning_emitted() {
        let provider = offline_provider("https://llm.example.test/v1", "custom-model");

        let body = provider.request_body(&offline_request());

        assert!(body.get("reasoning").is_none());
        assert!(body.get("reasoning_effort").is_none());
        assert!(body.get("thinking").is_none());
        assert!(
            provider.thinking_warning_emitted.load(Ordering::Relaxed),
            "the unsupported suppression path must emit its warning"
        );
    }

    #[test]
    fn explicit_reasoning_modes_emit_provider_specific_payloads() {
        use bookforge_core::ReasoningMode;

        // Auto omits reasoning parameters on every provider.
        for (url, model) in [
            (
                "https://openrouter.ai/api/v1",
                "deepseek/deepseek-v4.1-flash",
            ),
            ("https://api.deepseek.com/v1", "deepseek-v4.1-flash"),
            ("https://api.openai.com/v1", "gpt-5.6-terra"),
        ] {
            let provider = offline_provider_with_reasoning(
                url,
                "BOOKFORGE_OFFLINE_TEST_API_KEY",
                model,
                ReasoningMode::Auto,
            );
            let body = provider.request_body(&offline_request());
            assert!(body.get("reasoning").is_none(), "{url}");
            assert!(body.get("reasoning_effort").is_none(), "{url}");
            assert!(body.get("thinking").is_none(), "{url}");
        }

        // OpenRouter supports boolean on/off and explicit effort tiers.
        for (mode, expected) in [
            (ReasoningMode::On, json!({"enabled": true})),
            (ReasoningMode::Low, json!({"effort": "low"})),
            (ReasoningMode::Medium, json!({"effort": "medium"})),
            (ReasoningMode::High, json!({"effort": "high"})),
        ] {
            let provider = offline_provider_with_reasoning(
                "https://openrouter.ai/api/v1",
                "OPENROUTER_API_KEY",
                "deepseek/deepseek-v4.1-flash",
                mode,
            );
            assert!(
                provider.is_reasoning(),
                "explicit {mode:?} should bootstrap reasoning"
            );
            let body = provider.request_body(&offline_request());
            assert_eq!(body["reasoning"], expected, "{mode:?}");
            assert!(body.get("reasoning_effort").is_none());
            assert!(body.get("thinking").is_none());
        }

        // DeepSeek maps all explicit-on modes to `thinking.type = "enabled"`.
        for mode in [
            ReasoningMode::On,
            ReasoningMode::Low,
            ReasoningMode::Medium,
            ReasoningMode::High,
        ] {
            let provider = offline_provider_with_reasoning(
                "https://api.deepseek.com/v1",
                "DEEPSEEK_API_KEY",
                "deepseek-v4.1-flash",
                mode,
            );
            assert!(
                provider.is_reasoning(),
                "explicit {mode:?} should bootstrap reasoning"
            );
            let body = provider.request_body(&offline_request());
            assert_eq!(body["thinking"], json!({"type": "enabled"}), "{mode:?}");
            assert!(body.get("reasoning").is_none());
            assert!(body.get("reasoning_effort").is_none());
        }

        // OpenAI maps On -> medium and preserves Low/Medium/High.
        for (mode, expected) in [
            (ReasoningMode::On, json!("medium")),
            (ReasoningMode::Low, json!("low")),
            (ReasoningMode::Medium, json!("medium")),
            (ReasoningMode::High, json!("high")),
        ] {
            let provider = offline_provider_with_reasoning(
                "https://api.openai.com/v1",
                "OPENAI_API_KEY",
                "gpt-5.6-terra",
                mode,
            );
            assert!(
                provider.is_reasoning(),
                "explicit {mode:?} should bootstrap reasoning"
            );
            let body = provider.request_body(&offline_request());
            assert_eq!(body["reasoning_effort"], expected, "{mode:?}");
            assert!(body.get("reasoning").is_none());
            assert!(body.get("thinking").is_none());
        }

        // Explicit reasoning on a non-heuristic model still bootstraps reasoning on OpenRouter.
        let custom_or = offline_provider_with_reasoning(
            "https://openrouter.ai/api/v1",
            "OPENROUTER_API_KEY",
            "custom/plain-chat",
            ReasoningMode::On,
        );
        assert!(custom_or.is_reasoning());

        // Unsupported endpoints omit guessed parameters and emit the one-time warning.
        let unsupported = offline_provider_with_reasoning(
            "https://llm.example.test/v1",
            "BOOKFORGE_OFFLINE_TEST_API_KEY",
            "custom-model",
            ReasoningMode::On,
        );
        assert!(!unsupported.is_reasoning());
        let body = unsupported.request_body(&offline_request());
        assert!(body.get("reasoning").is_none());
        assert!(body.get("reasoning_effort").is_none());
        assert!(body.get("thinking").is_none());
        assert!(unsupported.thinking_warning_emitted.load(Ordering::Relaxed));
    }

    // ---- Audit LLM-P3c: zero-token budgets never reach the wire ------------

    #[test]
    fn degenerate_zero_token_budget_is_floored_and_flagged() {
        let provider = offline_provider("https://llm.example.test/v1", "custom-model");
        assert!(
            !provider
                .collapsed_budget_warning_emitted
                .load(Ordering::Relaxed)
        );

        let mut request = offline_request();
        request.max_output_tokens = Some(0);
        let body = provider.request_body(&request);

        assert_eq!(body["max_tokens"], json!(1), "the wire value must be 1");
        assert!(
            provider
                .collapsed_budget_warning_emitted
                .load(Ordering::Relaxed),
            "a collapsed budget must surface its plan warning"
        );

        // A healthy budget passes through untouched and emits no warning.
        let healthy_provider = offline_provider("https://llm.example.test/v1", "custom-model");
        let body = healthy_provider.request_body(&offline_request());
        assert_eq!(body["max_tokens"], json!(256));
        assert!(
            !healthy_provider
                .collapsed_budget_warning_emitted
                .load(Ordering::Relaxed)
        );
    }

    /// Pathological case end-to-end: a segment whose plan collapsed to a
    /// one-token budget still completes against the endpoint — floored at
    /// max_tokens=1, warning flagged, and no error/400-chase behavior.
    #[tokio::test]
    async fn collapsed_budget_request_still_proceeds_with_floored_limit() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test listener should bind");
        let addr = listener.local_addr().unwrap();
        let (inbound_tx, inbound_rx) = tokio::sync::oneshot::channel();
        let server_handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("test connection");
            let inbound = read_mock_request(&mut stream).await;
            let _ = inbound_tx.send(inbound);
            let payload = json!({
                "choices": [
                    {"message": {"content": "ok"}, "finish_reason": "stop"}
                ],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            })
            .to_string();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(payload.as_bytes()).await;
            // Keep the socket until the client is done: an immediate close
            // can reset a Windows loopback connection before it reads.
            stream
        });

        let provider = OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: format!("http://{addr}"),
            // Local providers intentionally permit an absent API key.
            api_key_env: "OLLAMA_API_KEY".to_string(),
            model: "test-model".to_string(),
            timeout_seconds: 10,
            provider_max_attempts: 1,
            reasoning_mode: bookforge_core::ReasoningMode::Off,
            retry_after_policy: RetryAfterPolicy::None,
            max_backoff_seconds: 1,
            max_idle_per_host: 1,
            json_mode: bookforge_core::JsonMode::PromptOnly,
        })
        .expect("offline provider config should be valid");
        let mut request = offline_request();
        request.max_output_tokens = Some(0);
        // A floored budget completes normally instead of erroring.
        let response = provider.complete(request).await;
        server_handle.abort();
        let _ = server_handle.await;
        let response = response.expect("floored budget request should complete");
        let wire_body = inbound_rx.await.expect("mock server captures the request");
        let budget_flagged = provider
            .collapsed_budget_warning_emitted
            .load(Ordering::Relaxed);

        // The run proceeded: the endpoint answered, nothing chased a 400.
        assert_eq!(response.content, "ok");
        assert_eq!(response.finish_reason, FinishReason::Stop);
        assert!(
            budget_flagged,
            "the collapsed budget must be surfaced as a plan warning"
        );

        // And the wire actually carried the floored limit, not zero.
        let raw = String::from_utf8_lossy(&wire_body);
        let body_start = raw.find("\r\n\r\n").expect("headers/body split") + 4;
        let parsed: Value =
            serde_json::from_str(raw[body_start..].trim()).expect("JSON request body");
        assert_eq!(parsed["max_tokens"], json!(1));
    }

    #[test]
    fn billable_output_does_not_double_count_reasoning_breakdown() {
        let raw = json!({
            "usage": {
                "prompt_tokens": 50,
                "completion_tokens": 100,
                "completion_tokens_details": {"reasoning_tokens": 70},
                "total_tokens": 150
            }
        });

        assert_eq!(billable_output_tokens(&raw), Some(100));
    }

    #[test]
    fn billable_output_uses_total_when_gateway_reports_visible_completion_only() {
        let raw = json!({
            "usage": {
                "prompt_tokens": 50,
                "completion_tokens": 30,
                "completion_tokens_details": {"reasoning_tokens": 70},
                "total_tokens": 150
            }
        });

        assert_eq!(billable_output_tokens(&raw), Some(100));
    }

    #[test]
    fn billable_output_falls_back_to_reasoning_for_partial_usage() {
        let raw = json!({
            "usage": {
                "completion_tokens_details": {"reasoning_tokens": 70}
            }
        });

        assert_eq!(billable_output_tokens(&raw), Some(70));
    }

    #[test]
    fn empty_content_from_a_truncated_response_names_the_output_cap() {
        let raw = serde_json::json!({
            "choices": [{ "message": {}, "finish_reason": "length" }],
            "usage": { "completion_tokens": 4096 }
        });

        let message = empty_content_diagnosis(&raw, FinishReason::Length);

        assert!(message.contains("exhausted its output budget"), "{message}");
        assert!(message.contains("--qa-max-output-tokens"), "{message}");
        assert!(message.contains("4096"), "{message}");
    }

    #[test]
    fn empty_content_after_reasoning_only_names_the_output_cap() {
        // Kimi K3 returns `stop` while emitting reasoning and no answer.
        let raw = serde_json::json!({
            "choices": [{
                "message": { "reasoning": "thinking at length" },
                "finish_reason": "stop"
            }]
        });

        let message = empty_content_diagnosis(&raw, FinishReason::Stop);

        assert!(message.contains("--qa-max-output-tokens"), "{message}");
    }

    #[test]
    fn empty_content_without_truncation_evidence_stays_generic() {
        let raw = serde_json::json!({
            "choices": [{ "message": {}, "finish_reason": "content_filter" }]
        });

        let message = empty_content_diagnosis(&raw, FinishReason::ContentFilter);

        assert_eq!(
            message,
            "OpenAI-compatible response missing choices[0].message.content"
        );
    }

    #[test]
    fn retry_policy_none_returns_none_delay() {
        let delay = retry_delay(RetryAfterPolicy::None, 0, None, Duration::from_secs(30));
        assert!(
            delay.is_none(),
            "RetryAfterPolicy::None must return None delay"
        );
    }

    #[test]
    fn retry_after_delay_seconds_is_honored_and_capped() {
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("45"),
        );
        assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(45)));

        let mut hostile = reqwest::header::HeaderMap::new();
        hostile.insert(
            reqwest::header::RETRY_AFTER,
            // 100 hours.
            reqwest::header::HeaderValue::from_static("360000"),
        );
        assert_eq!(
            parse_retry_after(&hostile),
            Some(Duration::from_secs(MAX_HONORED_RETRY_AFTER_SECS)),
            "the clamp must bound hostile hints"
        );
    }

    #[test]
    fn retry_after_http_date_is_parsed_not_dropped() {
        // The canonical RFC 7231 example (RFC 2616 §3.3.1 test vector).
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            reqwest::header::HeaderValue::from_static("Sun, 06 Nov 1994 08:49:37 GMT"),
        );
        let parsed = parse_retry_after(&headers).expect("HTTP-date must yield a delay");
        assert!(
            parsed <= Duration::from_secs(MAX_HONORED_RETRY_AFTER_SECS),
            "a past date must degrade to an immediate retry, got {parsed:?}"
        );

        let unix =
            parse_http_date_unix("Sun, 06 Nov 1994 08:49:37 GMT").expect("IMF-fixdate must parse");
        assert_eq!(unix, 784_111_777);

        let rfc850 =
            parse_http_date_unix("Sunday, 06-Nov-94 08:49:37 GMT").expect("RFC 850 must parse");
        assert_eq!(rfc850, 784_111_777);

        assert_eq!(
            parse_http_date_unix("Sat, 01 Jan 2000 00:00:00 GMT"),
            Some(946_684_800)
        );
        assert_eq!(parse_http_date_unix("not a date"), None);
    }

    // Audit LLM-P3d: absurd years must be rejected, not run through the
    // civil-calendar math where they underflow the unsigned Unix result
    // (or overflow it). The bounds keep hostile Retry-After headers on the
    // same graceful None path as any other malformed date.
    #[test]
    fn http_dates_outside_the_plausible_year_window_are_rejected() {
        assert_eq!(
            parse_http_date_unix("Wed, 01 Jan 1599 00:00:00 GMT"),
            None,
            "pre-1600 years must be rejected"
        );
        assert_eq!(
            parse_http_date_unix("Wed, 01 Jan 10000 00:00:00 GMT"),
            None,
            "five-digit years must be rejected"
        );
        assert_eq!(
            parse_http_date_unix("Wed, 01 Jan -0500 00:00:00 GMT"),
            None,
            "negative years must be rejected before the unsigned cast"
        );
        // Boundary values inside the window still parse.
        assert!(
            parse_http_date_unix("Wed, 01 Jan 1600 00:00:00 GMT").is_some(),
            "the lower bound itself is accepted"
        );
        assert!(
            parse_http_date_unix("Sun, 01 Jan 9999 12:00:00 GMT").is_some(),
            "the upper bound itself is accepted"
        );
    }

    #[test]
    fn jittered_exponential_prefers_a_server_hint() {
        let hint = Some(Duration::from_secs(3));
        for attempt in 0..5 {
            let delay = retry_delay(
                RetryAfterPolicy::JitteredExponential,
                attempt,
                hint,
                Duration::from_secs(30),
            )
            .expect("policy yields a delay");
            // Jitter widens to ±20%, so a honored 3s hint stays near it
            // rather than collapsing onto our own curve.
            assert!(
                delay >= Duration::from_millis(2_000) && delay <= Duration::from_millis(4_000),
                "hint should dominate the schedule, got {delay:?}"
            );
        }
    }

    #[test]
    fn local_provider_keys_are_optional_only_for_known_presets() {
        assert!(local_api_key_is_optional("OLLAMA_API_KEY"));
        assert!(local_api_key_is_optional("LLAMACPP_API_KEY"));
        assert!(!local_api_key_is_optional("OPENAI_API_KEY"));
    }

    #[test]
    fn retry_policy_fixed_returns_750ms() {
        let delay = retry_delay(RetryAfterPolicy::Fixed, 0, None, Duration::from_secs(30));
        assert_eq!(delay, Some(Duration::from_millis(750)));
    }

    #[test]
    fn retry_policy_caps_to_max_backoff() {
        let delay = retry_delay(
            RetryAfterPolicy::JitteredExponential,
            20, // large attempt index yields huge exponential delay
            None,
            Duration::from_secs(2),
        );
        if let Some(d) = delay {
            assert!(
                d <= Duration::from_secs(2),
                "delay {d:?} must be capped at 2s"
            );
        }
    }

    #[tokio::test]
    async fn retry_policy_none_apply_retry_delay_returns_error() {
        let token = CancellationToken::new();
        let result = apply_retry_delay(
            &token,
            RetryAfterPolicy::None,
            0,
            None,
            Duration::from_secs(30),
            LlmError::Provider("test error".to_string()),
        )
        .await;
        assert!(result.is_err(), "None policy must return error, not sleep");
    }

    #[tokio::test]
    async fn cancel_token_aborts_cancelable() {
        let token = CancellationToken::new();
        token.cancel();

        let result = cancelable(&token, std::future::pending::<()>()).await;
        assert!(result.is_err(), "cancelled token must abort cancelable");
    }

    #[tokio::test]
    async fn cancel_token_aborts_cancelable_sleep() {
        let token = CancellationToken::new();
        token.cancel();

        let result = cancelable_sleep(&token, Duration::from_secs(3600)).await;
        assert!(result.is_err(), "cancelled token must abort sleep");
    }

    #[test]
    fn provider_error_body_preview_is_truncated() {
        let body = vec![b'x'; MAX_PROVIDER_ERROR_BODY_BYTES + 1];
        let preview = provider_error_body_preview(&body);

        assert!(preview.ends_with("[truncated]"));
        assert!(!preview.contains(&"x".repeat(MAX_PROVIDER_ERROR_BODY_BYTES + 1)));
    }

    /// Regression for audit LLM-13. DeepSeek's published docs state that
    /// `deepseek-v4-flash` (and `-pro`) support both modes with thinking
    /// enabled *by default* — but every BookForge preset ships
    /// `thinking_disabled: true`, and a disabled request never burns its
    /// output budget on hidden chain-of-thought, so it must not receive the
    /// reasoning ×3 budget or the ≥300s timeout floor.
    #[test]
    fn thinking_disabled_names_do_not_bootstrap_reasoning_budgets() {
        let disabled = offline_provider("https://api.deepseek.com/v1", "deepseek-v4-flash");
        assert!(
            !disabled.is_reasoning(),
            "thinking_disabled flash must not pre-classify as reasoning"
        );
        let disabled_pro = offline_provider("https://api.deepseek.com/v1", "deepseek-v4-pro");
        assert!(!disabled_pro.is_reasoning());

        // With thinking allowed, the documented default applies.
        let mut enabled_config =
            OpenAiCompatibleConfig::deepseek(Some("deepseek-v4-flash".to_string()));
        enabled_config.reasoning_mode = bookforge_core::ReasoningMode::Auto;
        enabled_config.base_url = "https://api.deepseek.test/v1".to_string();
        enabled_config.timeout_seconds = 10;
        enabled_config.api_key_env = "BOOKFORGE_OFFLINE_TEST_API_KEY".to_string();
        let enabled = OpenAiCompatibleProvider::new(enabled_config).expect("provider");
        assert!(
            enabled.is_reasoning(),
            "a thinking-enabled V4 chat model defaults to thinking per provider docs"
        );
    }

    #[test]
    fn dedicated_reasoner_ids_stay_classified_as_reasoning() {
        let reasoner = offline_provider("https://api.deepseek.com/v1", "deepseek-reasoner");
        assert!(
            reasoner.is_reasoning(),
            "deepseek-reasoner-style IDs remain reasoning regardless of the toggle"
        );
    }

    #[test]
    fn reasoning_model_names_cover_gateway_ids_and_current_aliases() {
        for model in [
            "deepseek-flash",
            "deepseek-pro",
            "deepseek-v4-flash",
            "deepseek-v4.1-flash",
            "deepseek/deepseek-v4.1-flash",
            "deepseek/deepseek-v4.1-pro",
            "deepseek/deepseek-v4-pro",
            "openai/o3-mini",
            "o4-mini",
            "o1",
            "openai/gpt-5.6",
            "openai/gpt-6-luna",
        ] {
            assert!(model_ships_with_thinking(model), "{model}");
        }
        for model in [
            "gpt-4o",
            "openai/gpt-4.1-mini",
            "deepseek-chat",
            "o123-other",
        ] {
            assert!(!model_ships_with_thinking(model), "{model}");
        }
        // Only reasoner-named IDs and the o-series ignore a disable toggle.
        for model in ["openai/o3-mini", "deepseek/deepseek-reasoner"] {
            assert!(offline_provider("https://llm.example.test/v1", model).is_reasoning());
        }
        for model in ["openai/gpt-6-luna", "deepseek-flash"] {
            assert!(!offline_provider("https://llm.example.test/v1", model).is_reasoning());
        }
    }

    #[test]
    fn reasoning_detection_accepts_hidden_and_gateway_reasoning() {
        for raw in [
            json!({"choices": [{"message": {"reasoning_content": "work"}}]}),
            json!({"choices": [{"message": {"reasoning": "work"}}]}),
            json!({"choices": [{"message": {"reasoning_details": [{"type": "reasoning.encrypted", "data": "opaque"}]}}]}),
            json!({"usage": {"completion_tokens_details": {"reasoning_tokens": 32}}}),
            json!({"usage": {"output_tokens_details": {"reasoning_tokens": 32}}}),
        ] {
            assert!(response_has_reasoning(&raw), "{raw}");
        }
        assert!(!response_has_reasoning(&json!({
            "choices": [{"message": {"reasoning": "", "reasoning_details": []}}],
            "usage": {"completion_tokens_details": {"reasoning_tokens": 0}}
        })));
    }

    #[test]
    fn token_usage_sums_reported_fields_and_keeps_unreported_ones_absent() {
        let mut usage = TokenUsage::default();
        usage.add(TokenUsage {
            input: Some(3),
            cached_input: None,
            output: Some(2),
        });
        usage.add(TokenUsage {
            input: None,
            cached_input: None,
            output: Some(5),
        });
        assert_eq!(
            usage,
            TokenUsage {
                input: Some(3),
                cached_input: None,
                output: Some(7),
            }
        );
    }

    #[tokio::test]
    async fn reasoning_only_response_preserves_budget_exhaustion_and_usage() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let _ = read_mock_request(&mut stream).await;
            let body = json!({
                "choices": [{"message": {"content": null}, "finish_reason": "length"}],
                "usage": {"prompt_tokens": 20, "completion_tokens": 32,
                    "completion_tokens_details": {"reasoning_tokens": 32}}
            })
            .to_string();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            let _ = stream.write_all(body.as_bytes()).await;
            // The task result owns the socket until the client is done;
            // an immediate close can reset a Windows loopback connection.
            stream
        });
        let provider = OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: format!("http://{address}"),
            api_key_env: "OLLAMA_API_KEY".to_string(),
            model: "unknown-model".to_string(),
            timeout_seconds: 10,
            provider_max_attempts: 1,
            reasoning_mode: bookforge_core::ReasoningMode::Auto,
            retry_after_policy: RetryAfterPolicy::None,
            max_backoff_seconds: 1,
            max_idle_per_host: 1,
            json_mode: bookforge_core::JsonMode::PromptOnly,
        })
        .unwrap();
        assert!(!provider.is_reasoning());
        let mut request = offline_request();
        request.max_output_tokens = Some(32);
        let response = provider.complete(request).await;
        server.abort();
        let _ = server.await;
        let response = response.expect("reasoning-only truncation must keep its finish reason");

        assert!(response.content.is_empty());
        assert_eq!(response.finish_reason, FinishReason::Length);
        assert_eq!(response.input_tokens, Some(20));
        assert_eq!(response.output_tokens, Some(32));
        assert!(response.is_reasoning_response());
        assert!(provider.is_reasoning());
    }

    #[test]
    fn transient_timing_statuses_are_retryable() {
        assert!(is_retryable_status(408));
        assert!(is_retryable_status(425));
        assert!(is_retryable_status(429));
        assert!(is_retryable_status(503));
        assert!(!is_retryable_status(400));
        assert!(!is_retryable_status(404));
    }

    #[tokio::test]
    async fn oversized_provider_response_body_is_rejected_while_streaming() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test listener should bind");
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.expect("test connection");
            let _ = read_mock_request(&mut stream).await;
            let _ = stream
                .write_all(
                    b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\nConnection: close\r\n\r\n",
                )
                .await;

            let chunk = vec![b'x'; 64 * 1024];
            let chunk_header = format!("{:X}\r\n", chunk.len());
            for _ in 0..=(MAX_PROVIDER_RESPONSE_BODY_BYTES / chunk.len()) {
                if stream.write_all(chunk_header.as_bytes()).await.is_err()
                    || stream.write_all(&chunk).await.is_err()
                    || stream.write_all(b"\r\n").await.is_err()
                {
                    break;
                }
            }
            let _ = stream.write_all(b"0\r\n\r\n").await;
            // Keep queued chunks alive until the client reaches its size
            // guard; an immediate close can reset unread bytes.
            stream
        });

        let provider = OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: format!("http://{addr}"),
            // Local providers intentionally permit an absent API key.
            api_key_env: "OLLAMA_API_KEY".to_string(),
            model: "test-model".to_string(),
            timeout_seconds: 10,
            provider_max_attempts: 1,
            reasoning_mode: bookforge_core::ReasoningMode::Off,
            retry_after_policy: RetryAfterPolicy::None,
            max_backoff_seconds: 1,
            max_idle_per_host: 1,
            json_mode: bookforge_core::JsonMode::PromptOnly,
        })
        .unwrap();
        let outcome = provider.complete(offline_request()).await;
        server_handle.abort();
        let _ = server_handle.await;
        let error = outcome.expect_err("oversized response must be rejected");

        assert!(
            error.to_string().contains(&format!(
                "exceeded the {MAX_PROVIDER_RESPONSE_BODY_BYTES}-byte limit"
            )),
            "unexpected error: {error}"
        );
    }

    /// Regression for the dogfood "slow-trickle" open question: reqwest's
    /// total request timeout must fire on a body that keeps trickling in
    /// forever (headers arrive, bytes dribble), not only on a dead-quiet
    /// connection. One byte per 100ms is slower than any timeout-related
    /// idle detection could rescue; the request must end in a timeout error
    /// at about the configured timeout rather than hang.
    #[tokio::test]
    async fn slow_trickling_body_times_out_instead_of_hanging() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test listener should bind");
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let _ = read_mock_request(&mut stream).await;
            let _ = stream
                .write_all(
                    // Declare a body far larger than we will ever send, then
                    // drip it out one byte per 100ms — forever.
                    b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 1000000\r\nConnection: close\r\n\r\n",
                )
                .await;
            loop {
                if stream.write_all(b"x").await.is_err() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        });

        let provider = OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: format!("http://{addr}"),
            // Local providers intentionally permit an absent API key.
            api_key_env: "OLLAMA_API_KEY".to_string(),
            model: "test-model".to_string(),
            timeout_seconds: 2,
            provider_max_attempts: 1,
            reasoning_mode: bookforge_core::ReasoningMode::Off,
            retry_after_policy: RetryAfterPolicy::None,
            max_backoff_seconds: 1,
            max_idle_per_host: 1,
            json_mode: bookforge_core::JsonMode::PromptOnly,
        })
        .expect("offline provider config should be valid");

        // No output budget => the timeout extension cannot engage, so the
        // effective timeout is exactly the configured 2s.
        let mut request = offline_request();
        request.max_output_tokens = None;
        let started = Instant::now();
        let error = provider
            .complete(request)
            .await
            .expect_err("a slow-trickling body must end in a timeout");
        let elapsed = started.elapsed();
        server_handle.abort();

        assert!(
            matches!(&error, LlmError::Http(error) if error.is_timeout()),
            "expected a timeout error, got: {error}"
        );
        assert!(
            elapsed >= Duration::from_millis(1_500),
            "timeout fired too early: {elapsed:?}"
        );
        assert!(
            elapsed <= Duration::from_secs(10),
            "the request hung instead of timing out: {elapsed:?}"
        );
        assert!(
            !provider.timeout_extension_emitted.load(Ordering::Relaxed),
            "a request without an output budget must not extend the timeout"
        );
    }

    /// The counterpart guarantee: a slow but legitimate generation that needs
    /// longer than the configured timeout must SURVIVE when its output budget
    /// extends the per-request timeout. The body arrives after 3s — past the
    /// 2s configured timeout — and the request still completes.
    #[tokio::test]
    async fn timeout_extension_covers_a_slow_but_legitimate_generation() {
        use tokio::io::AsyncWriteExt;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test listener should bind");
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            let Ok((mut stream, _)) = listener.accept().await else {
                return;
            };
            let _ = read_mock_request(&mut stream).await;
            let payload = json!({
                "choices": [
                    {"message": {"content": "ok"}, "finish_reason": "stop"}
                ],
                "usage": {"prompt_tokens": 1, "completion_tokens": 1, "total_tokens": 2}
            })
            .to_string();
            let header = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                payload.len()
            );
            let _ = stream.write_all(header.as_bytes()).await;
            // A "legitimate" generation that takes 3s against a 2s preset.
            tokio::time::sleep(Duration::from_secs(3)).await;
            let _ = stream.write_all(payload.as_bytes()).await;
            // Keep the socket until the client is done reading.
            std::future::pending::<()>().await;
        });

        let provider = OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: format!("http://{addr}"),
            api_key_env: "OLLAMA_API_KEY".to_string(),
            model: "test-model".to_string(),
            timeout_seconds: 2,
            provider_max_attempts: 1,
            reasoning_mode: bookforge_core::ReasoningMode::Off,
            retry_after_policy: RetryAfterPolicy::None,
            max_backoff_seconds: 1,
            max_idle_per_host: 1,
            json_mode: bookforge_core::JsonMode::PromptOnly,
        })
        .expect("offline provider config should be valid");

        let started = Instant::now();
        let response = provider
            .complete(offline_request())
            .await
            .expect("the extended per-request timeout must cover a slow legit generation");
        let elapsed = started.elapsed();
        server_handle.abort();

        assert_eq!(response.content, "ok");
        assert!(
            elapsed >= Duration::from_millis(2_500),
            "the 2s configured timeout must not have fired before the 3s body: {elapsed:?}"
        );
        assert!(
            provider.timeout_extension_emitted.load(Ordering::Relaxed),
            "the output-budget extension must have engaged"
        );
    }

    /// Verify that json_mode_auto_fallback retries without response_format
    /// when the server returns 400, and does NOT consume a provider attempt.
    #[tokio::test]
    async fn json_mode_auto_fallback_works_with_one_provider_attempt() {
        use tokio::io::AsyncWriteExt;
        // We need to override reading of the API key env var.
        // Use a well-known env var name; the actual value is unused by
        // the test server, but the provider MUST be able to read it.
        unsafe { std::env::set_var("BOOKFORGE_TEST_JSON_FALLBACK_KEY", "test") };

        let request_count = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("test listener should bind");
        let port = listener.local_addr().unwrap().port();

        // Server: returns 400 on the first request (simulating
        // unsupported response_format), then 200 with valid JSON.
        let server_count = request_count.clone();
        let server_handle = tokio::spawn(async move {
            // Retain answered sockets while accepting the fallback request.
            let mut completed_streams = Vec::new();
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                let cnt = server_count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                // Read the request so the client doesn't stall
                let _ = read_mock_request(&mut stream).await;

                if cnt == 0 {
                    // First attempt: 400 — unsupported response_format
                    let body = br#"{"error":{"message":"response_format is not supported"}}"#;
                    let header = format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                } else {
                    // Second attempt: 200 OK with valid translation
                    let body = br#"{"choices":[{"message":{"content":"{\"translation\":\"Ciao\"}"},"finish_reason":"stop"}],"usage":{"prompt_tokens":5,"completion_tokens":3}}"#;
                    let header = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body.len()
                    );
                    let _ = stream.write_all(header.as_bytes()).await;
                    let _ = stream.write_all(body).await;
                }
                completed_streams.push(stream);
            }
        });

        let provider = OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: format!("http://127.0.0.1:{port}"),
            api_key_env: "BOOKFORGE_TEST_JSON_FALLBACK_KEY".to_string(),
            model: "test-model".to_string(),
            timeout_seconds: 10,
            provider_max_attempts: 1,
            reasoning_mode: bookforge_core::ReasoningMode::Off,
            retry_after_policy: RetryAfterPolicy::None,
            max_backoff_seconds: 30,
            max_idle_per_host: 32,
            json_mode: bookforge_core::JsonMode::Auto,
        })
        .unwrap();

        let outcome = provider.complete(offline_request()).await;
        let fallback_disabled = !provider
            .response_format_supported
            .load(std::sync::atomic::Ordering::Relaxed);
        let received = request_count.load(std::sync::atomic::Ordering::SeqCst);
        server_handle.abort();
        let _ = server_handle.await;
        outcome.expect("json_mode_auto_fallback should succeed after 400 fallback");

        // Server should have received 2 requests (first 400, second 200)
        assert_eq!(
            received, 2,
            "expected 2 requests for 400 fallback + successful retry, got {received}"
        );

        // response_format_supported should be set to false after 400
        assert!(
            fallback_disabled,
            "response_format_supported should be false after 400 fallback"
        );
    }

    #[tokio::test]
    async fn request_metadata_freezes_provider_attempts_per_call() {
        use std::sync::{Arc, atomic::AtomicUsize};
        use tokio::io::AsyncWriteExt;
        use tokio::net::TcpListener;

        let request_count = Arc::new(AtomicUsize::new(0));
        let listener = match TcpListener::bind("127.0.0.1:0").await {
            Ok(listener) => listener,
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => return,
            Err(err) => panic!("test listener should bind: {err}"),
        };
        let addr = listener.local_addr().unwrap();
        let server_count = request_count.clone();
        let server_handle = tokio::spawn(async move {
            // Retain answered sockets until the client finishes retrying.
            let mut completed_streams = Vec::new();
            loop {
                let Ok((mut stream, _)) = listener.accept().await else {
                    break;
                };
                server_count.fetch_add(1, Ordering::SeqCst);
                let _ = read_mock_request(&mut stream).await;
                let body = br#"{"error":{"message":"retry me"}}"#;
                let header = format!(
                    "HTTP/1.1 503 Service Unavailable\r\nRetry-After: 0\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    body.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;
                let _ = stream.write_all(body).await;
                completed_streams.push(stream);
            }
        });

        let provider = OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: format!("http://{addr}"),
            // Local providers intentionally permit an absent API key.
            api_key_env: "OLLAMA_API_KEY".to_string(),
            model: "test-model".to_string(),
            timeout_seconds: 10,
            provider_max_attempts: 6,
            reasoning_mode: bookforge_core::ReasoningMode::Off,
            retry_after_policy: RetryAfterPolicy::RespectHeader,
            max_backoff_seconds: 1,
            max_idle_per_host: 4,
            json_mode: bookforge_core::JsonMode::PromptOnly,
        })
        .unwrap();
        let request = |revision, attempts| CompletionRequest {
            system: "translate".to_string(),
            user: "hello".to_string(),
            response_format: ResponseFormat::Json,
            temperature: 0.2,
            max_output_tokens: Some(256),
            metadata: RequestMetadata {
                runtime_config_revision: Some(revision),
                provider_max_attempts: Some(attempts),
                ..RequestMetadata::default()
            },
        };

        provider
            .complete(request(1, 2))
            .await
            .expect_err("the test server always fails");
        assert_eq!(request_count.load(Ordering::SeqCst), 2);

        provider
            .complete(request(2, 4))
            .await
            .expect_err("the test server always fails");
        assert_eq!(
            request_count.load(Ordering::SeqCst),
            6,
            "the later call must use its new frozen attempt limit"
        );

        server_handle.abort();
    }

    #[tokio::test]
    async fn openai_provider_observer_records_response_format_fallback_and_cancellation() {
        use std::sync::Mutex;
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::TcpListener;

        #[derive(Default)]
        struct RecordingObserver {
            starts: Mutex<Vec<WireAttemptStart>>,
            finishes: Mutex<Vec<(String, WireAttemptFinish)>>,
        }

        impl WireAttemptObserver for RecordingObserver {
            fn begin_attempt<'a>(
                &'a self,
                start: WireAttemptStart,
            ) -> Pin<Box<dyn Future<Output = Result<String>> + Send + 'a>> {
                let mut starts = self.starts.lock().unwrap();
                let uid = format!("att_{}", starts.len() + 1);
                starts.push(start);
                Box::pin(async move { Ok(uid) })
            }

            fn finish_attempt(&self, attempt_uid: &str, finish: WireAttemptFinish) {
                self.finishes
                    .lock()
                    .unwrap()
                    .push((attempt_uid.to_string(), finish));
            }
        }

        // Part 1: 400 response_format fallback followed by 200 OK records BOTH sends.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_handle = tokio::spawn(async move {
            for idx in 0..2 {
                let Ok((mut socket, _)) = listener.accept().await else {
                    break;
                };
                let mut buf = [0u8; 4096];
                let _ = socket.read(&mut buf).await;
                let response = if idx == 0 {
                    let body = r#"{"error":{"message":"response_format unsupported"}}"#;
                    format!(
                        "HTTP/1.1 400 Bad Request\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                } else {
                    let body = r#"{"choices":[{"message":{"content":"{\"ok\":true}"},"finish_reason":"stop"}],"usage":{"prompt_tokens":42,"completion_tokens":11}}"#;
                    format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        body.len(),
                        body
                    )
                };
                let _ = socket.write_all(response.as_bytes()).await;
            }
        });

        let observer = Arc::new(RecordingObserver::default());
        let provider = OpenAiCompatibleProvider::new(OpenAiCompatibleConfig {
            base_url: format!("http://{addr}/v1"),
            api_key_env: "OLLAMA_API_KEY".to_string(),
            model: "test-model".to_string(),
            timeout_seconds: 10,
            provider_max_attempts: 2,
            reasoning_mode: bookforge_core::ReasoningMode::Auto,
            retry_after_policy: RetryAfterPolicy::Fixed,
            max_backoff_seconds: 1,
            max_idle_per_host: 2,
            json_mode: bookforge_core::JsonMode::Auto,
        })
        .unwrap()
        .with_attempt_observer(observer.clone());

        let resp = provider
            .complete(CompletionRequest {
                system: "sys".to_string(),
                user: "usr".to_string(),
                response_format: ResponseFormat::Json,
                temperature: 0.2,
                max_output_tokens: Some(64),
                metadata: RequestMetadata {
                    provider: Some("openai-compatible".to_string()),
                    model: Some("test-model".to_string()),
                    segment_ids: vec!["seg_1".to_string(), "seg_2".to_string()],
                    phase: Some(AttemptPhase::Primary),
                    ..RequestMetadata::default()
                },
            })
            .await
            .expect("fallback retry should succeed");
        assert_eq!(resp.input_tokens, Some(42));
        assert_eq!(resp.output_tokens, Some(11));
        server_handle.abort();

        {
            let starts = observer.starts.lock().unwrap();
            let finishes = observer.finishes.lock().unwrap();
            assert_eq!(
                starts.len(),
                2,
                "400 fallback + 200 retry must record 2 sends"
            );
            assert_eq!(finishes.len(), 2);
            assert_eq!(starts[0].retry_reason, None);
            assert_eq!(
                starts[1].retry_reason.as_deref(),
                Some("response_format_fallback")
            );
            assert_eq!(finishes[0].1.outcome, WireAttemptOutcome::Failure);
            assert_eq!(finishes[0].1.http_status, Some(400));
            assert_eq!(finishes[1].1.outcome, WireAttemptOutcome::Success);
            assert_eq!(finishes[1].1.http_status, Some(200));
            assert_eq!(finishes[1].1.input_tokens, Some(42));
            assert_eq!(finishes[1].1.output_tokens, Some(11));
        }

        // Part 2: Mid-flight cancellation records `Cancelled` with no tokens.
        let slow_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let slow_addr = slow_listener.local_addr().unwrap();
        let (accepted_tx, accepted_rx) = tokio::sync::oneshot::channel();
        let slow_server = tokio::spawn(async move {
            let Ok((mut socket, _)) = slow_listener.accept().await else {
                return;
            };
            let mut buf = [0u8; 4096];
            let _ = socket.read(&mut buf).await;
            let _ = accepted_tx.send(());
            tokio::time::sleep(Duration::from_secs(30)).await;
        });

        let cancel_token = CancellationToken::new();
        let cancel_observer = Arc::new(RecordingObserver::default());
        let cancel_provider = OpenAiCompatibleProvider::new_with_cancel(
            OpenAiCompatibleConfig {
                base_url: format!("http://{slow_addr}/v1"),
                api_key_env: "OLLAMA_API_KEY".to_string(),
                model: "test-model".to_string(),
                timeout_seconds: 10,
                provider_max_attempts: 1,
                reasoning_mode: bookforge_core::ReasoningMode::Auto,
                retry_after_policy: RetryAfterPolicy::Fixed,
                max_backoff_seconds: 1,
                max_idle_per_host: 2,
                json_mode: bookforge_core::JsonMode::PromptOnly,
            },
            cancel_token.clone(),
        )
        .unwrap()
        .with_attempt_observer(cancel_observer.clone());

        let token_clone = cancel_token.clone();
        tokio::spawn(async move {
            let _ = accepted_rx.await;
            token_clone.cancel();
        });

        let err = cancel_provider
            .complete(CompletionRequest {
                system: "sys".to_string(),
                user: "usr".to_string(),
                response_format: ResponseFormat::Json,
                temperature: 0.2,
                max_output_tokens: Some(64),
                metadata: RequestMetadata::default(),
            })
            .await
            .expect_err("cancelled call must fail");
        assert!(err.to_string().contains("interrupted"));
        slow_server.abort();

        let finishes = cancel_observer.finishes.lock().unwrap();
        assert_eq!(finishes.len(), 1);
        assert_eq!(finishes[0].1.outcome, WireAttemptOutcome::Cancelled);
        assert_eq!(finishes[0].1.input_tokens, None);
        assert_eq!(finishes[0].1.output_tokens, None);
    }
}

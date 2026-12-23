use crate::{
    CompletionRequest, FinishReason, LlmError, LlmProvider, PromptLibrary, PromptTemplate, QaIssue,
    QaSegmentReview, RequestMetadata, ResponseFormat, SegmentTranslation, TranslationRunConfig,
    concurrency::PauseState,
};
use bookforge_core::{
    config::QaRunConfig,
    segment::{Segment, SegmentId, SegmentStatus},
};
use serde::{Deserialize, Serialize};
use std::{
    collections::{HashMap, VecDeque},
    sync::Arc,
};
use tokio::sync::Semaphore;
use tokio::task::JoinSet;

const DEFAULT_QA_MAX_OUTPUT_TOKENS: u32 = 8_192;
const DEFAULT_REASONING_QA_MAX_OUTPUT_TOKENS: u32 = 24_576;

#[derive(Debug, Deserialize)]
struct QaBatchResponse {
    // Reviews are decoded one at a time so one malformed review cannot
    // discard its valid neighbours or force a re-request of the batch.
    reviews: Vec<serde_json::Value>,
}

#[derive(Debug, Deserialize)]
struct QaBatchReview {
    verdict: String,
    #[serde(default)]
    issues: Vec<QaIssue>,
}

#[derive(Debug, Clone)]
struct QaWorkItem {
    segment: Segment,
    translation: SegmentTranslation,
}

#[derive(Debug, Serialize)]
struct QaPromptItem {
    id: String,
    segment_id: String,
    book_title: Option<String>,
    section_title: Option<String>,
    source: String,
    translation: String,
    glossary: serde_json::Value,
    required_markers: Vec<String>,
    protected_spans: Vec<String>,
}

#[derive(Debug)]
struct QaBatchRequestError {
    error: LlmError,
    truncated: bool,
}

impl QaBatchRequestError {
    fn other(error: LlmError) -> Self {
        Self {
            error,
            truncated: false,
        }
    }

    fn truncated(error: LlmError) -> Self {
        Self {
            error,
            truncated: true,
        }
    }

    fn from_json(error: serde_json::Error) -> Self {
        let truncated = error.is_eof();
        Self {
            error: LlmError::Json(error),
            truncated,
        }
    }

    fn should_split(&self) -> bool {
        self.truncated || is_json_shape_error(&self.error)
    }
}

impl std::fmt::Display for QaBatchRequestError {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.error.fmt(formatter)
    }
}

pub async fn qa_segments_parallel<P>(
    provider: P,
    segments: &[Segment],
    translations: &[SegmentTranslation],
    config: &TranslationRunConfig,
    qa_config: &QaRunConfig,
) -> Vec<QaSegmentReview>
where
    P: LlmProvider,
{
    qa_segments_parallel_with_max_output_tokens(
        provider,
        segments,
        translations,
        config,
        qa_config,
        None,
    )
    .await
}

pub async fn qa_segments_parallel_with_max_output_tokens<P>(
    provider: P,
    segments: &[Segment],
    translations: &[SegmentTranslation],
    config: &TranslationRunConfig,
    qa_config: &QaRunConfig,
    max_output_tokens: Option<u32>,
) -> Vec<QaSegmentReview>
where
    P: LlmProvider,
{
    let library = Arc::new(PromptLibrary::global().clone());
    let provider = Arc::new(provider);
    let semaphore = Arc::new(Semaphore::new(qa_config.concurrency.max(1)));
    // An explicit per-call cap wins; otherwise the cap saved with the job
    // (so a resume without the flag keeps it); otherwise a reasoning-aware
    // default (24,576 when QA runs on a reasoning provider so hidden
    // chain-of-thought does not starve JSON verdicts, 8,192 otherwise).
    let max_output_tokens = max_output_tokens
        .or(qa_config.max_output_tokens)
        .unwrap_or_else(|| {
            if provider.is_reasoning() {
                DEFAULT_REASONING_QA_MAX_OUTPUT_TOKENS
            } else {
                DEFAULT_QA_MAX_OUTPUT_TOKENS
            }
        })
        .max(1);
    let mut tasks = JoinSet::new();

    let by_segment = segments
        .iter()
        .map(|segment| (segment.id.0.as_str(), segment.clone()))
        .collect::<HashMap<_, _>>();

    let mut items = Vec::new();
    let mut review_order = HashMap::new();

    for translation in translations.iter().cloned() {
        if !reviewable_translation(&translation) {
            continue;
        }
        let Some(segment) = by_segment.get(translation.segment_id.0.as_str()).cloned() else {
            continue;
        };
        review_order.insert(translation.segment_id.0.clone(), translation.ordinal);
        items.push(QaWorkItem {
            segment,
            translation,
        });
    }

    for chunk in chunk_qa_items(&items, qa_config.batch_target_tokens) {
        let provider = provider.clone();
        let library = library.clone();
        let semaphore = semaphore.clone();
        let config = config.clone();
        let chunk_for_error = chunk.clone();

        tasks.spawn(async move {
            if let Some(signal) = config.pause_signal.as_ref()
                && signal.wait_until_running_or_stopped().await == PauseState::Stopped
            {
                return chunk_for_error
                    .iter()
                    .map(|item| qa_error_review(item, "qa_stopped", "QA pass stopped"))
                    .collect::<Vec<_>>();
            }
            let Ok(_permit) = semaphore.acquire_owned().await else {
                return chunk_for_error
                    .iter()
                    .map(|item| qa_error_review(item, "qa_cancelled", "QA semaphore closed"))
                    .collect::<Vec<_>>();
            };
            request_qa_batch_resilient(&*provider, &library, &chunk, &config, max_output_tokens)
                .await
        });
    }

    let mut reviews = Vec::with_capacity(translations.len());
    while let Some(result) = tasks.join_next().await {
        match result {
            Ok(mut chunk_reviews) => reviews.append(&mut chunk_reviews),
            Err(err) => {
                reviews.push(QaSegmentReview {
                    segment_id: SegmentId("unknown".to_string()),
                    verdict: "error".to_string(),
                    issues: vec![QaIssue {
                        severity: "high".to_string(),
                        kind: "qa_task_panic".to_string(),
                        message: format!("QA task panicked: {err}"),
                        source_excerpt: None,
                        translation_excerpt: None,
                    }],
                });
            }
        }
    }

    reviews.sort_by_key(|review| {
        review_order
            .get(review.segment_id.0.as_str())
            .copied()
            .unwrap_or(usize::MAX)
    });
    reviews
}

fn reviewable_translation(translation: &SegmentTranslation) -> bool {
    matches!(
        translation.status,
        SegmentStatus::Succeeded | SegmentStatus::SkippedCached | SegmentStatus::NeedsReview
    ) && !translation.joined_text().trim().is_empty()
}

async fn request_qa_batch_resilient<P>(
    provider: &P,
    library: &PromptLibrary,
    items: &[QaWorkItem],
    config: &TranslationRunConfig,
    max_output_tokens: u32,
) -> Vec<QaSegmentReview>
where
    P: LlmProvider,
{
    let mut queue = VecDeque::from([items.to_vec()]);
    let mut reviews = Vec::new();

    while let Some(chunk) = queue.pop_front() {
        match request_qa_batch(
            provider,
            &library.qa_batch,
            &chunk,
            config,
            max_output_tokens,
        )
        .await
        {
            Ok(mut chunk_reviews) => reviews.append(&mut chunk_reviews),
            Err(error) if matches!(error.error, LlmError::BudgetExceeded(_)) => {
                let message = format!("QA pass stopped: {error}");
                reviews.extend(
                    chunk
                        .iter()
                        .map(|item| qa_error_review(item, "qa_budget_exceeded", &message)),
                );
                for remaining in queue.drain(..) {
                    reviews.extend(
                        remaining
                            .iter()
                            .map(|item| qa_error_review(item, "qa_budget_exceeded", &message)),
                    );
                }
                break;
            }
            Err(error) if error.should_split() && chunk.len() > 1 => {
                let mid = chunk.len() / 2;
                queue.push_front(chunk[mid..].to_vec());
                queue.push_front(chunk[..mid].to_vec());
            }
            Err(error) => {
                let message = format!("QA pass failed: {error}");
                reviews.extend(
                    chunk
                        .iter()
                        .map(|item| qa_error_review(item, "qa_request_failed", &message)),
                );
            }
        }
    }

    reviews
}

async fn request_qa_batch<P>(
    provider: &P,
    template: &PromptTemplate,
    items: &[QaWorkItem],
    config: &TranslationRunConfig,
    max_output_tokens: u32,
) -> Result<Vec<QaSegmentReview>, QaBatchRequestError>
where
    P: LlmProvider,
{
    wait_for_qa_pause(config)
        .await
        .map_err(QaBatchRequestError::other)?;

    use crate::Substitutions;

    let prompt_items = items
        .iter()
        .map(|item| {
            let (glossary_json, _glossary_prose) =
                crate::scheduler::glossary_for_segment(config, &item.segment.id.0);
            QaPromptItem {
                id: item.segment.id.0.clone(),
                segment_id: item.segment.id.0.clone(),
                book_title: item.segment.metadata.book_title.clone(),
                section_title: item.segment.metadata.section_title.clone(),
                source: item.segment.source.text.clone(),
                translation: item.translation.joined_text(),
                glossary: glossary_json,
                required_markers: item.segment.constraints.preserve_markers.clone(),
                protected_spans: item.segment.constraints.preserve_spans.clone(),
            }
        })
        .collect::<Vec<_>>();

    let mut vars = Substitutions::new();
    vars.string(
        "source_language",
        bookforge_core::language::prompt_language_name(
            config
                .source_language
                .as_deref()
                .unwrap_or("the source language"),
        ),
    )
    .string(
        "target_language",
        bookforge_core::language::prompt_language_name(&config.target_language),
    )
    .raw(
        "style_guide_block",
        config
            .style
            .as_ref()
            .map(|style| style.rendered_block.clone())
            .unwrap_or_default(),
    )
    .raw(
        "entity_agreement_block",
        config
            .entities
            .as_ref()
            .map(|entities| entities.rendered_block.clone())
            .unwrap_or_default(),
    )
    .json_compact("items_json", &prompt_items);

    let rendered = template
        .render(&vars)
        .map_err(|e| QaBatchRequestError::other(LlmError::Provider(e.to_string())))?;
    let (runtime_config_revision, provider_max_attempts) = config.request_runtime_metadata();
    let response = provider
        .complete(CompletionRequest {
            system: rendered.system,
            user: rendered.user,
            response_format: ResponseFormat::Json,
            temperature: 0.0,
            max_output_tokens: Some(max_output_tokens),
            metadata: RequestMetadata {
                segment_id: None,
                block_ids: items
                    .iter()
                    .flat_map(|item| item.segment.block_ids.iter().map(|id| id.0.clone()))
                    .collect(),
                prompt_template: Some(template.name.clone()),
                prompt_version: Some(template.version.clone()),
                provider: Some(config.provider.clone()),
                model: Some(config.model.clone()),
                source_checksum: None,
                runtime_config_revision,
                provider_max_attempts,
                batch_id: None,
                segment_ids: items.iter().map(|item| item.segment.id.0.clone()).collect(),
                phase: Some(crate::AttemptPhase::Qa),
            },
        })
        .await
        .map_err(QaBatchRequestError::other)?;

    if response.finish_reason == FinishReason::Length {
        return Err(QaBatchRequestError::truncated(LlmError::InvalidResponse(
            format!(
                "QA output was truncated: max_output_tokens limit ({max_output_tokens}) reached; \
                 reasoning shares this budget, so raise --qa-max-output-tokens"
            ),
        )));
    }

    let parsed: QaBatchResponse =
        serde_json::from_str(&response.content).map_err(QaBatchRequestError::from_json)?;
    let mut by_id: HashMap<String, Vec<serde_json::Value>> = HashMap::new();
    for review in parsed.reviews {
        if let Some(id) = review.get("id").and_then(serde_json::Value::as_str) {
            by_id.entry(id.to_owned()).or_default().push(review);
        }
    }

    let mut reviews = Vec::with_capacity(items.len());
    for item in items {
        let Some(mut matches) = by_id.remove(item.segment.id.0.as_str()) else {
            reviews.push(qa_error_review(
                item,
                "qa_response_omitted",
                "QA provider response omitted this segment",
            ));
            continue;
        };
        // Two verdicts for one segment are ambiguous whichever comes first.
        if matches.len() != 1 {
            reviews.push(qa_error_review(
                item,
                "qa_response_duplicate",
                "QA provider returned duplicate reviews for this segment",
            ));
            continue;
        }
        let review =
            match serde_json::from_value::<QaBatchReview>(matches.pop().expect("one review")) {
                Ok(review) => review,
                Err(error) => {
                    reviews.push(qa_error_review(
                        item,
                        "qa_response_invalid",
                        format!("Malformed QA review: {error}"),
                    ));
                    continue;
                }
            };
        reviews.push(validated_qa_review(item, review));
    }

    Ok(reviews)
}

/// Normalize one decoded review. Unknown verdicts degrade to `warn` with an
/// explanatory finding (audit ⚪ group); issues must carry a known severity
/// and a nonempty kind and message; a `pass` that reports issues is a
/// contradiction and is treated as `warn`.
fn validated_qa_review(item: &QaWorkItem, review: QaBatchReview) -> QaSegmentReview {
    let (verdict, verdict_issue) = crate::validation::normalize_qa_verdict(&review.verdict);
    let mut issues = review.issues;
    for issue in &mut issues {
        issue.severity = issue.severity.trim().to_ascii_lowercase();
        if !matches!(issue.severity.as_str(), "low" | "medium" | "high") {
            return qa_error_review(
                item,
                "qa_response_invalid",
                "QA issue severity must be low, medium, or high",
            );
        }
        if issue.kind.trim().is_empty() || issue.message.trim().is_empty() {
            return qa_error_review(
                item,
                "qa_response_invalid",
                "QA issue kind and message must be nonempty",
            );
        }
    }
    let mut verdict = verdict.to_string();
    if verdict == "pass" && !issues.is_empty() {
        verdict = "warn".to_string();
        issues.extend(
            qa_error_review(
                item,
                "qa_response_invalid",
                "QA review says pass but also reports issues",
            )
            .issues,
        );
    }
    if let Some(message) = verdict_issue {
        issues.push(QaIssue {
            severity: "low".to_string(),
            kind: "qa_unknown_verdict".to_string(),
            message,
            source_excerpt: None,
            translation_excerpt: None,
        });
    }
    QaSegmentReview {
        segment_id: item.translation.segment_id.clone(),
        verdict,
        issues,
    }
}

async fn wait_for_qa_pause(config: &TranslationRunConfig) -> Result<(), LlmError> {
    if let Some(signal) = config.pause_signal.as_ref()
        && signal.wait_until_running_or_stopped().await == PauseState::Stopped
    {
        return Err(LlmError::Provider("QA request stopped".to_string()));
    }
    Ok(())
}

fn chunk_qa_items(items: &[QaWorkItem], budget_tokens: usize) -> Vec<Vec<QaWorkItem>> {
    let budget_tokens = budget_tokens.max(1);
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_tokens = 0usize;

    for item in items {
        let item_tokens = estimate_qa_item_tokens(item).max(1);
        if !current.is_empty() && current_tokens.saturating_add(item_tokens) > budget_tokens {
            chunks.push(std::mem::take(&mut current));
            current_tokens = 0;
        }
        current.push(item.clone());
        current_tokens = current_tokens.saturating_add(item_tokens);
    }

    if !current.is_empty() {
        chunks.push(current);
    }

    chunks
}

fn estimate_qa_item_tokens(item: &QaWorkItem) -> usize {
    96 + item.segment.source.token_estimate.max(1)
        + estimate_text_tokens(&item.translation.joined_text())
        + estimate_text_tokens(&item.segment.metadata.book_title.clone().unwrap_or_default())
        + estimate_text_tokens(
            &item
                .segment
                .metadata
                .section_title
                .clone()
                .unwrap_or_default(),
        )
        + item
            .segment
            .constraints
            .preserve_markers
            .iter()
            .map(|marker| estimate_text_tokens(marker))
            .sum::<usize>()
        + item
            .segment
            .constraints
            .preserve_spans
            .iter()
            .map(|span| estimate_text_tokens(span))
            .sum::<usize>()
}

/// Per-item text counting for QA prompts: the canonical script-aware
/// estimator with the historical one-token floor so tiny fields
/// (markers, ids) still reserve space in the batch budget.
fn estimate_text_tokens(text: &str) -> usize {
    bookforge_core::segment::estimate_tokens(text).max(1)
}

fn is_json_shape_error(error: &LlmError) -> bool {
    matches!(error, LlmError::Json(_) | LlmError::InvalidResponse(_))
}

fn qa_error_review(item: &QaWorkItem, kind: &str, message: impl Into<String>) -> QaSegmentReview {
    QaSegmentReview {
        segment_id: item.translation.segment_id.clone(),
        verdict: "warn".to_string(),
        issues: vec![QaIssue {
            severity: "medium".to_string(),
            kind: kind.to_string(),
            message: message.into(),
            source_excerpt: None,
            translation_excerpt: None,
        }],
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompletionResponse, ProviderCapabilities};
    use bookforge_core::{
        config::TranslationProfile,
        ir::{BlockId, SectionId},
        scheduler::SchedulerConfig,
        segment::{
            BlockTranslation, SegmentBlock, SegmentConstraints, SegmentContext, SegmentMetadata,
            SegmentSource, SegmentTextRun,
        },
    };
    use serde_json::json;
    use std::sync::Mutex;

    #[derive(Default)]
    struct CaptureQaProvider {
        requests: Arc<Mutex<Vec<CompletionRequest>>>,
        omit_last_review: bool,
    }

    impl LlmProvider for CaptureQaProvider {
        async fn complete(
            &self,
            request: CompletionRequest,
        ) -> crate::provider::Result<CompletionResponse> {
            let ids = extract_ids_from_qa_prompt(&request.user);
            self.requests.lock().expect("requests mutex").push(request);
            let review_count = if self.omit_last_review {
                ids.len().saturating_sub(1)
            } else {
                ids.len()
            };
            let reviews = ids
                .into_iter()
                .take(review_count)
                .map(|id| {
                    json!({
                        "id": id,
                        "verdict": "pass",
                        "issues": [],
                    })
                })
                .collect::<Vec<_>>();

            Ok(CompletionResponse {
                content: serde_json::to_string(&json!({ "reviews": reviews }))?,
                input_tokens: None,
                input_cached_tokens: None,
                output_tokens: None,
                finish_reason: FinishReason::Stop,
                provider_latency_ms: 0,
                raw: json!({}),
            })
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                supports_json_response_format: true,
                supports_usage_tokens: false,
            }
        }
    }

    #[derive(Clone, Copy)]
    enum ForcedTruncation {
        FinishReasonLength,
        PrematureEof,
    }

    struct SplitRetryQaProvider {
        requests: Arc<Mutex<Vec<CompletionRequest>>>,
        truncation: ForcedTruncation,
        recover_single_items: bool,
    }

    impl LlmProvider for SplitRetryQaProvider {
        async fn complete(
            &self,
            request: CompletionRequest,
        ) -> crate::provider::Result<CompletionResponse> {
            let ids = extract_ids_from_qa_prompt(&request.user);
            let should_truncate = ids.len() > 1 || !self.recover_single_items;
            self.requests.lock().expect("requests mutex").push(request);

            if should_truncate {
                return Ok(match self.truncation {
                    ForcedTruncation::FinishReasonLength => CompletionResponse {
                        // A syntactically complete body proves the finish reason itself
                        // triggers recovery rather than relying on JSON parsing to fail.
                        content: serde_json::to_string(&json!({ "reviews": [] }))?,
                        input_tokens: None,
                        input_cached_tokens: None,
                        output_tokens: None,
                        finish_reason: FinishReason::Length,
                        provider_latency_ms: 0,
                        raw: json!({}),
                    },
                    ForcedTruncation::PrematureEof => CompletionResponse {
                        content: format!(
                            r#"{{"reviews":[{{"id":"{}","verdict":"pass","issues":["#,
                            ids.first().map(String::as_str).unwrap_or("unknown")
                        ),
                        input_tokens: None,
                        input_cached_tokens: None,
                        output_tokens: None,
                        finish_reason: FinishReason::Stop,
                        provider_latency_ms: 0,
                        raw: json!({}),
                    },
                });
            }

            let reviews = ids
                .into_iter()
                .map(|id| {
                    json!({
                        "id": id,
                        "verdict": "pass",
                        "issues": [],
                    })
                })
                .collect::<Vec<_>>();
            Ok(CompletionResponse {
                content: serde_json::to_string(&json!({ "reviews": reviews }))?,
                input_tokens: None,
                input_cached_tokens: None,
                output_tokens: None,
                finish_reason: FinishReason::Stop,
                provider_latency_ms: 0,
                raw: json!({}),
            })
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                supports_json_response_format: true,
                supports_usage_tokens: false,
            }
        }
    }

    fn extract_ids_from_qa_prompt(user_prompt: &str) -> Vec<String> {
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

    fn run_config() -> TranslationRunConfig {
        TranslationRunConfig {
            source_language: Some("English".to_string()),
            target_language: "Italian".to_string(),
            provider: "mock".to_string(),
            model: "mock".to_string(),
            prompt_version: "v1".to_string(),
            temperature: 0.0,
            scheduler: SchedulerConfig::default(),
            profile: TranslationProfile::Balanced,
            model_context_tokens: None,
            max_output_tokens: None,
            batch_max_output_tokens: None,
            compact_prompts: false,
            glossary: crate::GlossaryRunConfig::default(),
            context: crate::ContextRunConfig::default(),
            context_registry: None,
            style: None,
            entities: None,
            pause_signal: None,
            runtime_settings: None,
        }
    }

    fn qa_config(batch_target_tokens: usize) -> QaRunConfig {
        QaRunConfig {
            max_output_tokens: None,
            reasoning_mode: None,
            concurrency: 1,
            batch_target_tokens,
            model: None,
            provider: None,
            base_url: None,
            api_key_env: None,
        }
    }

    fn segment(id: &str, ordinal: usize, text: &str) -> Segment {
        let block_id = BlockId(format!("block_{id}"));
        Segment {
            id: SegmentId(id.to_string()),
            section_id: SectionId("sec_01".to_string()),
            ordinal,
            block_ids: vec![block_id.clone()],
            source: SegmentSource {
                text: text.to_string(),
                blocks: vec![SegmentBlock {
                    block_id,
                    kind: "p".to_string(),
                    text: text.to_string(),
                    text_runs: vec![SegmentTextRun {
                        id: "r0".to_string(),
                        text: text.to_string(),
                    }],
                    protected_spans: Vec::new(),
                }],
                token_estimate: bookforge_core::segment::estimate_tokens(text).max(1),
            },
            context: SegmentContext::default(),
            metadata: SegmentMetadata::default(),
            constraints: SegmentConstraints::default(),
            checksum: format!("checksum_{id}"),
        }
    }

    fn translation_with_status(
        segment: &Segment,
        text: &str,
        status: SegmentStatus,
    ) -> SegmentTranslation {
        SegmentTranslation {
            segment_id: segment.id.clone(),
            ordinal: segment.ordinal,
            block_ids: segment.block_ids.clone(),
            blocks: vec![BlockTranslation {
                block_id: segment.block_ids[0].clone(),
                text: text.to_string(),
            }],
            checksum: segment.checksum.clone(),
            status,
            template: "translate_segment".to_string(),
            error: None,
            input_tokens: None,
            input_cached_tokens: None,
            output_tokens: None,
            tokens_estimated: false,
            findings: Vec::new(),
        }
    }

    fn translation(segment: &Segment, text: &str) -> SegmentTranslation {
        translation_with_status(segment, text, SegmentStatus::Succeeded)
    }

    #[tokio::test]
    async fn unrecognized_qa_verdict_degrades_to_warn_with_finding() {
        let segments = vec![segment("seg_1", 0, "Hello")];
        let translations = vec![translation(&segments[0], "Ciao")];

        #[derive(Default)]
        struct OddVerdictProvider {
            requests: Arc<Mutex<Vec<CompletionRequest>>>,
        }

        impl LlmProvider for OddVerdictProvider {
            async fn complete(
                &self,
                request: CompletionRequest,
            ) -> crate::provider::Result<CompletionResponse> {
                self.requests.lock().expect("requests mutex").push(request);
                Ok(CompletionResponse {
                    content: serde_json::to_string(&json!({
                        "reviews": [{
                            "id": "seg_1",
                            "verdict": "magnificent",
                            "issues": [],
                        }],
                    }))
                    .unwrap(),
                    input_tokens: None,
                    input_cached_tokens: None,
                    output_tokens: None,
                    finish_reason: FinishReason::Stop,
                    provider_latency_ms: 0,
                    raw: json!({}),
                })
            }

            fn capabilities(&self) -> ProviderCapabilities {
                ProviderCapabilities {
                    supports_json_response_format: true,
                    supports_usage_tokens: true,
                }
            }
        }

        let reviews = qa_segments_parallel(
            OddVerdictProvider::default(),
            &segments,
            &translations,
            &run_config(),
            &qa_config(10_000),
        )
        .await;

        assert_eq!(reviews.len(), 1);
        assert_eq!(
            reviews[0].verdict, "warn",
            "unknown verdicts must not pass through"
        );
        assert!(
            reviews[0]
                .issues
                .iter()
                .any(|issue| issue.kind == "qa_unknown_verdict"
                    && issue.message.contains("magnificent")),
            "the finding should name the raw verdict: {:?}",
            reviews[0].issues
        );
    }

    #[test]
    fn normalize_qa_verdict_accepts_only_the_documented_set() {
        for (raw, expected) in [
            ("pass", "pass"),
            (" WARN ", "warn"),
            ("fail", "fail"),
            ("excellent", "warn"),
            ("", "warn"),
        ] {
            let recognized = matches!(
                raw.trim().to_ascii_lowercase().as_str(),
                "pass" | "warn" | "fail"
            );
            let (verdict, issue) = crate::validation::normalize_qa_verdict(raw);
            assert_eq!(verdict, expected, "input {raw:?}");
            assert_eq!(
                issue.is_some(),
                !recognized,
                "only unrecognized verdicts carry a finding: {raw:?}"
            );
        }
    }

    struct StaticQaProvider {
        reviews: serde_json::Value,
        calls: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl LlmProvider for StaticQaProvider {
        async fn complete(
            &self,
            _request: CompletionRequest,
        ) -> crate::provider::Result<CompletionResponse> {
            self.calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            Ok(CompletionResponse {
                content: json!({"reviews": self.reviews}).to_string(),
                input_tokens: None,
                input_cached_tokens: None,
                output_tokens: None,
                finish_reason: FinishReason::Stop,
                provider_latency_ms: 0,
                raw: json!({}),
            })
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                supports_json_response_format: true,
                supports_usage_tokens: false,
            }
        }
    }

    async fn review_response(reviews: serde_json::Value) -> Vec<QaSegmentReview> {
        let segments = vec![segment("bad", 0, "Hello"), segment("good", 1, "Goodbye")];
        let translations = segments
            .iter()
            .map(|segment| translation(segment, "Ciao"))
            .collect::<Vec<_>>();
        let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let result = qa_segments_parallel(
            StaticQaProvider {
                reviews,
                calls: calls.clone(),
            },
            &segments,
            &translations,
            &run_config(),
            &qa_config(20_000),
        )
        .await;
        assert_eq!(
            calls.load(std::sync::atomic::Ordering::SeqCst),
            1,
            "unrelated valid reviews must survive without a retry"
        );
        result
    }

    #[tokio::test]
    async fn duplicate_qa_reviews_are_ambiguous_in_either_order() {
        for verdicts in [["pass", "fail"], ["fail", "pass"]] {
            let reviews = review_response(json!([
                {"id":"bad", "verdict":verdicts[0], "issues":[]},
                {"id":"good", "verdict":"pass", "issues":[]},
                {"id":"bad", "verdict":verdicts[1], "issues":[]},
            ]))
            .await;
            assert_eq!(reviews.len(), 2);
            assert_eq!(reviews[0].verdict, "warn");
            assert_eq!(reviews[0].issues[0].kind, "qa_response_duplicate");
            assert_eq!(reviews[1].segment_id.0, "good");
            assert_eq!(reviews[1].verdict, "pass");
        }
    }

    #[tokio::test]
    async fn malformed_and_contradictory_qa_reviews_do_not_discard_valid_neighbors() {
        for (invalid, kind) in [
            (
                json!({"id":"bad", "verdict":7, "issues":[]}),
                "qa_response_invalid",
            ),
            (
                json!({"id":"bad", "verdict":"pass", "issues":[{"severity":"high", "kind":"omission", "message":"A paragraph was omitted"}]}),
                "qa_response_invalid",
            ),
            (
                json!({"id":"bad", "verdict":"fail", "issues":[{"severity":"urgent", "kind":"omission", "message":"A paragraph was omitted"}]}),
                "qa_response_invalid",
            ),
            (
                json!({"id":"bad", "verdict":"warn", "issues":[{"severity":"low", "kind":"", "message":""}]}),
                "qa_response_invalid",
            ),
            (
                json!({"id":"bad", "verdict":"approved", "issues":[]}),
                "qa_unknown_verdict",
            ),
        ] {
            let reviews = review_response(json!([
                invalid, {"id":"good", "verdict":"pass", "issues":[]}
            ]))
            .await;
            assert_eq!(reviews.len(), 2);
            assert_eq!(reviews[0].verdict, "warn");
            assert!(
                reviews[0].issues.iter().any(|issue| issue.kind == kind),
                "{:?}",
                reviews[0].issues
            );
            assert_eq!(reviews[1].verdict, "pass");
            assert!(reviews[1].issues.is_empty());
        }
    }

    #[tokio::test]
    async fn qa_verdict_validation_keeps_valid_warnings_and_failures() {
        let reviews = review_response(json!([
            {"id":"bad", "verdict":" WARN ", "issues":[{"severity":" LOW ", "kind":"register", "message":"Check the register"}]},
            {"id":"good", "verdict":"fail", "issues":[]},
        ]))
        .await;
        assert_eq!(reviews[0].verdict, "warn");
        assert_eq!(reviews[0].issues.len(), 1);
        assert_eq!(reviews[0].issues[0].severity, "low");
        assert_eq!(reviews[0].issues[0].kind, "register");
        assert_eq!(reviews[1].verdict, "fail");
        assert!(reviews[1].issues.is_empty());
    }

    #[tokio::test]
    async fn qa_parallel_uses_batch_prompt_when_budget_allows() {
        let segments = vec![segment("seg_1", 0, "Hello"), segment("seg_2", 1, "Goodbye")];
        let translations = segments
            .iter()
            .map(|segment| translation(segment, "Ciao"))
            .collect::<Vec<_>>();
        let provider = CaptureQaProvider::default();
        let requests = provider.requests.clone();

        let reviews = qa_segments_parallel(
            provider,
            &segments,
            &translations,
            &run_config(),
            &qa_config(10_000),
        )
        .await;

        assert_eq!(reviews.len(), 2);
        assert_eq!(reviews[0].segment_id.0, "seg_1");
        assert_eq!(reviews[1].segment_id.0, "seg_2");
        let requests = requests.lock().expect("requests mutex");
        assert_eq!(requests.len(), 1);
        assert_eq!(
            requests[0].metadata.prompt_template.as_deref(),
            Some("qa_batch")
        );
        assert_eq!(requests[0].metadata.segment_id, None);
        assert!(requests[0].user.contains("\"id\":\"seg_1\""));
        assert!(requests[0].user.contains("\"id\":\"seg_2\""));
    }

    #[tokio::test]
    async fn qa_batch_target_tokens_splits_requests() {
        let segments = vec![segment("seg_1", 0, "Hello"), segment("seg_2", 1, "Goodbye")];
        let translations = segments
            .iter()
            .map(|segment| translation(segment, "Ciao"))
            .collect::<Vec<_>>();
        let provider = CaptureQaProvider::default();
        let requests = provider.requests.clone();

        let reviews = qa_segments_parallel(
            provider,
            &segments,
            &translations,
            &run_config(),
            &qa_config(1),
        )
        .await;

        assert_eq!(reviews.len(), 2);
        assert_eq!(requests.lock().expect("requests mutex").len(), 2);
    }

    #[tokio::test]
    async fn finish_reason_length_splits_and_retries_qa_batch() {
        let segments = vec![segment("seg_1", 0, "Hello"), segment("seg_2", 1, "Goodbye")];
        let translations = segments
            .iter()
            .map(|segment| translation(segment, "Ciao"))
            .collect::<Vec<_>>();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = SplitRetryQaProvider {
            requests: requests.clone(),
            truncation: ForcedTruncation::FinishReasonLength,
            recover_single_items: true,
        };

        let reviews = qa_segments_parallel(
            provider,
            &segments,
            &translations,
            &run_config(),
            &qa_config(10_000),
        )
        .await;

        assert_eq!(reviews.len(), 2);
        assert!(reviews.iter().all(|review| review.verdict == "pass"));
        let request_item_counts = requests
            .lock()
            .expect("requests mutex")
            .iter()
            .map(|request| extract_ids_from_qa_prompt(&request.user).len())
            .collect::<Vec<_>>();
        assert_eq!(request_item_counts, vec![2, 1, 1]);
    }

    #[tokio::test]
    async fn premature_eof_splits_and_retries_qa_batch() {
        let segments = vec![segment("seg_1", 0, "Hello"), segment("seg_2", 1, "Goodbye")];
        let translations = segments
            .iter()
            .map(|segment| translation(segment, "Ciao"))
            .collect::<Vec<_>>();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = SplitRetryQaProvider {
            requests: requests.clone(),
            truncation: ForcedTruncation::PrematureEof,
            recover_single_items: true,
        };

        let reviews = qa_segments_parallel(
            provider,
            &segments,
            &translations,
            &run_config(),
            &qa_config(10_000),
        )
        .await;

        assert_eq!(reviews.len(), 2);
        assert!(reviews.iter().all(|review| review.verdict == "pass"));
        assert_eq!(requests.lock().expect("requests mutex").len(), 3);
    }

    #[tokio::test]
    async fn unrecoverable_truncation_surfaces_qa_request_failed_findings() {
        let segments = vec![segment("seg_1", 0, "Hello"), segment("seg_2", 1, "Goodbye")];
        let translations = segments
            .iter()
            .map(|segment| translation(segment, "Ciao"))
            .collect::<Vec<_>>();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let provider = SplitRetryQaProvider {
            requests: requests.clone(),
            truncation: ForcedTruncation::FinishReasonLength,
            recover_single_items: false,
        };

        let reviews = qa_segments_parallel(
            provider,
            &segments,
            &translations,
            &run_config(),
            &qa_config(10_000),
        )
        .await;

        assert_eq!(reviews.len(), 2);
        assert_eq!(requests.lock().expect("requests mutex").len(), 3);
        for review in reviews {
            assert_eq!(review.verdict, "warn");
            assert_eq!(review.issues[0].kind, "qa_request_failed");
            assert!(review.issues[0].message.contains("QA output was truncated"));
        }
    }

    #[tokio::test]
    async fn configurable_qa_output_cap_reaches_request() {
        let segments = vec![segment("seg_1", 0, "Hello")];
        let translations = vec![translation(&segments[0], "Ciao")];
        let provider = CaptureQaProvider::default();
        let requests = provider.requests.clone();

        let reviews = qa_segments_parallel_with_max_output_tokens(
            provider,
            &segments,
            &translations,
            &run_config(),
            &qa_config(10_000),
            Some(12_345),
        )
        .await;

        assert_eq!(reviews.len(), 1);
        {
            let requests = requests.lock().expect("requests mutex");
            assert_eq!(requests.len(), 1);
            assert_eq!(requests[0].max_output_tokens, Some(12_345));
        }

        // Without a per-call cap, the cap saved with the job applies.
        let provider = CaptureQaProvider::default();
        let requests = provider.requests.clone();
        let mut saved = qa_config(10_000);
        saved.max_output_tokens = Some(137);
        qa_segments_parallel_with_max_output_tokens(
            provider,
            &segments,
            &translations,
            &run_config(),
            &saved,
            None,
        )
        .await;
        assert_eq!(
            requests.lock().expect("requests mutex")[0].max_output_tokens,
            Some(137)
        );
    }

    #[tokio::test]
    async fn omitted_qa_batch_review_returns_warning_for_segment() {
        let segments = vec![segment("seg_1", 0, "Hello"), segment("seg_2", 1, "Goodbye")];
        let translations = segments
            .iter()
            .map(|segment| translation(segment, "Ciao"))
            .collect::<Vec<_>>();
        let provider = CaptureQaProvider {
            omit_last_review: true,
            ..Default::default()
        };

        let reviews = qa_segments_parallel(
            provider,
            &segments,
            &translations,
            &run_config(),
            &qa_config(10_000),
        )
        .await;

        assert_eq!(reviews.len(), 2);
        let omitted = reviews
            .iter()
            .find(|review| review.segment_id.0 == "seg_2")
            .expect("seg_2 should receive an omitted review warning");
        assert_eq!(omitted.verdict, "warn");
        assert_eq!(omitted.issues[0].kind, "qa_response_omitted");
    }

    #[tokio::test]
    async fn qa_reviews_nonempty_needs_review_but_skips_empty_and_failed_translations() {
        let segments = vec![
            segment("reviewable", 0, "Source one"),
            segment("empty", 1, "Source two"),
            segment("failed", 2, "Source three"),
        ];
        let translations = vec![
            translation_with_status(&segments[0], "Traduzione utile", SegmentStatus::NeedsReview),
            translation_with_status(&segments[1], " \n ", SegmentStatus::NeedsReview),
            translation_with_status(&segments[2], "Traduzione parziale", SegmentStatus::Failed),
        ];
        let provider = CaptureQaProvider::default();
        let requests = provider.requests.clone();

        let reviews = qa_segments_parallel(
            provider,
            &segments,
            &translations,
            &run_config(),
            &qa_config(10_000),
        )
        .await;

        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].segment_id.0, "reviewable");
        let requests = requests.lock().expect("requests mutex");
        assert_eq!(requests.len(), 1);
        assert!(requests[0].user.contains("\"id\":\"reviewable\""));
        assert!(!requests[0].user.contains("\"id\":\"empty\""));
        assert!(!requests[0].user.contains("\"id\":\"failed\""));
    }

    #[tokio::test]
    async fn reasoning_qa_provider_raises_default_max_output_tokens_unless_overridden() {
        struct ReasoningCaptureProvider {
            inner: CaptureQaProvider,
            reasoning: bool,
        }
        impl LlmProvider for ReasoningCaptureProvider {
            async fn complete(
                &self,
                request: CompletionRequest,
            ) -> crate::provider::Result<CompletionResponse> {
                self.inner.complete(request).await
            }
            fn capabilities(&self) -> crate::ProviderCapabilities {
                self.inner.capabilities()
            }
            fn is_reasoning(&self) -> bool {
                self.reasoning
            }
        }

        let segments = vec![segment("seg_1", 0, "Hello world")];
        let translations = vec![translation_with_status(
            &segments[0],
            "Ciao mondo",
            SegmentStatus::Succeeded,
        )];
        let mut cfg = run_config();
        cfg.provider = "deepseek".to_string();
        cfg.model = "deepseek-flash".to_string();

        // Reasoning QA without explicit cap gets the raised 24,576 default.
        let reasoning_provider = ReasoningCaptureProvider {
            inner: CaptureQaProvider::default(),
            reasoning: true,
        };
        let reqs_r = reasoning_provider.inner.requests.clone();
        let _ = qa_segments_parallel_with_max_output_tokens(
            reasoning_provider,
            &segments,
            &translations,
            &cfg,
            &qa_config(10_000),
            None,
        )
        .await;
        assert_eq!(
            reqs_r.lock().unwrap()[0].max_output_tokens,
            Some(DEFAULT_REASONING_QA_MAX_OUTPUT_TOKENS)
        );

        // Non-reasoning QA keeps the 8,192 default.
        let plain_provider = ReasoningCaptureProvider {
            inner: CaptureQaProvider::default(),
            reasoning: false,
        };
        let reqs_p = plain_provider.inner.requests.clone();
        let _ = qa_segments_parallel_with_max_output_tokens(
            plain_provider,
            &segments,
            &translations,
            &cfg,
            &qa_config(10_000),
            None,
        )
        .await;
        assert_eq!(
            reqs_p.lock().unwrap()[0].max_output_tokens,
            Some(DEFAULT_QA_MAX_OUTPUT_TOKENS)
        );

        // Explicit cap always wins even on a reasoning provider.
        let capped_provider = ReasoningCaptureProvider {
            inner: CaptureQaProvider::default(),
            reasoning: true,
        };
        let reqs_c = capped_provider.inner.requests.clone();
        let _ = qa_segments_parallel_with_max_output_tokens(
            capped_provider,
            &segments,
            &translations,
            &cfg,
            &qa_config(10_000),
            Some(4_096),
        )
        .await;
        assert_eq!(reqs_c.lock().unwrap()[0].max_output_tokens, Some(4_096));
    }
}

use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque},
    sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    },
};

use bookforge_core::{
    ir::BlockId,
    marker::{marker_ids_in_text, marker_structure_error},
    segment::{Segment, SegmentId, SegmentStatus, estimate_tokens},
};
use serde::{Deserialize, Serialize};
use tokio::{sync::Semaphore, task::JoinSet};

use crate::{
    CompletionRequest, FinishReason, LlmError, LlmProvider, PromptLibrary, RequestMetadata,
    ResponseFormat, SegmentTranslation, Substitutions, TranslationRunConfig,
    concurrency::PauseState,
    provider::TokenUsage,
    validation::{should_validate_source_copy, source_copy_validation_error},
};

const DEFAULT_EDITORIAL_MAX_OUTPUT_TOKENS: u32 = 8_192;
const DEFAULT_REASONING_EDITORIAL_MAX_OUTPUT_TOKENS: u32 = 24_576;
const DEFAULT_CONSISTENCY_BUDGET_TOKENS: usize = 80_000;
const MIN_CONSISTENCY_BUDGET_TOKENS: usize = 12_000;
const MIN_EDITORIAL_OUTPUT_TOKENS: u32 = 512;

/// Configuration for the two-pass Smart Editorial Reviewer.
#[derive(Debug, Clone)]
pub struct EditorialReviewConfig {
    /// Run Pass 1 (whole-book consistency scan) before per-chunk semantic auditing.
    pub consistency_pass: bool,
    /// Run Pass 2 (chapter-ordered semantic, grammar, and consistency audit with redlines).
    pub audit_pass: bool,
    /// Target token budget per Pass 2 audit chunk.
    pub batch_target_tokens: usize,
    /// Maximum concurrent Pass 2 audit requests.
    pub concurrency: usize,
    /// Optional explicit output token cap per request; `None` selects a
    /// reasoning-aware default (24,576 for reasoning models, 8,192 otherwise).
    pub max_output_tokens: Option<u32>,
    /// Maximum token budget for the whole-book digest in Pass 1.
    pub consistency_budget_tokens: usize,
    /// Optional book title shown to the whole-book consistency reviewer.
    pub book_title: Option<String>,
    /// Language used for all editorial commentary (`summary`, `guidance`,
    /// `message`). Defaults to `"English"`; `"target"` resolves to the
    /// translation's target language.
    pub review_language: String,
}

impl Default for EditorialReviewConfig {
    fn default() -> Self {
        Self {
            consistency_pass: true,
            audit_pass: true,
            batch_target_tokens: 6_000,
            concurrency: 4,
            max_output_tokens: None,
            consistency_budget_tokens: DEFAULT_CONSISTENCY_BUDGET_TOKENS,
            book_title: None,
            review_language: "English".to_string(),
        }
    }
}

/// Live progress update emitted while an editorial review is running.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct EditorialReviewProgress {
    pub stage: String,
    pub completed_chunks: usize,
    pub total_chunks: usize,
    pub findings_so_far: usize,
}

pub type EditorialProgressCallback = Arc<dyn Fn(EditorialReviewProgress) + Send + Sync>;

/// One canonical book-wide rule emitted by Pass 1 and injected into Pass 2.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConsistencyRule {
    pub topic: String,
    pub canonical_form: String,
    #[serde(default)]
    pub variants_found: Vec<String>,
    #[serde(default)]
    pub guidance: String,
}

/// One structured editorial finding with an optional marker-validated replacement.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct EditorialFinding {
    pub segment_id: SegmentId,
    pub block_id: BlockId,
    pub severity: String,
    pub kind: String,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub source_excerpt: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub translation_excerpt: Option<String>,
    /// Full-block replacement text that has passed marker and protected-span validation.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub suggested_translation: Option<String>,
    /// True if the reviewer proposed a suggestion that had to be stripped
    /// because it violated marker or protected-span constraints.
    #[serde(default)]
    pub suggestion_rejected_unsafe: bool,
}

/// Complete result of a two-pass editorial review.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct EditorialReviewReport {
    pub summary: Option<String>,
    pub consistency_rules: Vec<ConsistencyRule>,
    pub findings: Vec<EditorialFinding>,
    pub input_tokens: u64,
    pub input_cached_tokens: u64,
    pub output_tokens: u64,
    pub consistency_chunks: usize,
    pub audit_chunks: usize,
    pub rejected_unsafe_suggestions: usize,
}

#[derive(Debug, Clone, Serialize)]
struct EditorialAuditPromptItem {
    id: String,
    segment_id: String,
    block_id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    section_title: Option<String>,
    kind: String,
    source: String,
    translation: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    required_markers: Vec<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    protected_spans: Vec<String>,
}

#[derive(Debug, Clone)]
struct BlockReviewContext {
    item_id: String,
    segment_id: SegmentId,
    block_id: BlockId,
    segment_ordinal: usize,
    section_title: Option<String>,
    kind: String,
    source: String,
    translation: String,
    required_markers: Vec<String>,
    protected_spans: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ConsistencyResponse {
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    consistency_rules: Vec<ConsistencyRule>,
    #[serde(default)]
    inconsistencies: Vec<RawConsistencyIssue>,
}

#[derive(Debug, Deserialize)]
struct RawConsistencyIssue {
    #[serde(default)]
    segment_id: String,
    #[serde(default)]
    block_id: String,
    #[serde(default = "default_medium")]
    severity: String,
    #[serde(default = "default_inconsistency")]
    kind: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    source_excerpt: Option<String>,
    #[serde(default)]
    translation_excerpt: Option<String>,
    #[serde(default)]
    suggested_translation: Option<String>,
}

#[derive(Debug, Deserialize)]
struct AuditResponse {
    #[serde(default)]
    items: Vec<RawAuditItem>,
}

#[derive(Debug, Deserialize)]
struct RawAuditItem {
    id: String,
    #[serde(default)]
    verdict: String,
    #[serde(default)]
    issues: Vec<RawAuditIssue>,
}

#[derive(Debug, Deserialize)]
struct RawAuditIssue {
    #[serde(default = "default_medium")]
    severity: String,
    #[serde(default = "default_style")]
    kind: String,
    #[serde(default)]
    message: String,
    #[serde(default)]
    source_excerpt: Option<String>,
    #[serde(default)]
    translation_excerpt: Option<String>,
    #[serde(default)]
    suggested_translation: Option<String>,
}

fn default_medium() -> String {
    "medium".to_string()
}

fn default_inconsistency() -> String {
    "inconsistency".to_string()
}

fn default_style() -> String {
    "style".to_string()
}

/// Run the Smart Editorial Reviewer (Pass 1 whole-book consistency + Pass 2
/// chapter-ordered semantic/prose audit with marker-validated redlines).
pub async fn run_editorial_review<P>(
    provider: P,
    segments: &[Segment],
    translations: &[SegmentTranslation],
    config: &TranslationRunConfig,
    review_config: &EditorialReviewConfig,
    progress: Option<EditorialProgressCallback>,
) -> Result<EditorialReviewReport, LlmError>
where
    P: LlmProvider,
{
    let library = PromptLibrary::global();
    let provider = Arc::new(provider);
    let contexts = collect_block_contexts(segments, translations);
    if contexts.is_empty() {
        return Ok(EditorialReviewReport::default());
    }

    let validate_source_copy = should_validate_source_copy(
        &config.provider,
        config.source_language.as_deref(),
        &config.target_language,
    );
    let base_output_cap = review_config.max_output_tokens.unwrap_or_else(|| {
        if provider.is_reasoning() {
            DEFAULT_REASONING_EDITORIAL_MAX_OUTPUT_TOKENS
        } else {
            DEFAULT_EDITORIAL_MAX_OUTPUT_TOKENS
        }
    });

    let glossary_block = render_glossary_context(config);
    let style_block = render_style_context(config);
    let entities_block = render_entities_context(config);
    let review_language =
        resolve_review_language(&review_config.review_language, &config.target_language);

    let mut report = EditorialReviewReport::default();
    let mut usage = TokenUsage::default();
    let mut raw_findings: Vec<(usize, EditorialFinding)> = Vec::new();

    let by_segment_block: HashMap<(&str, &str), &BlockReviewContext> = contexts
        .iter()
        .map(|ctx| ((ctx.segment_id.0.as_str(), ctx.block_id.0.as_str()), ctx))
        .collect();
    let by_block_only: HashMap<&str, &BlockReviewContext> = contexts
        .iter()
        .map(|ctx| (ctx.block_id.0.as_str(), ctx))
        .collect();

    // Pass 1: Whole-book consistency review (1 call over digest + full/stratified book text,
    // with automatic digest-budget halving if an endpoint reports a context-length limit).
    if review_config.consistency_pass {
        ensure_not_stopped(config, "consistency pass")?;
        emit_progress(&progress, "consistency", 0, 1, 0);

        let mut effective_budget = compute_consistency_budget(
            review_config.consistency_budget_tokens,
            config.model_context_tokens,
        );
        let book_title = review_config
            .book_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("Untitled book");

        let response = loop {
            let digest = build_book_digest(&contexts, effective_budget);
            let mut vars = Substitutions::new();
            vars.string("book_title", book_title)
                .string(
                    "source_language",
                    config.source_language.as_deref().unwrap_or("auto"),
                )
                .string("target_language", &config.target_language)
                .string("review_language", &review_language)
                .raw("glossary_block", &glossary_block)
                .raw("style_block", &style_block)
                .raw("entities_block", &entities_block)
                .raw("book_digest", &digest);

            let rendered = library
                .editorial_consistency
                .render(&vars)
                .map_err(|err| LlmError::InvalidResponse(err.to_string()))?;
            let prompt_tokens =
                estimate_tokens(&rendered.system).saturating_add(estimate_tokens(&rendered.user));
            let max_output_tokens =
                clamped_output_cap(base_output_cap, prompt_tokens, config.model_context_tokens);

            match provider
                .complete(CompletionRequest {
                    system: rendered.system,
                    user: rendered.user,
                    response_format: ResponseFormat::Json,
                    temperature: 0.1,
                    max_output_tokens: Some(max_output_tokens),
                    metadata: RequestMetadata {
                        provider: Some(config.provider.clone()),
                        model: Some(config.model.clone()),
                        segment_id: Some("editorial_consistency".to_string()),
                        batch_id: Some("editorial_consistency".to_string()),
                        segment_ids: contexts
                            .iter()
                            .map(|c| c.segment_id.0.clone())
                            .collect::<BTreeSet<_>>()
                            .into_iter()
                            .collect(),
                        phase: Some(crate::AttemptPhase::DoubleCheck),
                        block_ids: Vec::new(),
                        prompt_template: Some("editorial_consistency".to_string()),
                        prompt_version: Some(library.editorial_consistency.version.clone()),
                        ..RequestMetadata::default()
                    },
                })
                .await
            {
                Ok(resp) => break resp,
                Err(err)
                    if is_context_limit_error(&err)
                        && effective_budget > MIN_CONSISTENCY_BUDGET_TOKENS =>
                {
                    effective_budget = (effective_budget / 2).max(MIN_CONSISTENCY_BUDGET_TOKENS);
                }
                Err(err) => return Err(err),
            }
        };

        usage.add(TokenUsage::from(&response));
        report.consistency_chunks = 1;

        if let Ok(parsed) = parse_json_response::<ConsistencyResponse>(&response.content) {
            report.summary = parsed
                .summary
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty());
            report.consistency_rules = parsed
                .consistency_rules
                .into_iter()
                .filter(|r| !r.topic.trim().is_empty() && !r.canonical_form.trim().is_empty())
                .collect();

            for issue in parsed.inconsistencies {
                let ctx = by_segment_block
                    .get(&(issue.segment_id.trim(), issue.block_id.trim()))
                    .copied()
                    .or_else(|| by_block_only.get(issue.block_id.trim()).copied());
                let Some(ctx) = ctx else {
                    continue;
                };
                if issue.message.trim().is_empty() {
                    continue;
                }
                let (validated_suggestion, rejected) = sanitize_suggestion(
                    issue.suggested_translation.as_deref(),
                    ctx,
                    validate_source_copy,
                );
                if rejected {
                    report.rejected_unsafe_suggestions += 1;
                }
                raw_findings.push((
                    ctx.segment_ordinal,
                    EditorialFinding {
                        segment_id: ctx.segment_id.clone(),
                        block_id: ctx.block_id.clone(),
                        severity: normalize_severity(&issue.severity),
                        kind: normalize_kind(&issue.kind),
                        message: issue.message.trim().to_string(),
                        source_excerpt: clean_optional(issue.source_excerpt),
                        translation_excerpt: clean_optional(issue.translation_excerpt),
                        suggested_translation: validated_suggestion,
                        suggestion_rejected_unsafe: rejected,
                    },
                ));
            }
        }

        emit_progress(&progress, "consistency", 1, 1, raw_findings.len());
    }

    // Pass 2: Deep semantic, prose, and consistency audit with marker-validated redlines.
    if review_config.audit_pass {
        ensure_not_stopped(config, "audit pass")?;
        let chunks = chunk_block_contexts(&contexts, review_config.batch_target_tokens.max(1));
        let total_chunks = chunks.len();
        report.audit_chunks = total_chunks;
        let consistency_block = render_consistency_rules_block(&report.consistency_rules);

        emit_progress(&progress, "audit", 0, total_chunks, raw_findings.len());

        let semaphore = Arc::new(Semaphore::new(review_config.concurrency.max(1)));
        let shared_config = Arc::new(config.clone());
        let shared_glossary = Arc::new(glossary_block);
        let shared_style = Arc::new(style_block);
        let shared_entities = Arc::new(entities_block);
        let shared_consistency = Arc::new(consistency_block);
        let shared_review_language = Arc::new(review_language.clone());
        let completed = Arc::new(AtomicUsize::new(0));
        let findings_counter = Arc::new(AtomicUsize::new(raw_findings.len()));

        let mut tasks = JoinSet::new();
        for (chunk_idx, chunk) in chunks.into_iter().enumerate() {
            let provider = provider.clone();
            let semaphore = semaphore.clone();
            let config = shared_config.clone();
            let glossary_block = shared_glossary.clone();
            let style_block = shared_style.clone();
            let entities_block = shared_entities.clone();
            let consistency_block = shared_consistency.clone();
            let review_language = shared_review_language.clone();
            let progress = progress.clone();
            let completed = completed.clone();
            let findings_counter = findings_counter.clone();

            tasks.spawn(async move {
                if let Some(signal) = config.pause_signal.as_ref()
                    && signal.wait_until_running_or_stopped().await == PauseState::Stopped
                {
                    return Err(LlmError::Provider("interrupted by user".to_string()));
                }
                let _permit = semaphore
                    .acquire_owned()
                    .await
                    .map_err(|_| LlmError::Provider("editorial audit semaphore closed".into()))?;
                let chunk_out = run_audit_chunk_resilient(
                    &*provider,
                    library,
                    &chunk,
                    &config,
                    AuditPromptContext {
                        glossary_block: &glossary_block,
                        style_block: &style_block,
                        entities_block: &entities_block,
                        consistency_block: &consistency_block,
                        review_language: &review_language,
                        base_output_cap,
                        validate_source_copy,
                        chunk_label: &format!("editorial_audit_{chunk_idx}"),
                    },
                )
                .await?;
                let done = completed.fetch_add(1, Ordering::Relaxed) + 1;
                let total_found = findings_counter
                    .fetch_add(chunk_out.findings.len(), Ordering::Relaxed)
                    + chunk_out.findings.len();
                emit_progress(&progress, "audit", done, total_chunks, total_found);
                Ok::<_, LlmError>(chunk_out)
            });
        }

        while let Some(joined) = tasks.join_next().await {
            ensure_not_stopped(config, "audit join")?;
            let chunk_out = joined.map_err(|err| {
                LlmError::Provider(format!("editorial audit task failed: {err}"))
            })??;
            usage.add(chunk_out.usage);
            report.rejected_unsafe_suggestions += chunk_out.rejected_unsafe;
            raw_findings.extend(chunk_out.findings);
        }
    }

    ensure_not_stopped(config, "editorial review finish")?;

    report.findings = deduplicate_and_sort_findings(raw_findings);
    report.input_tokens = usage.input.unwrap_or(0);
    report.input_cached_tokens = usage.cached_input.unwrap_or(0);
    report.output_tokens = usage.output.unwrap_or(0);
    Ok(report)
}

#[derive(Clone, Copy)]
struct AuditPromptContext<'a> {
    glossary_block: &'a str,
    style_block: &'a str,
    entities_block: &'a str,
    consistency_block: &'a str,
    review_language: &'a str,
    base_output_cap: u32,
    validate_source_copy: bool,
    chunk_label: &'a str,
}

fn resolve_review_language(raw: &str, target_language: &str) -> String {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed.eq_ignore_ascii_case("default") {
        return "English".to_string();
    }
    if trimmed.eq_ignore_ascii_case("target") {
        let target = target_language.trim();
        return if target.is_empty() {
            "English".to_string()
        } else {
            target.to_string()
        };
    }
    trimmed.to_string()
}

struct AuditChunkOutput {
    findings: Vec<(usize, EditorialFinding)>,
    usage: TokenUsage,
    rejected_unsafe: usize,
}

async fn run_audit_chunk_resilient<P: LlmProvider>(
    provider: &P,
    library: &PromptLibrary,
    initial_chunk: &[BlockReviewContext],
    config: &TranslationRunConfig,
    ctx: AuditPromptContext<'_>,
) -> Result<AuditChunkOutput, LlmError> {
    let mut queue: VecDeque<Vec<BlockReviewContext>> = VecDeque::new();
    queue.push_back(initial_chunk.to_vec());

    let mut findings = Vec::new();
    let mut usage = TokenUsage::default();
    let mut rejected_unsafe = 0usize;
    let mut sub_index = 0usize;

    while let Some(chunk) = queue.pop_front() {
        ensure_not_stopped(config, "audit chunk")?;
        sub_index += 1;
        match run_audit_chunk_once(provider, library, &chunk, config, ctx, sub_index).await {
            Ok(out) => {
                usage.add(out.usage);
                rejected_unsafe += out.rejected_unsafe;
                findings.extend(out.findings);
            }
            Err(err) if should_split_on_error(&err) && chunk.len() > 1 => {
                let mid = chunk.len() / 2;
                let right = chunk[mid..].to_vec();
                let left = chunk[..mid].to_vec();
                queue.push_front(right);
                queue.push_front(left);
            }
            Err(err) => return Err(err),
        }
    }

    Ok(AuditChunkOutput {
        findings,
        usage,
        rejected_unsafe,
    })
}

async fn run_audit_chunk_once<P: LlmProvider>(
    provider: &P,
    library: &PromptLibrary,
    chunk: &[BlockReviewContext],
    config: &TranslationRunConfig,
    ctx: AuditPromptContext<'_>,
    sub_index: usize,
) -> Result<AuditChunkOutput, LlmError> {
    let prompt_items: Vec<EditorialAuditPromptItem> = chunk
        .iter()
        .map(|item| EditorialAuditPromptItem {
            id: item.item_id.clone(),
            segment_id: item.segment_id.0.clone(),
            block_id: item.block_id.0.clone(),
            section_title: item.section_title.clone(),
            kind: item.kind.clone(),
            source: item.source.clone(),
            translation: item.translation.clone(),
            required_markers: item.required_markers.clone(),
            protected_spans: item.protected_spans.clone(),
        })
        .collect();

    let mut vars = Substitutions::new();
    vars.string(
        "source_language",
        config.source_language.as_deref().unwrap_or("auto"),
    )
    .string("target_language", &config.target_language)
    .string("review_language", ctx.review_language)
    .raw("glossary_block", ctx.glossary_block)
    .raw("style_block", ctx.style_block)
    .raw("entities_block", ctx.entities_block)
    .raw("consistency_block", ctx.consistency_block)
    .json_compact("items_json", &prompt_items);

    let rendered = library
        .editorial_audit
        .render(&vars)
        .map_err(|err| LlmError::InvalidResponse(err.to_string()))?;
    let prompt_tokens =
        estimate_tokens(&rendered.system).saturating_add(estimate_tokens(&rendered.user));
    let max_output_tokens = clamped_output_cap(
        ctx.base_output_cap,
        prompt_tokens,
        config.model_context_tokens,
    );

    let segment_ids: Vec<String> = chunk
        .iter()
        .map(|c| c.segment_id.0.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let response = provider
        .complete(CompletionRequest {
            system: rendered.system,
            user: rendered.user,
            response_format: ResponseFormat::Json,
            temperature: 0.1,
            max_output_tokens: Some(max_output_tokens),
            metadata: RequestMetadata {
                provider: Some(config.provider.clone()),
                model: Some(config.model.clone()),
                segment_id: segment_ids.first().cloned(),
                batch_id: Some(format!("{}_{sub_index}", ctx.chunk_label)),
                segment_ids,
                phase: Some(crate::AttemptPhase::DoubleCheck),
                block_ids: chunk.iter().map(|c| c.block_id.0.clone()).collect(),
                prompt_template: Some("editorial_audit".to_string()),
                prompt_version: Some(library.editorial_audit.version.clone()),
                ..RequestMetadata::default()
            },
        })
        .await?;

    let usage = TokenUsage::from(&response);
    if response.finish_reason == FinishReason::Length && response.content.trim().is_empty() {
        return Err(LlmError::InvalidResponse(
            "editorial audit response truncated before emitting JSON".to_string(),
        ));
    }

    let parsed: AuditResponse = parse_json_response(&response.content)?;
    let by_id: HashMap<&str, &BlockReviewContext> = chunk
        .iter()
        .map(|item| (item.item_id.as_str(), item))
        .collect();

    let mut findings = Vec::new();
    let mut rejected_unsafe = 0usize;
    for result_item in parsed.items {
        let Some(block_ctx) = by_id.get(result_item.id.as_str()).copied() else {
            continue;
        };
        if result_item.verdict.eq_ignore_ascii_case("ok") && result_item.issues.is_empty() {
            continue;
        }
        for issue in result_item.issues {
            if issue.message.trim().is_empty() {
                continue;
            }
            let (validated_suggestion, rejected) = sanitize_suggestion(
                issue.suggested_translation.as_deref(),
                block_ctx,
                ctx.validate_source_copy,
            );
            if rejected {
                rejected_unsafe += 1;
            }
            findings.push((
                block_ctx.segment_ordinal,
                EditorialFinding {
                    segment_id: block_ctx.segment_id.clone(),
                    block_id: block_ctx.block_id.clone(),
                    severity: normalize_severity(&issue.severity),
                    kind: normalize_kind(&issue.kind),
                    message: issue.message.trim().to_string(),
                    source_excerpt: clean_optional(issue.source_excerpt),
                    translation_excerpt: clean_optional(issue.translation_excerpt),
                    suggested_translation: validated_suggestion,
                    suggestion_rejected_unsafe: rejected,
                },
            ));
        }
    }

    Ok(AuditChunkOutput {
        findings,
        usage,
        rejected_unsafe,
    })
}

fn collect_block_contexts(
    segments: &[Segment],
    translations: &[SegmentTranslation],
) -> Vec<BlockReviewContext> {
    let by_segment: HashMap<&str, &Segment> =
        segments.iter().map(|s| (s.id.0.as_str(), s)).collect();
    let mut out = Vec::new();

    for translation in translations {
        if !matches!(
            translation.status,
            SegmentStatus::Succeeded | SegmentStatus::SkippedCached | SegmentStatus::NeedsReview
        ) {
            continue;
        }
        let Some(segment) = by_segment.get(translation.segment_id.0.as_str()).copied() else {
            continue;
        };
        for block_t in &translation.blocks {
            let Some(source_block) = segment
                .source
                .blocks
                .iter()
                .find(|b| b.block_id == block_t.block_id)
            else {
                continue;
            };
            if source_block.text.trim().is_empty() || block_t.text.trim().is_empty() {
                continue;
            }
            out.push(BlockReviewContext {
                item_id: format!("{}:{}", segment.id.0, block_t.block_id.0),
                segment_id: segment.id.clone(),
                block_id: block_t.block_id.clone(),
                segment_ordinal: segment.ordinal,
                section_title: segment.metadata.section_title.clone(),
                kind: source_block.kind.clone(),
                source: source_block.text.clone(),
                translation: block_t.text.clone(),
                required_markers: marker_ids_in_text(&source_block.text),
                protected_spans: source_block
                    .protected_spans
                    .iter()
                    .map(|span| span.text.clone())
                    .collect(),
            });
        }
    }
    out.sort_by(|a, b| {
        a.segment_ordinal
            .cmp(&b.segment_ordinal)
            .then_with(|| a.block_id.0.cmp(&b.block_id.0))
    });
    out
}

/// Validate a proposed full-block replacement against inline markers,
/// protected spans, and source-copy safety. Returns `(Some(clean), false)` when
/// safe, `(None, false)` when empty/unchanged, or `(None, true)` when rejected
/// for safety violations.
pub fn validate_suggested_translation(
    suggested: Option<&str>,
    source: &str,
    current_translation: &str,
    protected_spans: &[String],
    validate_source_copy: bool,
    section_title: Option<&str>,
) -> (Option<String>, bool) {
    let Some(raw) = suggested.map(str::trim).filter(|s| !s.is_empty()) else {
        return (None, false);
    };
    if raw == current_translation.trim() {
        return (None, false);
    }

    // 1. Exact inline marker tag names, counts, and valid nesting.
    if marker_structure_error(raw).is_some() {
        return (None, true);
    }
    let expected_markers = marker_ids_in_text(source);
    let actual_markers = marker_ids_in_text(raw);
    if !marker_multiset_eq(&expected_markers, &actual_markers) {
        return (None, true);
    }

    // 2. Every protected span must appear verbatim.
    for span in protected_spans {
        if !span.is_empty() && !raw.contains(span.as_str()) {
            return (None, true);
        }
    }

    // 3. Reject suggestions that revert back to untranslated source prose.
    if validate_source_copy && source_copy_validation_error(source, raw, section_title).is_some() {
        return (None, true);
    }

    (Some(raw.to_string()), false)
}

fn sanitize_suggestion(
    suggested: Option<&str>,
    ctx: &BlockReviewContext,
    validate_source_copy: bool,
) -> (Option<String>, bool) {
    validate_suggested_translation(
        suggested,
        &ctx.source,
        &ctx.translation,
        &ctx.protected_spans,
        validate_source_copy,
        ctx.section_title.as_deref(),
    )
}

fn marker_multiset_eq(left: &[String], right: &[String]) -> bool {
    if left.len() != right.len() {
        return false;
    }
    let mut counts: HashMap<&str, isize> = HashMap::new();
    for m in left {
        *counts.entry(m.as_str()).or_default() += 1;
    }
    for m in right {
        *counts.entry(m.as_str()).or_default() -= 1;
    }
    counts.values().all(|&count| count == 0)
}

/// Build a compact whole-book digest for Pass 1 (chapter outline, typography
/// conventions, near-duplicate proper-noun/transliteration variants across
/// chapters, plus full or chapter-stratified translated prose within budget).
fn build_book_digest(contexts: &[BlockReviewContext], budget_tokens: usize) -> String {
    let mut out = String::new();

    // 1. Chapter outline
    let mut chapters: Vec<(String, usize)> = Vec::new();
    for ctx in contexts {
        let title = ctx
            .section_title
            .as_deref()
            .filter(|t| !t.trim().is_empty())
            .unwrap_or("(untitled section)")
            .to_string();
        if let Some(last) = chapters.last_mut()
            && last.0 == title
        {
            last.1 += 1;
        } else {
            chapters.push((title, 1));
        }
    }
    out.push_str("### Chapter outline\n");
    for (idx, (title, count)) in chapters.iter().enumerate() {
        out.push_str(&format!("{}. {} ({} blocks)\n", idx + 1, title, count));
    }

    // 2. Typography and quotation statistics
    let mut guillemets = 0usize;
    let mut straight_double = 0usize;
    let mut curly_double = 0usize;
    let mut straight_apos = 0usize;
    let mut curly_apos = 0usize;
    let mut em_dashes = 0usize;
    for ctx in contexts {
        for ch in ctx.translation.chars() {
            match ch {
                '«' | '»' => guillemets += 1,
                '"' => straight_double += 1,
                '“' | '”' => curly_double += 1,
                '\'' => straight_apos += 1,
                '’' => curly_apos += 1,
                '—' => em_dashes += 1,
                _ => {}
            }
        }
    }
    out.push_str(&format!(
        "\n### Typography stats\nGuillemets («»): {guillemets}, Curly quotes (“”): {curly_double}, Straight quotes (\"): {straight_double}, Curly apostrophes (’): {curly_apos}, Straight apostrophes ('): {straight_apos}, Em-dashes (—): {em_dashes}\n"
    ));

    // 3. Cross-chapter proper-noun / transliteration variant scan
    let variants = detect_proper_noun_variants(contexts);
    if !variants.is_empty() {
        out.push_str("\n### Potential proper-noun / transliteration variants detected\n");
        for (group, samples) in variants.iter().take(40) {
            out.push_str(&format!("- {group}: {}\n", samples.join(", ")));
        }
    }

    // 4. Translated prose (full if within budget, otherwise stratified across chapters)
    let header_tokens = estimate_tokens(&out);
    let prose_budget = budget_tokens.saturating_sub(header_tokens + 512).max(2_000);
    let total_prose_tokens: usize = contexts
        .iter()
        .map(|c| estimate_tokens(&c.translation).saturating_add(16))
        .sum();

    if total_prose_tokens <= prose_budget {
        out.push_str(&format!(
            "\n### Complete translated text ({} blocks)\n",
            contexts.len()
        ));
        let mut last_chapter = String::new();
        for ctx in contexts {
            let chapter = ctx.section_title.as_deref().unwrap_or("");
            if chapter != last_chapter && !chapter.is_empty() {
                out.push_str(&format!("\n## {chapter}\n"));
                last_chapter = chapter.to_string();
            }
            out.push_str(&format!(
                "[{}|{}] {}\n",
                ctx.segment_id.0, ctx.block_id.0, ctx.translation
            ));
        }
    } else {
        let sampled_indices = select_stratified_indices(contexts, prose_budget, &variants);
        out.push_str(&format!(
            "\n### Stratified book sample ({} of {} blocks)\n",
            sampled_indices.len(),
            contexts.len()
        ));
        let mut last_chapter = String::new();
        for idx in sampled_indices {
            let ctx = &contexts[idx];
            let chapter = ctx.section_title.as_deref().unwrap_or("");
            if chapter != last_chapter && !chapter.is_empty() {
                out.push_str(&format!("\n## {chapter}\n"));
                last_chapter = chapter.to_string();
            }
            out.push_str(&format!(
                "[{}|{}] {}\n",
                ctx.segment_id.0, ctx.block_id.0, ctx.translation
            ));
        }
    }

    out
}

/// Detect capitalized tokens that appear in multiple slightly different spellings
/// (e.g., `Plekhanov` vs `Plechanov`, `Iskra` vs `Iskry`, diacritic variants)
/// across translated blocks so Pass 1 immediately sees transliteration drift.
fn detect_proper_noun_variants(contexts: &[BlockReviewContext]) -> Vec<(String, Vec<String>)> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for ctx in contexts {
        for raw_word in ctx.translation.split(|c: char| !c.is_alphabetic()) {
            if raw_word.chars().count() < 5 {
                continue;
            }
            let mut chars = raw_word.chars();
            let Some(first) = chars.next() else {
                continue;
            };
            if first.is_uppercase() && chars.any(char::is_lowercase) {
                *counts.entry(raw_word.to_string()).or_default() += 1;
            }
        }
    }

    // Group words by phonetic/transliteration skeleton (fold kh/ch/h, y/j/i,
    // double consonants, diacritics) and surface groups with 2+ distinct forms.
    let mut by_skeleton: BTreeMap<String, BTreeMap<String, usize>> = BTreeMap::new();
    for (word, count) in counts {
        let skel = transliteration_skeleton(&word);
        if skel.len() >= 4 {
            by_skeleton.entry(skel).or_default().insert(word, count);
        }
    }

    let mut groups: Vec<(usize, String, Vec<String>)> = Vec::new();
    for (skel, forms) in by_skeleton {
        if forms.len() < 2 {
            continue;
        }
        let total: usize = forms.values().sum();
        if total < 2 {
            continue;
        }
        let mut formatted: Vec<(usize, String)> = forms
            .into_iter()
            .map(|(w, c)| (c, format!("{w} ({c}x)")))
            .collect();
        formatted.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        groups.push((total, skel, formatted.into_iter().map(|(_, s)| s).collect()));
    }
    groups.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    groups
        .into_iter()
        .map(|(_, skel, forms)| (skel, forms))
        .collect()
}

fn transliteration_skeleton(word: &str) -> String {
    let lower = word
        .to_lowercase()
        .replace(['á', 'à', 'ä', 'â'], "a")
        .replace(['é', 'è', 'ë', 'ê'], "e")
        .replace(['í', 'ì', 'ï', 'î', 'y', 'j'], "i")
        .replace(['ó', 'ò', 'ö', 'ô'], "o")
        .replace(['ú', 'ù', 'ü', 'û'], "u")
        .replace("kh", "h")
        .replace("ch", "h")
        .replace("sh", "s")
        .replace("zh", "z")
        .replace("ts", "c")
        .replace("tz", "c")
        .replace("v", "w")
        .replace("f", "w");

    let mut out = String::with_capacity(lower.len());
    let mut prev: Option<char> = None;
    for ch in lower.chars() {
        if prev != Some(ch) {
            out.push(ch);
            prev = Some(ch);
        }
    }
    out
}

fn select_stratified_indices(
    contexts: &[BlockReviewContext],
    prose_budget: usize,
    variants: &[(String, Vec<String>)],
) -> Vec<usize> {
    let mut picked = BTreeSet::new();
    let mut used_tokens = 0usize;

    let try_pick = |idx: usize, picked: &mut BTreeSet<usize>, used: &mut usize| -> bool {
        if picked.contains(&idx) {
            return true;
        }
        let cost = estimate_tokens(&contexts[idx].translation).saturating_add(16);
        if used.saturating_add(cost) > prose_budget {
            return false;
        }
        picked.insert(idx);
        *used = used.saturating_add(cost);
        true
    };

    // Priority 1: headings + chapter boundaries.
    let mut last_chapter = String::new();
    for (idx, ctx) in contexts.iter().enumerate() {
        let chapter = ctx.section_title.as_deref().unwrap_or("");
        let is_boundary = chapter != last_chapter || ctx.kind.starts_with('h');
        if is_boundary {
            last_chapter = chapter.to_string();
            let _ = try_pick(idx, &mut picked, &mut used_tokens);
        }
    }

    // Priority 2: blocks containing detected proper-noun variants.
    let variant_words: Vec<String> = variants
        .iter()
        .take(25)
        .flat_map(|(_, forms)| {
            forms
                .iter()
                .filter_map(|f| f.split_whitespace().next().map(str::to_string))
        })
        .collect();
    if !variant_words.is_empty() {
        for (idx, ctx) in contexts.iter().enumerate() {
            if variant_words
                .iter()
                .any(|w| ctx.translation.contains(w.as_str()))
                && !try_pick(idx, &mut picked, &mut used_tokens)
            {
                break;
            }
        }
    }

    // Priority 3: evenly spaced stride across remaining blocks until budget fills.
    let stride = (contexts.len() / 200).max(1);
    let mut idx = 0usize;
    while idx < contexts.len() {
        if !try_pick(idx, &mut picked, &mut used_tokens) {
            break;
        }
        idx += stride;
    }

    picked.into_iter().collect()
}

fn chunk_block_contexts(
    contexts: &[BlockReviewContext],
    budget_tokens: usize,
) -> Vec<Vec<BlockReviewContext>> {
    let budget = budget_tokens.max(1);
    let mut chunks = Vec::new();
    let mut current = Vec::new();
    let mut current_tokens = 0usize;

    for ctx in contexts {
        let item_tokens = 96
            + estimate_tokens(&ctx.source)
            + estimate_tokens(&ctx.translation)
            + ctx
                .required_markers
                .iter()
                .map(|m| estimate_tokens(m))
                .sum::<usize>();
        if !current.is_empty() && current_tokens.saturating_add(item_tokens) > budget {
            chunks.push(std::mem::take(&mut current));
            current_tokens = 0;
        }
        current.push(ctx.clone());
        current_tokens = current_tokens.saturating_add(item_tokens);
    }
    if !current.is_empty() {
        chunks.push(current);
    }
    chunks
}

fn render_glossary_context(config: &TranslationRunConfig) -> String {
    let mut terms: BTreeMap<String, String> = BTreeMap::new();
    for entry in config.glossary.entries_by_segment.values().flatten() {
        terms
            .entry(entry.source.clone())
            .or_insert_with(|| entry.target.clone());
    }
    let mut lines = Vec::new();
    for (source, target) in terms.into_iter().take(150) {
        if !target.trim().is_empty() {
            lines.push(format!("- {source} => {target}"));
        } else {
            lines.push(format!("- {source} => (keep as written)"));
        }
    }
    if let Some(extra) = config
        .glossary
        .prompt_extra
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        lines.push(format!("Extra guidance: {extra}"));
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("\nActive glossary:\n{}\n", lines.join("\n"))
    }
}

fn render_style_context(config: &TranslationRunConfig) -> String {
    let Some(style) = config.style.as_ref() else {
        return String::new();
    };
    let trimmed = style.rendered_block.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("\nActive style guide:\n{trimmed}\n")
    }
}

fn render_entities_context(config: &TranslationRunConfig) -> String {
    let Some(entities) = config.entities.as_ref() else {
        return String::new();
    };
    let trimmed = entities.rendered_block.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("\nActive named entities:\n{trimmed}\n")
    }
}

fn render_consistency_rules_block(rules: &[ConsistencyRule]) -> String {
    if rules.is_empty() {
        return String::new();
    }
    let mut out = String::from(
        "\nBook-wide consistency sheet (ENFORCE THESE CANONICAL CONVENTIONS across every block):\n",
    );
    for rule in rules {
        let variants = if rule.variants_found.is_empty() {
            String::new()
        } else {
            format!(" [variants seen: {}]", rule.variants_found.join(", "))
        };
        let guidance = if rule.guidance.trim().is_empty() {
            String::new()
        } else {
            format!(" — {}", rule.guidance.trim())
        };
        out.push_str(&format!(
            "- {}: canonical \"{}\" {}{}\n",
            rule.topic.trim(),
            rule.canonical_form.trim(),
            variants,
            guidance
        ));
    }
    out
}

fn compute_consistency_budget(configured: usize, model_context_tokens: Option<u32>) -> usize {
    let base = configured.max(4_000);
    match model_context_tokens {
        Some(ctx) if ctx > 0 => {
            let sixty_pct = ((ctx as usize) * 60) / 100;
            base.min(sixty_pct.max(4_000))
        }
        _ => base,
    }
}

fn clamped_output_cap(
    base_cap: u32,
    prompt_tokens: usize,
    model_context_tokens: Option<u32>,
) -> u32 {
    let Some(ctx) = model_context_tokens else {
        return base_cap.max(MIN_EDITORIAL_OUTPUT_TOKENS);
    };
    let reserved = (prompt_tokens as u64).saturating_add(512);
    let remaining = (ctx as u64).saturating_sub(reserved);
    let capped = (remaining as u32).min(base_cap);
    capped.max(MIN_EDITORIAL_OUTPUT_TOKENS)
}

fn parse_json_response<T: for<'de> Deserialize<'de>>(content: &str) -> Result<T, LlmError> {
    let trimmed = content.trim();
    if let Ok(parsed) = serde_json::from_str::<T>(trimmed) {
        return Ok(parsed);
    }
    let stripped = strip_markdown_json_fence(trimmed);
    serde_json::from_str::<T>(stripped).map_err(LlmError::Json)
}

fn strip_markdown_json_fence(raw: &str) -> &str {
    let trimmed = raw.trim();
    if let Some(rest) = trimmed.strip_prefix("```") {
        let after_lang = rest.find('\n').map(|idx| &rest[idx + 1..]).unwrap_or(rest);
        if let Some(end) = after_lang.rfind("```") {
            return after_lang[..end].trim();
        }
    }
    if let (Some(start), Some(end)) = (trimmed.find('{'), trimmed.rfind('}'))
        && start < end
    {
        return &trimmed[start..=end];
    }
    trimmed
}

fn should_split_on_error(error: &LlmError) -> bool {
    matches!(error, LlmError::Json(_) | LlmError::InvalidResponse(_))
        || is_context_limit_error(error)
}

fn is_context_limit_error(error: &LlmError) -> bool {
    match error {
        LlmError::RequestTooLarge(_) => true,
        LlmError::HttpStatus {
            status: 400 | 413,
            body,
        } => {
            let lower = body.to_ascii_lowercase();
            lower.contains("context")
                || lower.contains("maximum")
                || lower.contains("too long")
                || lower.contains("token")
        }
        _ => false,
    }
}

fn ensure_not_stopped(config: &TranslationRunConfig, stage: &str) -> Result<(), LlmError> {
    if let Some(signal) = config.pause_signal.as_ref()
        && signal.is_stopped()
    {
        return Err(LlmError::Provider(format!(
            "interrupted by user during editorial review ({stage})"
        )));
    }
    Ok(())
}

fn emit_progress(
    cb: &Option<EditorialProgressCallback>,
    stage: &str,
    completed_chunks: usize,
    total_chunks: usize,
    findings_so_far: usize,
) {
    if let Some(cb) = cb {
        cb(EditorialReviewProgress {
            stage: stage.to_string(),
            completed_chunks,
            total_chunks,
            findings_so_far,
        });
    }
}

fn normalize_severity(raw: &str) -> String {
    match raw.trim().to_ascii_lowercase().as_str() {
        "high" | "critical" | "major" | "error" => "high".to_string(),
        "low" | "minor" | "info" => "low".to_string(),
        _ => "medium".to_string(),
    }
}

fn normalize_kind(raw: &str) -> String {
    let cleaned = raw.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    let stripped = cleaned.trim_start_matches("editorial_");
    if stripped.is_empty() {
        "style".to_string()
    } else {
        stripped.to_string()
    }
}

fn clean_optional(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
}

fn severity_rank(severity: &str) -> u8 {
    match severity {
        "high" => 0,
        "medium" => 1,
        _ => 2,
    }
}

fn deduplicate_and_sort_findings(mut raw: Vec<(usize, EditorialFinding)>) -> Vec<EditorialFinding> {
    raw.sort_by(|a, b| {
        a.0.cmp(&b.0)
            .then_with(|| a.1.block_id.0.cmp(&b.1.block_id.0))
            .then_with(|| severity_rank(&a.1.severity).cmp(&severity_rank(&b.1.severity)))
            .then_with(|| {
                b.1.suggested_translation
                    .is_some()
                    .cmp(&a.1.suggested_translation.is_some())
            })
    });

    let mut seen: HashSet<(String, String, String)> = HashSet::new();
    let mut deduped = Vec::with_capacity(raw.len());
    for (_, finding) in raw {
        let key = (
            finding.segment_id.0.clone(),
            finding.block_id.0.clone(),
            finding.kind.clone(),
        );
        if seen.insert(key) {
            deduped.push(finding);
        }
    }
    deduped
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{
        ContextRunConfig, GlossaryRunConfig, ProviderCapabilities, provider::CompletionResponse,
    };
    use bookforge_core::{
        config::TranslationProfile,
        ir::{ProtectedSpan, SectionId},
        scheduler::SchedulerConfig,
        segment::{
            BlockTranslation, SegmentBlock, SegmentConstraints, SegmentContext, SegmentMetadata,
            SegmentSource,
        },
    };
    use std::sync::Mutex;

    fn sample_segment(
        seg_id: &str,
        ordinal: usize,
        chapter: &str,
        block_id: &str,
        source: &str,
        protected: &[&str],
    ) -> Segment {
        Segment {
            id: SegmentId(seg_id.to_string()),
            section_id: SectionId(format!("sec_{ordinal}")),
            ordinal,
            block_ids: vec![BlockId(block_id.to_string())],
            source: SegmentSource {
                text: source.to_string(),
                blocks: vec![SegmentBlock {
                    block_id: BlockId(block_id.to_string()),
                    kind: "p".to_string(),
                    text: source.to_string(),
                    protected_spans: protected
                        .iter()
                        .map(|s| ProtectedSpan {
                            text: (*s).to_string(),
                            kind: bookforge_core::ir::ProtectedSpanKind::Url,
                        })
                        .collect(),
                    text_runs: Vec::new(),
                }],
                token_estimate: estimate_tokens(source),
            },
            context: SegmentContext::default(),
            metadata: SegmentMetadata {
                section_title: Some(chapter.to_string()),
                ..SegmentMetadata::default()
            },
            constraints: SegmentConstraints::default(),
            checksum: format!("sum_{seg_id}"),
        }
    }

    fn sample_translation(
        seg_id: &str,
        ordinal: usize,
        block_id: &str,
        text: &str,
    ) -> SegmentTranslation {
        SegmentTranslation {
            segment_id: SegmentId(seg_id.to_string()),
            ordinal,
            block_ids: vec![BlockId(block_id.to_string())],
            status: SegmentStatus::Succeeded,
            blocks: vec![BlockTranslation {
                block_id: BlockId(block_id.to_string()),
                text: text.to_string(),
            }],
            checksum: format!("sum_{seg_id}"),
            template: "translate_marker_safe".to_string(),
            input_tokens: Some(10),
            input_cached_tokens: Some(0),
            output_tokens: Some(10),
            tokens_estimated: false,
            error: None,
            findings: Vec::new(),
        }
    }

    #[test]
    fn validates_marker_safe_and_rejects_unsafe_suggestions() {
        let source = "Read <m1>Iskra</m1> at https://example.org today.";
        let current = "Leggi <m1>Iskra</m1> su https://example.org oggi.";
        let protected = vec!["https://example.org".to_string()];

        // Valid redline preserves both marker and protected span.
        let (ok, rejected) = validate_suggested_translation(
            Some("Leggete <m1>Iskra</m1> su https://example.org oggi."),
            source,
            current,
            &protected,
            true,
            Some("Chapter I"),
        );
        assert_eq!(
            ok.as_deref(),
            Some("Leggete <m1>Iskra</m1> su https://example.org oggi.")
        );
        assert!(!rejected);

        // Dropping <m1> must be rejected as unsafe.
        let (bad_marker, rejected) = validate_suggested_translation(
            Some("Leggete Iskra su https://example.org oggi."),
            source,
            current,
            &protected,
            true,
            Some("Chapter I"),
        );
        assert!(bad_marker.is_none());
        assert!(rejected);

        // Dropping protected URL must be rejected as unsafe.
        let (bad_span, rejected) = validate_suggested_translation(
            Some("Leggete <m1>Iskra</m1> oggi."),
            source,
            current,
            &protected,
            true,
            Some("Chapter I"),
        );
        assert!(bad_span.is_none());
        assert!(rejected);
    }

    #[test]
    fn book_digest_detects_transliteration_variants_and_quote_mix() {
        let segs = vec![
            sample_segment("seg_0", 0, "Ch 1", "b_1", "Plekhanov wrote.", &[]),
            sample_segment("seg_1", 1, "Ch 2", "b_2", "Plekhanov argued.", &[]),
        ];
        let trans = vec![
            sample_translation("seg_0", 0, "b_1", "«Plekhanov» scrisse qui."),
            sample_translation("seg_1", 1, "b_2", "\"Plechanov\" sostenne qui."),
        ];
        let contexts = collect_block_contexts(&segs, &trans);
        let digest = build_book_digest(&contexts, 50_000);
        assert!(digest.contains("Plekhanov"));
        assert!(digest.contains("Plechanov"));
        assert!(digest.contains("Guillemets («»): 2"));
        assert!(digest.contains("Straight quotes (\"): 2"));
    }

    struct ScriptedEditorialProvider {
        captured_prompts: Arc<Mutex<Vec<(String, String)>>>,
        split_first_audit: Arc<Mutex<bool>>,
    }

    impl LlmProvider for ScriptedEditorialProvider {
        async fn complete(
            &self,
            request: CompletionRequest,
        ) -> Result<CompletionResponse, LlmError> {
            let template = request.metadata.prompt_template.clone().unwrap_or_default();
            self.captured_prompts
                .lock()
                .unwrap()
                .push((template.clone(), request.user.clone()));

            if template == "editorial_consistency" {
                return Ok(CompletionResponse {
                    content: serde_json::json!({
                        "summary": "Solid translation with one transliteration drift.",
                        "consistency_rules": [{
                            "topic": "Plekhanov",
                            "canonical_form": "Plechanov",
                            "variants_found": ["Plekhanov", "Plechanov"],
                            "guidance": "Use Italian transliteration 'Plechanov' consistently."
                        }],
                        "inconsistencies": []
                    })
                    .to_string(),
                    input_tokens: Some(400),
                    input_cached_tokens: Some(50),
                    output_tokens: Some(120),
                    finish_reason: FinishReason::Stop,
                    provider_latency_ms: 10,
                    raw: serde_json::json!({}),
                });
            }

            // Simulate one truncated multi-item audit chunk to exercise recursive splitting.
            let mut split_flag = self.split_first_audit.lock().unwrap();
            if *split_flag && request.metadata.block_ids.len() > 1 {
                *split_flag = false;
                return Ok(CompletionResponse {
                    content: "{ truncated".to_string(),
                    input_tokens: Some(100),
                    input_cached_tokens: Some(0),
                    output_tokens: Some(50),
                    finish_reason: FinishReason::Length,
                    provider_latency_ms: 10,
                    raw: serde_json::json!({}),
                });
            }
            drop(split_flag);

            let items: Vec<serde_json::Value> = request
                .metadata
                .block_ids
                .iter()
                .map(|bid| {
                    if bid == "b_1" {
                        serde_json::json!({
                            "id": "seg_0:b_1",
                            "verdict": "issue",
                            "issues": [{
                                "severity": "high",
                                "kind": "transliteration",
                                "message": "Use canonical Italian transliteration 'Plechanov'.",
                                "source_excerpt": "Plekhanov",
                                "translation_excerpt": "Plekhanov",
                                "suggested_translation": "«Plechanov» <m1>scrisse</m1> qui."
                            }]
                        })
                    } else {
                        serde_json::json!({
                            "id": format!("seg_1:{bid}"),
                            "verdict": "issue",
                            "issues": [{
                                "severity": "medium",
                                "kind": "style",
                                "message": "Broken marker suggestion should be dropped safely.",
                                "suggested_translation": "Missing marker completely!"
                            }]
                        })
                    }
                })
                .collect();

            Ok(CompletionResponse {
                content: serde_json::json!({ "items": items }).to_string(),
                input_tokens: Some(250),
                input_cached_tokens: Some(25),
                output_tokens: Some(80),
                finish_reason: FinishReason::Stop,
                provider_latency_ms: 10,
                raw: serde_json::json!({}),
            })
        }

        fn capabilities(&self) -> ProviderCapabilities {
            ProviderCapabilities {
                supports_json_response_format: true,
                supports_usage_tokens: true,
            }
        }
    }

    #[tokio::test]
    async fn two_pass_editorial_review_injects_consistency_rules_splits_and_validates_redlines() {
        let segs = vec![
            sample_segment(
                "seg_0",
                0,
                "Chapter I",
                "b_1",
                "Plekhanov <m1>wrote</m1> here.",
                &[],
            ),
            sample_segment(
                "seg_1",
                1,
                "Chapter II",
                "b_2",
                "Plechanov <m1>argued</m1> here.",
                &[],
            ),
        ];
        let trans = vec![
            sample_translation("seg_0", 0, "b_1", "«Plekhanov» <m1>scrisse</m1> qui."),
            sample_translation("seg_1", 1, "b_2", "«Plechanov» <m1>sostenne</m1> qui."),
        ];
        let captured = Arc::new(Mutex::new(Vec::new()));
        let provider = ScriptedEditorialProvider {
            captured_prompts: captured.clone(),
            split_first_audit: Arc::new(Mutex::new(true)),
        };
        let config = TranslationRunConfig {
            source_language: Some("English".to_string()),
            target_language: "Italian".to_string(),
            provider: "openrouter".to_string(),
            model: "anthropic/claude-sonnet-4".to_string(),
            prompt_version: "v3".to_string(),
            temperature: 0.1,
            scheduler: SchedulerConfig {
                concurrency: 4,
                max_attempts: 2,
            },
            profile: TranslationProfile::Safe,
            model_context_tokens: Some(200_000),
            max_output_tokens: None,
            batch_max_output_tokens: None,
            compact_prompts: false,
            glossary: GlossaryRunConfig::default(),
            context: ContextRunConfig::default(),
            context_registry: None,
            style: None,
            entities: None,
            pause_signal: None,
            runtime_settings: None,
        };
        let progress_events = Arc::new(Mutex::new(Vec::new()));
        let events_sink = progress_events.clone();
        let report = run_editorial_review(
            provider,
            &segs,
            &trans,
            &config,
            &EditorialReviewConfig::default(),
            Some(Arc::new(move |evt| {
                events_sink.lock().unwrap().push(evt);
            })),
        )
        .await
        .expect("editorial review should succeed");

        assert_eq!(report.consistency_rules.len(), 1);
        assert_eq!(report.consistency_rules[0].canonical_form, "Plechanov");
        assert_eq!(report.findings.len(), 2);
        assert_eq!(report.findings[0].severity, "high");
        assert_eq!(
            report.findings[0].suggested_translation.as_deref(),
            Some("«Plechanov» <m1>scrisse</m1> qui.")
        );
        // Second finding dropped `<m1>` so its unsafe suggestion must be stripped.
        assert!(report.findings[1].suggested_translation.is_none());
        assert!(report.findings[1].suggestion_rejected_unsafe);
        assert_eq!(report.rejected_unsafe_suggestions, 1);

        // Pass 2 prompts must carry the Pass 1 consistency rule.
        let prompts = captured.lock().unwrap();
        let audit_prompts: Vec<&String> = prompts
            .iter()
            .filter(|(t, _)| t == "editorial_audit")
            .map(|(_, p)| p)
            .collect();
        assert!(audit_prompts.len() >= 2);
        assert!(
            audit_prompts
                .iter()
                .all(|p| p.contains("Book-wide consistency sheet") && p.contains("Plechanov"))
        );
        // Default commentary language must be injected consistently into both passes.
        assert!(
            prompts
                .iter()
                .all(|(_, p)| p.contains(r#"Editorial commentary language: "English""#))
        );
        assert!(!progress_events.lock().unwrap().is_empty());
        assert!(report.input_tokens >= 900);
    }

    #[test]
    fn resolve_review_language_defaults_and_resolves_target() {
        assert_eq!(resolve_review_language("", "Italian"), "English");
        assert_eq!(resolve_review_language("default", "Italian"), "English");
        assert_eq!(resolve_review_language("target", "Italian"), "Italian");
        assert_eq!(resolve_review_language("French", "Italian"), "French");
    }
}

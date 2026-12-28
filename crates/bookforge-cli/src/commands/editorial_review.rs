use std::{
    collections::{HashMap, HashSet},
    path::Path,
    sync::Arc,
};

use anyhow::{Context, Result, bail};
use bookforge_core::{
    JobBudgetSnapshot, NullProgressSink, ReasoningMode,
    config::{JsonMode, RetryAfterPolicy},
    segment::SegmentStatus,
    select_glossary_for_segments,
};
use bookforge_llm::{
    AttemptPhase, ConsistencyRule, ContextRunConfig, EditorialProgressCallback,
    EditorialReviewConfig, EntityRunConfig, GlossaryRunConfig, MockProvider,
    OpenAiCompatibleProvider, SegmentTranslation, StyleRunConfig, TranslationRunConfig,
    run_editorial_review,
};
use bookforge_store::{EditorialQaFindingInput, JobStatus, JobStore, SaveEditorialReview};
use clap::{Args, ValueEnum};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use crate::accounting::JobLedgerHandle;

use super::{
    correct::{EditorialBlockEdit, correct_job_blocks_batch},
    translate::{mock_mode, provider_config},
    workflow,
};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, ValueEnum, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AutoFixMode {
    /// Save all redlines for human inspection and 1-click apply in Review (default).
    #[default]
    Off,
    /// Automatically apply all marker-validated high-severity redlines and rebuild the EPUB.
    High,
    /// Automatically apply all marker-validated redlines (high, medium, low) and rebuild the EPUB.
    All,
}

impl AutoFixMode {
    #[cfg(feature = "serve")]
    pub fn parse_str(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "off" | "review" | "review_first" | "suggest" => Some(Self::Off),
            "high" | "auto_high" => Some(Self::High),
            "all" | "auto_all" => Some(Self::All),
            _ => None,
        }
    }
}

#[derive(Debug, Args)]
pub struct EditorialReviewArgs {
    /// Translation job to review.
    pub job_id: String,

    /// Reviewer provider (defaults to the job's saved provider).
    #[arg(long)]
    pub provider: Option<String>,

    /// Reviewer model (defaults to the job's saved model when reusing the same
    /// provider, or the reviewer provider's default model otherwise).
    #[arg(long)]
    pub model: Option<String>,

    /// Custom OpenAI-compatible base URL for the reviewer provider.
    #[arg(long)]
    pub base_url: Option<String>,

    /// Environment variable holding the reviewer provider's API key.
    #[arg(long)]
    pub api_key_env: Option<String>,

    /// Reasoning / thinking mode for the reviewer (`auto`, `off`, `on`, `low`,
    /// `medium`, `high`). Defaults to `auto`.
    #[arg(long, value_enum)]
    pub reasoning: Option<ReasoningMode>,

    /// Whether to apply validated redlines automatically or keep them for
    /// 1-click inspection in Review (`off`, `high`, `all`).
    #[arg(long, value_enum, default_value_t = AutoFixMode::Off)]
    pub auto_fix: AutoFixMode,

    /// Apply previously saved editorial redlines from SQLite without calling
    /// the reviewer LLM (`high` or `all`) and rebuild the output EPUB.
    #[arg(long, value_enum)]
    pub apply_saved: Option<AutoFixMode>,

    /// Skip the Pass 1 whole-book consistency scan and run only per-chunk auditing.
    #[arg(long, default_value_t = false)]
    pub no_consistency_pass: bool,

    /// Language used for all editorial commentary (`summary`, `guidance`, and
    /// finding messages). Defaults to `English`; pass `target` to match the
    /// book's target language.
    #[arg(long, default_value = "English")]
    pub review_language: String,

    /// Maximum concurrent Pass 2 audit requests.
    #[arg(long, default_value_t = 4)]
    pub concurrency: usize,

    /// Target token budget per Pass 2 audit chunk.
    #[arg(long, default_value_t = 6_000)]
    pub batch_tokens: usize,

    /// Print the editorial review summary as JSON.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct EditorialReviewRequest {
    pub job_id: String,
    pub provider: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    /// Optional in-memory credential supplied by the dashboard server; never logged.
    pub bearer_credential: Option<String>,
    pub reasoning: Option<ReasoningMode>,
    pub auto_fix: AutoFixMode,
    pub consistency_pass: bool,
    pub review_language: String,
    pub concurrency: usize,
    pub batch_target_tokens: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct EditorialReviewRunOutcome {
    pub job_id: String,
    pub provider: String,
    pub model: String,
    pub reasoning_mode: String,
    pub summary: Option<String>,
    pub consistency_rules: Vec<ConsistencyRule>,
    pub findings_count: usize,
    pub high_severity_count: usize,
    pub remaining_findings_count: usize,
    pub auto_fixed_blocks: usize,
    pub auto_fixed_segments: usize,
    pub rejected_unsafe_suggestions: usize,
    pub input_tokens: u64,
    pub input_cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
    pub published: bool,
}

pub async fn run(args: EditorialReviewArgs, cancel_token: CancellationToken) -> Result<()> {
    let store_path = std::path::PathBuf::from(".bookforge/jobs.sqlite");
    if let Some(mode) = args.apply_saved {
        return run_apply_saved(&store_path, &args.job_id, mode, args.json).await;
    }
    let request = EditorialReviewRequest {
        job_id: args.job_id,
        provider: args.provider,
        model: args.model,
        base_url: args.base_url,
        api_key_env: args.api_key_env,
        bearer_credential: None,
        reasoning: args.reasoning,
        auto_fix: args.auto_fix,
        consistency_pass: !args.no_consistency_pass,
        review_language: args.review_language,
        concurrency: args.concurrency.max(1),
        batch_target_tokens: args.batch_tokens.max(500),
    };

    let print_progress = !args.json;
    let progress_cb: Option<EditorialProgressCallback> = print_progress.then(|| {
        Arc::new(|evt: bookforge_llm::EditorialReviewProgress| {
            eprintln!(
                "Editorial review [{}]: {}/{} chunks · {} finding(s) so far",
                evt.stage, evt.completed_chunks, evt.total_chunks, evt.findings_so_far
            );
        }) as EditorialProgressCallback
    });

    let outcome = execute_editorial_review(&store_path, request, cancel_token, progress_cb).await?;

    if args.json {
        println!("{}", serde_json::to_string_pretty(&outcome)?);
        return Ok(());
    }

    println!(
        "Editorial review complete for {} ({} / {}, reasoning {})",
        outcome.job_id, outcome.provider, outcome.model, outcome.reasoning_mode
    );
    if let Some(summary) = outcome.summary.as_deref() {
        println!("Summary: {summary}");
    }
    if !outcome.consistency_rules.is_empty() {
        println!("Consistency rules ({}):", outcome.consistency_rules.len());
        for rule in outcome.consistency_rules.iter().take(12) {
            println!("  - {}: {}", rule.topic, rule.canonical_form);
        }
    }
    println!(
        "Findings: {} total ({} high severity), {} remaining for review",
        outcome.findings_count, outcome.high_severity_count, outcome.remaining_findings_count
    );
    if outcome.auto_fixed_blocks > 0 {
        println!(
            "Auto-fixed: {} block(s) across {} segment(s) (published: {})",
            outcome.auto_fixed_blocks, outcome.auto_fixed_segments, outcome.published
        );
    }
    if outcome.rejected_unsafe_suggestions > 0 {
        println!(
            "Note: {} suggested rewrite(s) were discarded because they altered inline markers or protected spans.",
            outcome.rejected_unsafe_suggestions
        );
    }
    let cost_text = outcome
        .cost_usd
        .map(|c| format!("${c:.4}"))
        .unwrap_or_else(|| "n/a".to_string());
    println!(
        "Tokens: {} in ({} cached), {} out · Est. cost: {}",
        outcome.input_tokens, outcome.input_cached_tokens, outcome.output_tokens, cost_text
    );
    Ok(())
}

async fn run_apply_saved(
    store_path: &Path,
    job_id: &str,
    mode: AutoFixMode,
    json_output: bool,
) -> Result<()> {
    if mode == AutoFixMode::Off {
        bail!("--apply-saved requires 'high' or 'all'");
    }
    let store_path_owned = store_path.to_path_buf();
    let job_id_owned = job_id.to_string();
    let result = tokio::task::spawn_blocking(move || -> Result<_> {
        let store = JobStore::open(&store_path_owned)?;
        let stored = store.segment_qa_findings(&job_id_owned)?;
        let mut seen_blocks: HashSet<(String, String)> = HashSet::new();
        let mut edits = Vec::new();
        for finding in stored {
            if !finding.kind.starts_with("editorial_") {
                continue;
            }
            if mode == AutoFixMode::High && finding.severity != "error" {
                continue;
            }
            let (Some(block_id), Some(suggested)) =
                (finding.block_id, finding.suggested_translation)
            else {
                continue;
            };
            if seen_blocks.insert((finding.segment_id.clone(), block_id.clone())) {
                edits.push(EditorialBlockEdit {
                    segment_id: finding.segment_id,
                    block_id,
                    text: suggested,
                    finding_id: Some(finding.id),
                });
            }
        }
        if edits.is_empty() {
            let remaining = store
                .segment_qa_findings(&job_id_owned)?
                .into_iter()
                .filter(|f| f.kind.starts_with("editorial_"))
                .count();
            return Ok((0usize, 0usize, false, remaining));
        }
        let batch = correct_job_blocks_batch(&store, &job_id_owned, &edits)?;
        let remaining = store
            .segment_qa_findings(&job_id_owned)?
            .into_iter()
            .filter(|f| f.kind.starts_with("editorial_"))
            .count();
        Ok((
            batch.applied_blocks,
            batch.updated_segments,
            batch.published,
            remaining,
        ))
    })
    .await??;

    let (applied_blocks, updated_segments, published, remaining_findings) = result;
    if json_output {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "job_id": job_id,
                "applied_blocks": applied_blocks,
                "updated_segments": updated_segments,
                "published": published,
                "remaining_findings_count": remaining_findings,
            }))?
        );
        return Ok(());
    }
    if applied_blocks == 0 {
        println!(
            "No matching saved editorial redlines to apply for {job_id} ({remaining_findings} finding(s) remaining)."
        );
    } else {
        println!(
            "Applied {applied_blocks} saved editorial redline(s) across {updated_segments} segment(s) for {job_id} (published: {published}, {remaining_findings} finding(s) remaining)."
        );
    }
    Ok(())
}

pub(crate) async fn execute_editorial_review(
    store_path: &Path,
    request: EditorialReviewRequest,
    cancel_token: CancellationToken,
    progress: Option<EditorialProgressCallback>,
) -> Result<EditorialReviewRunOutcome> {
    let store_path_owned = store_path.to_path_buf();
    let job_id = request.job_id.clone();

    // Step 1: Load verified job snapshot, book, segments, translations, and context.
    let loaded = tokio::task::spawn_blocking(move || -> Result<_> {
        let store = JobStore::open(&store_path_owned)?;
        let preflight = workflow::preflight_saved_job_readonly(&store, &job_id)?;
        match preflight.job.job_status() {
            JobStatus::Running | JobStatus::Paused => {
                bail!(
                    "job '{}' is {}; wait for it to finish or stop it before running editorial review",
                    job_id,
                    preflight.job.status
                );
            }
            _ => {}
        }
        let stored_translations = store.load_terminal_segment_translations(&job_id)?;
        if stored_translations.is_empty() {
            bail!("job '{}' has no translated segments to review yet", job_id);
        }
        let glossary_terms = if preflight.snapshot.glossary_fingerprint.is_empty() {
            store.load_active_glossary_terms(
                preflight.job.source_lang.as_deref().unwrap_or("auto"),
                &preflight.job.target_lang,
                preflight.job.book_id.as_deref(),
                preflight.job.series_id.as_deref(),
            )?
        } else {
            preflight.snapshot.glossary_terms.clone()
        };
        let prior_ledger = store.job_attempt_ledger_summary(&job_id)?;
        Ok((preflight, stored_translations, glossary_terms, prior_ledger))
    })
    .await??;

    let (preflight, stored_translations, glossary_terms, prior_ledger) = loaded;
    let job = &preflight.job;
    let snapshot = &preflight.snapshot;
    let segments = &preflight.segments;
    let book = &preflight.book;

    let translations: Vec<SegmentTranslation> = stored_translations
        .into_iter()
        .map(|st| SegmentTranslation {
            segment_id: bookforge_core::segment::SegmentId(st.segment_id),
            ordinal: st.ordinal,
            block_ids: st.blocks.iter().map(|b| b.block_id.clone()).collect(),
            blocks: st.blocks,
            checksum: String::new(),
            status: match st.status.as_str() {
                "skipped_cached" => SegmentStatus::SkippedCached,
                "needs_review" => SegmentStatus::NeedsReview,
                _ => SegmentStatus::Succeeded,
            },
            template: String::new(),
            error: st.error,
            input_tokens: None,
            input_cached_tokens: None,
            output_tokens: None,
            tokens_estimated: false,
            findings: Vec::new(),
        })
        .collect();

    let provider_name = request
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&job.provider)
        .to_string();
    let requested_model = request
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            if provider_name == job.provider {
                Some(job.model.clone())
            } else {
                None
            }
        });
    let reasoning_mode = request.reasoning.unwrap_or(ReasoningMode::Auto);
    let base_url = request
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if provider_name == job.provider {
                job.base_url.as_deref()
            } else {
                None
            }
        });
    let api_key_env = request
        .api_key_env
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            if provider_name == job.provider {
                job.api_key_env.as_deref()
            } else {
                None
            }
        });

    let ledger = JobLedgerHandle::new_with_budget(
        store_path.to_path_buf(),
        job.id.clone(),
        JobBudgetSnapshot::default(),
        &prior_ledger,
        None,
        Arc::new(NullProgressSink),
    );
    let observer = ledger.observer(AttemptPhase::DoubleCheck);

    let selection =
        select_glossary_for_segments(segments, &glossary_terms, snapshot.glossary_budget_tokens);
    let glossary_run_config = GlossaryRunConfig {
        format: snapshot.glossary_format,
        entries_by_segment: selection.entries_by_segment,
        prompt_extra: snapshot.prompt_extra.clone(),
        guidance_by_segment: HashMap::new(),
    };
    let style_run_config =
        (!snapshot.style_rendered_block.trim().is_empty()).then(|| StyleRunConfig {
            rendered_block: snapshot.style_rendered_block.clone(),
            fingerprint: snapshot.style_fingerprint.clone(),
        });
    let entities_run_config =
        (!snapshot.entities_rendered_block.trim().is_empty()).then(|| EntityRunConfig {
            rendered_block: snapshot.entities_rendered_block.clone(),
            fingerprint: snapshot.entities_fingerprint.clone(),
        });

    let review_config = EditorialReviewConfig {
        consistency_pass: request.consistency_pass,
        audit_pass: true,
        batch_target_tokens: request.batch_target_tokens.max(500),
        concurrency: request.concurrency.max(1),
        max_output_tokens: None,
        consistency_budget_tokens: 80_000,
        book_title: book.metadata.title.clone(),
        review_language: request.review_language.clone(),
    };

    let (resolved_model, report) = if provider_name == "mock" {
        let model = requested_model.unwrap_or_else(|| "mock-identity".to_string());
        let run_cfg = build_review_run_config(
            snapshot,
            &provider_name,
            &model,
            glossary_run_config,
            style_run_config,
            entities_run_config,
        );
        let provider = MockProvider::new(mock_mode(&model), &snapshot.target_language)
            .with_attempt_observer(observer)
            .with_cancel(cancel_token.clone());
        let report = run_editorial_review(
            provider,
            segments,
            &translations,
            &run_cfg,
            &review_config,
            progress,
        )
        .await
        .map_err(|err| anyhow::anyhow!("editorial review failed: {err}"))?;
        (model, report)
    } else {
        let settings = snapshot.settings.to_settings();
        let cfg = provider_config(
            &provider_name,
            requested_model.as_deref(),
            base_url,
            api_key_env,
            settings.provider.timeout_seconds.max(180),
            settings.provider.provider_max_attempts.max(2),
            reasoning_mode,
            RetryAfterPolicy::JitteredExponential,
            settings.provider.max_backoff_seconds.max(30),
            settings.provider.max_idle_per_host.max(8),
            JsonMode::Auto,
        )?;
        let model = cfg.model.clone();
        let run_cfg = build_review_run_config(
            snapshot,
            &provider_name,
            &model,
            glossary_run_config,
            style_run_config,
            entities_run_config,
        );
        let provider = OpenAiCompatibleProvider::new_with_cancel(cfg, cancel_token.clone())
            .map_err(|err| anyhow::anyhow!("{err}"))?
            .with_attempt_observer(observer)
            .with_bearer_credential(request.bearer_credential);
        let report = run_editorial_review(
            provider,
            segments,
            &translations,
            &run_cfg,
            &review_config,
            progress,
        )
        .await
        .map_err(|err| anyhow::anyhow!("editorial review failed: {err}"))?;
        (model, report)
    };

    let cost_usd = crate::cost::estimate_cost_usd_with_cached(
        &provider_name,
        &resolved_model,
        report.input_tokens,
        report.input_cached_tokens,
        report.output_tokens,
    );

    let findings_count = report.findings.len();
    let high_severity_count = report
        .findings
        .iter()
        .filter(|f| f.severity.eq_ignore_ascii_case("high"))
        .count();
    let consistency_rules_json = serde_json::to_string(&report.consistency_rules)
        .context("failed to serialize consistency rules")?;

    // Persist findings and editorial summary, and optionally auto-fix in a single EPUB rebuild.
    let store_path_persist = store_path.to_path_buf();
    let job_id_persist = job.id.clone();
    let provider_persist = provider_name.clone();
    let model_persist = resolved_model.clone();
    let reasoning_str = reasoning_mode.as_str().to_string();
    let summary_clone = report.summary.clone();
    let findings_for_db = report.findings.clone();
    let auto_fix = request.auto_fix;
    let input_tokens = report.input_tokens;
    let input_cached_tokens = report.input_cached_tokens;
    let output_tokens = report.output_tokens;

    let (auto_fixed_blocks, auto_fixed_segments, published, remaining_findings_count) =
        tokio::task::spawn_blocking(move || -> Result<(usize, usize, bool, usize)> {
            let store = JobStore::open(&store_path_persist)?;
            let inputs: Vec<EditorialQaFindingInput<'_>> = findings_for_db
                .iter()
                .map(|f| EditorialQaFindingInput {
                    segment_id: &f.segment_id.0,
                    block_id: Some(&f.block_id.0),
                    kind: &f.kind,
                    severity: &f.severity,
                    message: &f.message,
                    source_excerpt: f.source_excerpt.as_deref(),
                    translation_excerpt: f.translation_excerpt.as_deref(),
                    suggested_translation: f.suggested_translation.as_deref(),
                    reviewer_model: Some(&model_persist),
                })
                .collect();
            store.replace_editorial_findings(&job_id_persist, &inputs)?;

            let mut auto_fixed_blocks = 0usize;
            let mut auto_fixed_segments = 0usize;
            let mut published = false;

            if auto_fix != AutoFixMode::Off {
                let stored = store.segment_qa_findings(&job_id_persist)?;
                let mut seen_blocks: HashSet<(String, String)> = HashSet::new();
                let mut edits = Vec::new();
                for finding in stored {
                    if !finding.kind.starts_with("editorial_") {
                        continue;
                    }
                    if auto_fix == AutoFixMode::High && finding.severity != "error" {
                        continue;
                    }
                    let (Some(block_id), Some(suggested)) =
                        (finding.block_id, finding.suggested_translation)
                    else {
                        continue;
                    };
                    if seen_blocks.insert((finding.segment_id.clone(), block_id.clone())) {
                        edits.push(EditorialBlockEdit {
                            segment_id: finding.segment_id,
                            block_id,
                            text: suggested,
                            finding_id: Some(finding.id),
                        });
                    }
                }
                if !edits.is_empty() {
                    let batch_outcome = correct_job_blocks_batch(&store, &job_id_persist, &edits)?;
                    auto_fixed_blocks = batch_outcome.applied_blocks;
                    auto_fixed_segments = batch_outcome.updated_segments;
                    published = batch_outcome.published;
                }
            }

            let remaining = store
                .segment_qa_findings(&job_id_persist)?
                .into_iter()
                .filter(|f| f.kind.starts_with("editorial_"))
                .count();

            store.save_editorial_review(SaveEditorialReview {
                job_id: &job_id_persist,
                provider: &provider_persist,
                model: &model_persist,
                reasoning_mode: Some(&reasoning_str),
                consistency_rules_json: &consistency_rules_json,
                summary: summary_clone.as_deref(),
                findings_count,
                high_severity_count,
                auto_fixed_count: auto_fixed_blocks,
                input_tokens,
                input_cached_tokens,
                output_tokens,
                cost_estimate: cost_usd,
            })?;

            Ok((auto_fixed_blocks, auto_fixed_segments, published, remaining))
        })
        .await??;

    Ok(EditorialReviewRunOutcome {
        job_id: job.id.clone(),
        provider: provider_name,
        model: resolved_model,
        reasoning_mode: reasoning_mode.as_str().to_string(),
        summary: report.summary,
        consistency_rules: report.consistency_rules,
        findings_count,
        high_severity_count,
        remaining_findings_count,
        auto_fixed_blocks,
        auto_fixed_segments,
        rejected_unsafe_suggestions: report.rejected_unsafe_suggestions,
        input_tokens: report.input_tokens,
        input_cached_tokens: report.input_cached_tokens,
        output_tokens: report.output_tokens,
        cost_usd,
        published,
    })
}

fn build_review_run_config(
    snapshot: &bookforge_core::RunConfigSnapshot,
    provider: &str,
    model: &str,
    glossary: GlossaryRunConfig,
    style: Option<StyleRunConfig>,
    entities: Option<EntityRunConfig>,
) -> TranslationRunConfig {
    let settings = snapshot.settings.to_settings();
    let model_context_tokens = if provider == snapshot.provider && model == snapshot.model {
        settings.provider.model_context_tokens
    } else {
        None
    };
    TranslationRunConfig {
        source_language: snapshot.source_language.clone(),
        target_language: snapshot.target_language.clone(),
        provider: provider.to_string(),
        model: model.to_string(),
        prompt_version: snapshot.prompt_version.clone(),
        temperature: 0.1,
        scheduler: settings.scheduler,
        profile: settings.profile,
        model_context_tokens,
        max_output_tokens: None,
        batch_max_output_tokens: None,
        compact_prompts: false,
        glossary,
        context: ContextRunConfig::default(),
        context_registry: None,
        style,
        entities,
        pause_signal: None,
        runtime_settings: None,
    }
}

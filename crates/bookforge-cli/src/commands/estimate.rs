use anyhow::Result;
use bookforge_core::config::{
    ContextScope, DoubleCheckMode, ProviderPreset, ReasoningMode, SegmentationConfig,
    TranslationProfile,
};
use bookforge_core::entity::{merge_scope_entities, render_entity_agreement_block};
use bookforge_core::glossary::{GlossaryFormat, merge_scope_terms, select_glossary_for_segments};
use bookforge_core::providers::default_model_id;
use bookforge_core::segment::{SEGMENT_UNIT_NAME, build_segments};
use bookforge_core::style::{merge_style_sheets, render_style_block};
use bookforge_epub::read_epub;
use bookforge_llm::{
    ContextRunConfig, EngineRuntimeSettings, EntityRunConfig, GlossaryRunConfig, StyleRunConfig,
    TranslationRunConfig, estimate_rendered_primary_requests,
};
use clap::Args;
use std::path::{Path, PathBuf};

use crate::{
    LanguageArgs, ProviderArgs, QaMode,
    cost::{estimate_cost_usd_with_pricing, load_pricing},
};

#[derive(Debug, Args)]
#[command(
    after_help = "Environment:\n  BOOKFORGE_PRICING_PATH  Override the bundled provider pricing table with a JSON file."
)]
pub struct EstimateArgs {
    pub input: PathBuf,

    #[command(flatten)]
    pub language: LanguageArgs,

    #[command(flatten)]
    pub provider: ProviderArgs,

    /// Translation profile whose segmentation, batching, and prompts should be estimated.
    #[arg(long, value_enum, default_value_t = TranslationProfile::V1Fast)]
    pub profile: TranslationProfile,

    /// Provider preset whose endpoint defaults and runtime batch/timeout limits should be modeled.
    #[arg(long, value_enum)]
    pub provider_preset: Option<ProviderPreset>,

    /// Override the profile's maximum scheduler-segment size.
    #[arg(long)]
    pub max_segment_tokens: Option<usize>,

    /// Override the profile's adjacent-segment context size.
    #[arg(long)]
    pub context_tokens: Option<usize>,

    /// Sliding context window (number of prior segments injected into prompts; 0 disables).
    #[arg(long, default_value_t = 3)]
    pub context_window: usize,

    /// Hard token cap on the sliding-context block.
    #[arg(long, default_value_t = 1200)]
    pub context_budget_tokens: usize,

    /// Scope of the sliding context (`chapter` or `book`).
    #[arg(long, value_enum, default_value_t = ContextScope::Chapter)]
    pub context_scope: ContextScope,

    /// Override compact prompt templates (`--compact-prompts=true|false`).
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub compact_prompts: Option<bool>,

    /// Glossary TOML file(s) to include in rendered prompt sizing (read-only).
    #[arg(long = "glossary")]
    pub glossary: Vec<PathBuf>,

    #[arg(long, default_value_t = 800)]
    pub glossary_budget_tokens: usize,

    #[arg(long, value_enum, default_value_t = GlossaryFormat::Json)]
    pub glossary_format: GlossaryFormat,

    /// Style sheet TOML file(s) to include in rendered prompt sizing (read-only).
    #[arg(long = "style")]
    pub style: Vec<PathBuf>,

    /// Entity agreement TOML file(s) to include in rendered prompt sizing (read-only).
    #[arg(long = "entities")]
    pub entities: Vec<PathBuf>,

    /// Optional book ID whose saved Knowledge Base / Book Bible entries should
    /// be included in rendered prompt sizing (read-only).
    #[arg(long)]
    pub book_id: Option<String>,

    /// Control model reasoning / thinking mode (`auto`, `off`, `on`, `low`,
    /// `medium`, `high`). Scales estimated output tokens when reasoning is
    /// active so quotes reflect hidden chain-of-thought billing.
    #[arg(long, value_enum)]
    pub reasoning: Option<ReasoningMode>,

    /// Equivalent to `--reasoning off` (kept for parity with `translate`).
    #[arg(long, default_value_t = false, conflicts_with = "reasoning")]
    pub no_thinking: bool,

    /// QA review reasoning / thinking mode (defaults to `off`).
    #[arg(long, value_enum)]
    pub qa_reasoning: Option<ReasoningMode>,

    /// Override the bundled JSON pricing catalog. BOOKFORGE_PRICING_PATH is
    /// used when this flag is omitted.
    #[arg(long)]
    pub pricing: Option<PathBuf>,

    /// Append an approximate pass-cost breakdown (QA review, double-check,
    /// repair re-runs) beneath the primary estimate and print a real
    /// estimated total (primary + pass surcharges). Breakdown values are
    /// planning heuristics, never metered spend.
    #[arg(long)]
    pub pass_costs: bool,

    /// QA review mode to model (`off`, `suspicious`, or `all`). When omitted
    /// with `--pass-costs`, models a full QA pass for backward compatibility.
    #[arg(long, value_enum)]
    pub qa: Option<QaMode>,

    /// Double-check mode to model in pass-cost estimates.
    #[arg(long, value_enum)]
    pub double_check: Option<DoubleCheckMode>,

    /// Double-check audit passes modeled in --pass-costs, overriding the
    /// count derived from the profile's double-check mode (Off resolves to 0).
    #[arg(long)]
    pub double_check_passes: Option<u32>,

    /// Fraction of segments assumed to require batch repair re-runs in
    /// --pass-costs. No measured failure rate exists yet; 0.05 is a
    /// conservative planning placeholder to calibrate per corpus/model.
    #[arg(long)]
    pub repair_share: Option<f64>,
}

/// Complete run-parameter bundle shared by `bookforge estimate` and the web
/// dashboard's `/api/estimate` so quotes reflect the exact profile, prompt
/// rendering, context, glossary, and review settings of the intended run.
#[derive(Debug, Clone)]
pub(crate) struct EstimateOptions<'a> {
    pub(crate) source_language: Option<&'a str>,
    pub(crate) target_language: &'a str,
    pub(crate) provider: &'a str,
    pub(crate) model: Option<&'a str>,
    pub(crate) pricing_path: Option<&'a Path>,
    pub(crate) profile: TranslationProfile,
    pub(crate) provider_preset: Option<ProviderPreset>,
    pub(crate) timeout_seconds: Option<u64>,
    pub(crate) max_segment_tokens: Option<usize>,
    pub(crate) context_tokens: Option<usize>,
    pub(crate) context_window: usize,
    pub(crate) context_budget_tokens: usize,
    pub(crate) context_scope: ContextScope,
    pub(crate) compact_prompts: Option<bool>,
    pub(crate) reasoning_mode: Option<ReasoningMode>,
    pub(crate) qa_reasoning_mode: Option<ReasoningMode>,
    pub(crate) qa: Option<QaMode>,
    pub(crate) double_check: Option<DoubleCheckMode>,
    pub(crate) glossary: &'a [PathBuf],
    pub(crate) glossary_budget_tokens: usize,
    pub(crate) glossary_format: GlossaryFormat,
    pub(crate) style: &'a [PathBuf],
    pub(crate) entities: &'a [PathBuf],
    pub(crate) book_id: Option<&'a str>,
    pub(crate) store_path: Option<&'a Path>,
}

/// Token and cost estimate for translating an EPUB. Factored out of [`run`] so
/// both `bookforge estimate` and the web dashboard's `/api/estimate` share one
/// implementation (read EPUB → segment → render planned prompts → price).
#[derive(Debug, Clone)]
pub(crate) struct EstimateResult {
    pub(crate) segments: usize,
    pub(crate) primary_requests: usize,
    /// Raw source-prose token estimate across segments (before prompt overhead).
    pub(crate) source_tokens: u64,
    /// Rendered prompt overhead (`input_tokens - source_tokens`): system prompt,
    /// JSON item wrappers, sliding context, glossary, style, and entity blocks.
    pub(crate) prompt_overhead_tokens: u64,
    /// Rendered input tokens (system + user) across planned primary requests.
    pub(crate) input_tokens: u64,
    /// Central estimated output tokens (prose + reasoning overhead + envelope).
    pub(crate) output_tokens: u64,
    /// Un-multiplied prose + envelope output tokens (used for non-reasoning QA).
    pub(crate) prose_output_tokens: u64,
    pub(crate) output_tokens_low: u64,
    pub(crate) output_tokens_high: u64,
    pub(crate) reasoning_mode: ReasoningMode,
    pub(crate) reasoning_output_multiplier: f64,
    pub(crate) qa_reasoning_mode: ReasoningMode,
    pub(crate) qa_reasoning_output_multiplier: f64,
    pub(crate) model: String,
    pub(crate) cost_usd: Option<f64>,
    pub(crate) cost_low_usd: Option<f64>,
    pub(crate) cost_high_usd: Option<f64>,
    pub(crate) pricing_label: String,
    pub(crate) pricing_updated_at: String,
    pub(crate) profile: TranslationProfile,
    pub(crate) compact_prompts: bool,
    pub(crate) context_window: usize,
    pub(crate) qa_mode: Option<QaMode>,
    pub(crate) double_check_mode: DoubleCheckMode,
    max_segment_tokens: usize,
    context_tokens: usize,
}

/// Output expansion range multipliers around the central output estimate.
const OUTPUT_EXPANSION_LOW: f64 = 0.90;
const OUTPUT_EXPANSION_HIGH: f64 = 1.35;

/// Planning multipliers modeling total billable output tokens (prose + hidden
/// chain-of-thought reasoning tokens) relative to plain prose output.
const REASONING_OUTPUT_MULTIPLIER_LOW: f64 = 2.0;
const REASONING_OUTPUT_MULTIPLIER_DEFAULT: f64 = 3.0;
const REASONING_OUTPUT_MULTIPLIER_HIGH: f64 = 4.5;

pub(crate) fn reasoning_output_multiplier(provider: &str, model: &str, mode: ReasoningMode) -> f64 {
    if provider == "mock" {
        return 1.0;
    }
    if bookforge_llm::model_is_dedicated_reasoner_id(model) {
        return match mode {
            ReasoningMode::Low => REASONING_OUTPUT_MULTIPLIER_LOW,
            ReasoningMode::High => REASONING_OUTPUT_MULTIPLIER_HIGH,
            _ => REASONING_OUTPUT_MULTIPLIER_DEFAULT,
        };
    }
    match mode {
        ReasoningMode::Off => 1.0,
        ReasoningMode::Auto => {
            if bookforge_llm::model_ships_with_thinking(model) {
                REASONING_OUTPUT_MULTIPLIER_DEFAULT
            } else {
                1.0
            }
        }
        ReasoningMode::Low => REASONING_OUTPUT_MULTIPLIER_LOW,
        ReasoningMode::On | ReasoningMode::Medium => REASONING_OUTPUT_MULTIPLIER_DEFAULT,
        ReasoningMode::High => REASONING_OUTPUT_MULTIPLIER_HIGH,
    }
}

/// Estimate an EPUB from the exact resolved run options.
pub(crate) fn estimate_epub_with_options(
    input: &Path,
    options: &EstimateOptions<'_>,
) -> Result<EstimateResult> {
    let book = read_epub(input)?;
    let mut settings = options.profile.resolve();
    if let Some(preset) = options.provider_preset.and_then(|preset| preset.resolve()) {
        settings.apply_provider_preset_runtime(preset.runtime);
    }
    if let Some(timeout_seconds) = options.timeout_seconds {
        settings.provider.timeout_seconds = timeout_seconds;
    }
    if let Some(mode) = options.reasoning_mode {
        settings.provider.reasoning_mode = mode;
    }
    settings.qa.reasoning_mode = options.qa_reasoning_mode;
    settings.segmentation = resolve_estimate_segmentation(
        options.profile,
        options.target_language,
        options.max_segment_tokens,
        options.context_tokens,
    );
    if let Some(compact) = options.compact_prompts {
        settings.compact_prompts = compact;
    }
    if let Some(dc) = options.double_check {
        settings.double_check.mode = dc;
    }

    let sizing = bookforge_core::style::built_in_sizing_policy_for_target(options.target_language);
    let segments = build_segments(&book, &settings.segmentation)?;
    let model = options
        .model
        .map(str::to_string)
        .unwrap_or_else(|| default_model_id(options.provider).to_string());

    let readonly_store = options
        .book_id
        .filter(|id| !id.trim().is_empty())
        .and_then(|_| {
            let db_path = options
                .store_path
                .unwrap_or_else(|| Path::new(".bookforge/jobs.sqlite"));
            db_path
                .is_file()
                .then(|| bookforge_store::JobStore::open_read_only(db_path).ok())
                .flatten()
        });

    let glossary_run_config = load_readonly_glossary(
        options.glossary,
        readonly_store.as_ref(),
        options.book_id,
        options.source_language,
        options.target_language,
        options.glossary_format,
        options.glossary_budget_tokens,
        &segments,
    )?;
    let style_run_config = load_readonly_style(
        options.style,
        readonly_store.as_ref(),
        options.book_id,
        options.target_language,
    )?;
    let entity_run_config = load_readonly_entities(
        options.entities,
        readonly_store.as_ref(),
        options.book_id,
        options.source_language,
        options.target_language,
    )?;

    let (_runtime_tx, runtime_rx) =
        tokio::sync::watch::channel(EngineRuntimeSettings::from_resolved(0, &settings));
    let run_config = TranslationRunConfig {
        source_language: options.source_language.map(str::to_string),
        target_language: options.target_language.to_string(),
        provider: options.provider.to_string(),
        model: model.clone(),
        prompt_version: if settings.batch.enabled {
            bookforge_core::PromptVersion::BatchV5.as_str().to_string()
        } else {
            bookforge_core::PromptVersion::V3.as_str().to_string()
        },
        temperature: 0.2,
        scheduler: settings.scheduler.clone(),
        profile: settings.profile,
        model_context_tokens: settings.provider.model_context_tokens,
        max_output_tokens: settings.provider.max_output_tokens,
        batch_max_output_tokens: settings.provider.batch_max_output_tokens,
        compact_prompts: settings.compact_prompts,
        glossary: glossary_run_config,
        context: ContextRunConfig {
            window: options.context_window,
            budget_tokens: options.context_budget_tokens,
            scope: options.context_scope,
            strict: false,
        },
        context_registry: None,
        style: style_run_config,
        entities: entity_run_config,
        pause_signal: None,
        runtime_settings: Some(runtime_rx),
    };

    let rendered = estimate_rendered_primary_requests(&segments, &run_config, &settings.batch);
    let source_tokens = rendered.source_tokens;
    let input_tokens = rendered.total_input_tokens;
    let prompt_overhead_tokens = input_tokens.saturating_sub(source_tokens);

    let reasoning_mode = settings.provider.reasoning_mode;
    let primary_reasoning_multiplier =
        reasoning_output_multiplier(options.provider, &model, reasoning_mode);
    let qa_reasoning_mode = settings.qa.effective_reasoning_mode();
    let qa_reasoning_output_multiplier =
        reasoning_output_multiplier(options.provider, &model, qa_reasoning_mode);

    let raw_prose_output = sizing.map_or_else(
        || (source_tokens as f64 * 1.15).ceil() as u64,
        |policy| source_tokens.saturating_mul(policy.output_token_multiplier as u64),
    );
    let prose_output_tokens = raw_prose_output.saturating_add(rendered.output_envelope_tokens);
    let reasoning_scaled_prose =
        ((raw_prose_output as f64) * primary_reasoning_multiplier).ceil() as u64;
    let output_tokens = reasoning_scaled_prose.saturating_add(rendered.output_envelope_tokens);
    let output_tokens_low = ((reasoning_scaled_prose as f64) * OUTPUT_EXPANSION_LOW).floor() as u64
        + rendered.output_envelope_tokens;
    let output_tokens_high = ((reasoning_scaled_prose as f64) * OUTPUT_EXPANSION_HIGH).ceil()
        as u64
        + rendered.output_envelope_tokens;

    let pricing = load_pricing(options.pricing_path)?;
    let cost_usd = estimate_cost_usd_with_pricing(
        &pricing,
        options.provider,
        &model,
        input_tokens,
        0,
        output_tokens,
    );
    let cost_low_usd = estimate_cost_usd_with_pricing(
        &pricing,
        options.provider,
        &model,
        input_tokens,
        0,
        output_tokens_low,
    );
    let cost_high_usd = estimate_cost_usd_with_pricing(
        &pricing,
        options.provider,
        &model,
        input_tokens,
        0,
        output_tokens_high,
    );

    Ok(EstimateResult {
        segments: segments.len(),
        primary_requests: rendered.primary_requests,
        source_tokens,
        prompt_overhead_tokens,
        input_tokens,
        output_tokens,
        prose_output_tokens,
        output_tokens_low,
        output_tokens_high,
        reasoning_mode,
        reasoning_output_multiplier: primary_reasoning_multiplier,
        qa_reasoning_mode,
        qa_reasoning_output_multiplier,
        model,
        cost_usd,
        cost_low_usd,
        cost_high_usd,
        pricing_label: pricing.source_label(),
        pricing_updated_at: pricing.updated_at().to_string(),
        profile: options.profile,
        compact_prompts: settings.compact_prompts,
        context_window: options.context_window,
        qa_mode: options.qa,
        double_check_mode: settings.double_check.mode,
        max_segment_tokens: settings.segmentation.max_segment_tokens,
        context_tokens: settings.segmentation.context_tokens,
    })
}

#[allow(clippy::too_many_arguments)]
fn load_readonly_glossary(
    files: &[PathBuf],
    store: Option<&bookforge_store::JobStore>,
    book_id: Option<&str>,
    source_language: Option<&str>,
    target_language: &str,
    format: GlossaryFormat,
    budget_tokens: usize,
    segments: &[bookforge_core::segment::Segment],
) -> Result<GlossaryRunConfig> {
    let mut terms = Vec::new();
    if let (Some(store), Some(book_id)) = (store, book_id) {
        if let Some(src) = source_language {
            terms.extend(
                store
                    .load_active_glossary_terms(src, target_language, Some(book_id), None)
                    .unwrap_or_default(),
            );
            if !src.eq_ignore_ascii_case("auto") {
                terms.extend(
                    store
                        .load_active_glossary_terms("auto", target_language, Some(book_id), None)
                        .unwrap_or_default()
                        .into_iter()
                        .filter(|t| t.scope_kind == bookforge_core::GlossaryScopeKind::Book),
                );
            }
        } else {
            terms.extend(
                store
                    .load_active_glossary_terms_for_target(target_language, Some(book_id), None)
                    .unwrap_or_default(),
            );
        }
    }
    for path in files {
        terms.extend(crate::commands::glossary::read_glossary_file(path)?);
    }
    if terms.is_empty() {
        return Ok(GlossaryRunConfig {
            format,
            ..GlossaryRunConfig::default()
        });
    }
    let active: Vec<_> = terms
        .into_iter()
        .filter(|term| {
            term.active()
                && term.target_language.eq_ignore_ascii_case(target_language)
                && source_language.is_none_or(|src| {
                    term.source_language.eq_ignore_ascii_case(src)
                        || term.source_language.eq_ignore_ascii_case("auto")
                })
        })
        .collect();
    let merged = merge_scope_terms(&active);
    let selected = select_glossary_for_segments(segments, &merged, budget_tokens);
    Ok(GlossaryRunConfig {
        format,
        entries_by_segment: selected.entries_by_segment,
        prompt_extra: None,
        guidance_by_segment: std::collections::HashMap::new(),
    })
}

fn load_readonly_style(
    files: &[PathBuf],
    store: Option<&bookforge_store::JobStore>,
    book_id: Option<&str>,
    target_language: &str,
) -> Result<Option<StyleRunConfig>> {
    let mut sheets = Vec::new();
    if let (Some(store), Some(book_id)) = (store, book_id) {
        for stored in store
            .load_active_style_sheets(target_language, Some(book_id), None)
            .unwrap_or_default()
        {
            if let Ok(sheet) = crate::commands::style::parse_style_toml(&stored.content_toml) {
                sheets.push(sheet);
            }
        }
    }
    for path in files {
        let sheet = crate::commands::style::read_style_file(path)?;
        if sheet.target_language.eq_ignore_ascii_case(target_language) {
            sheets.push(sheet);
        }
    }
    let Some(merged) = merge_style_sheets(&sheets) else {
        return Ok(None);
    };
    let rendered_block = render_style_block(Some(&merged));
    if rendered_block.is_empty() {
        return Ok(None);
    }
    Ok(Some(StyleRunConfig {
        rendered_block,
        fingerprint: String::new(),
    }))
}

fn load_readonly_entities(
    files: &[PathBuf],
    store: Option<&bookforge_store::JobStore>,
    book_id: Option<&str>,
    source_language: Option<&str>,
    target_language: &str,
) -> Result<Option<EntityRunConfig>> {
    let mut entities = Vec::new();
    if let (Some(store), Some(book_id)) = (store, book_id) {
        let eff_src = source_language.unwrap_or("auto");
        let mut stored = store
            .load_active_entities(eff_src, target_language, Some(book_id), None)
            .unwrap_or_default();
        if !eff_src.eq_ignore_ascii_case("auto") {
            stored.extend(
                store
                    .load_active_entities("auto", target_language, Some(book_id), None)
                    .unwrap_or_default()
                    .into_iter()
                    .filter(|e| e.scope_kind == bookforge_core::GlossaryScopeKind::Book),
            );
        }
        for r in stored {
            entities.push(bookforge_core::entity::Entity {
                id: Some(r.id),
                scope_kind: r.scope_kind,
                scope_id: r.scope_id,
                source_name: r.source_name,
                target_name: r.target_name,
                gender_target: r.gender_target,
                role: r.role,
                notes: r.notes,
                source_language: r.source_language,
                target_language: r.target_language,
            });
        }
    }
    for path in files {
        entities.extend(crate::commands::entity::read_entities_file(path)?);
    }
    if entities.is_empty() {
        return Ok(None);
    }
    let filtered: Vec<_> = entities
        .into_iter()
        .filter(|entity| {
            entity.target_language.eq_ignore_ascii_case(target_language)
                && source_language.is_none_or(|src| {
                    entity.source_language.eq_ignore_ascii_case(src)
                        || entity.source_language.eq_ignore_ascii_case("auto")
                })
        })
        .collect();
    let merged = merge_scope_entities(&filtered);
    let rendered_block = render_entity_agreement_block(&merged);
    if rendered_block.is_empty() {
        return Ok(None);
    }
    Ok(Some(EntityRunConfig {
        rendered_block,
        fingerprint: String::new(),
    }))
}

fn resolve_estimate_segmentation(
    profile: TranslationProfile,
    target_language: &str,
    max_segment_tokens: Option<usize>,
    context_tokens: Option<usize>,
) -> SegmentationConfig {
    let mut segmentation = profile.resolve().segmentation;
    if let Some(policy) = bookforge_core::style::built_in_sizing_policy_for_target(target_language)
    {
        segmentation.max_segment_tokens = segmentation
            .max_segment_tokens
            .min(policy.max_segment_tokens);
    }
    if let Some(max_segment_tokens) = max_segment_tokens {
        segmentation.max_segment_tokens = max_segment_tokens;
    }
    if let Some(context_tokens) = context_tokens {
        segmentation.context_tokens = context_tokens;
    }
    segmentation
}

pub async fn run(args: EstimateArgs) -> Result<()> {
    let effective_provider =
        crate::commands::translate::apply_provider_preset(&args.provider, args.provider_preset);
    let effective_reasoning = args
        .reasoning
        .or_else(|| args.no_thinking.then_some(ReasoningMode::Off));
    let options = EstimateOptions {
        source_language: args.language.source.as_deref(),
        target_language: &args.language.target,
        provider: &effective_provider.provider,
        model: effective_provider.model.as_deref(),
        pricing_path: args.pricing.as_deref(),
        profile: args.profile,
        provider_preset: args.provider_preset,
        timeout_seconds: effective_provider.timeout_seconds,
        max_segment_tokens: args.max_segment_tokens,
        context_tokens: args.context_tokens,
        context_window: args.context_window,
        context_budget_tokens: args.context_budget_tokens,
        context_scope: args.context_scope,
        compact_prompts: args.compact_prompts,
        reasoning_mode: effective_reasoning,
        qa_reasoning_mode: args.qa_reasoning,
        qa: args.qa,
        double_check: args.double_check,
        glossary: &args.glossary,
        glossary_budget_tokens: args.glossary_budget_tokens,
        glossary_format: args.glossary_format,
        style: &args.style,
        entities: &args.entities,
        book_id: args.book_id.as_deref(),
        store_path: None,
    };
    let result = estimate_epub_with_options(&args.input, &options)?;

    println!("Input: {}", args.input.display());
    println!("Target: {}", args.language.target);
    println!("Provider: {}", effective_provider.provider);
    println!("Model: {}", result.model);
    println!("Profile: {:?}", result.profile);
    println!(
        "Max scheduler-segment tokens: {}",
        result.max_segment_tokens
    );
    println!("Context tokens: {}", result.context_tokens);
    println!("Context window: {}", result.context_window);
    println!("Compact prompts: {}", result.compact_prompts);
    if result.reasoning_output_multiplier > 1.0 {
        println!(
            "Reasoning: {} ({:.1}x estimated output tokens)",
            result.reasoning_mode.as_str(),
            result.reasoning_output_multiplier
        );
    } else {
        println!("Reasoning: {}", result.reasoning_mode.as_str());
    }
    println!(
        "Scheduler segments ({}): {}",
        SEGMENT_UNIT_NAME, result.segments
    );
    println!("Planned primary requests: {}", result.primary_requests);
    println!(
        "Estimated input tokens (rendered): {} (source: {}, prompt/context overhead: {})",
        result.input_tokens, result.source_tokens, result.prompt_overhead_tokens
    );
    println!(
        "Estimated output tokens: {} (range: {}–{})",
        result.output_tokens, result.output_tokens_low, result.output_tokens_high
    );
    println!(
        "Pricing: {} (updated {})",
        result.pricing_label, result.pricing_updated_at
    );

    match (result.cost_usd, result.cost_low_usd, result.cost_high_usd) {
        (Some(cost), Some(low), Some(high)) => {
            println!("Estimated cost: ${cost:.4} (primary range: ${low:.4}–${high:.4})");
        }
        (Some(cost), _, _) => println!("Estimated cost: ${cost:.4}"),
        (None, _, _) => println!("Estimated cost: unavailable for this provider/model"),
    }
    println!(
        "Note: Estimates use local rendered-prompt heuristics; calibrate with your provider before treating as a spending plan."
    );

    if args.pass_costs || args.qa.is_some() || args.double_check.is_some() {
        print_pass_cost_breakdown(&args, &effective_provider.provider, &result)?;
    }

    Ok(())
}

/// Pass-cost planning rates.
///
/// Pass counts derive from the profile tables in `config.rs` and explicit QA /
/// double-check settings: `QaMode::Off` → 0, `QaMode::Suspicious` → 0.25
/// (planning share for flagged segments), `QaMode::All` → 1.0; `DoubleCheckMode`
/// maps Off → 0 and any audit mode → 1 pass. Token shapes are approximations
/// (a QA or double-check prompt re-reads source plus draft plus a fixed rubric
/// and answers with verdict JSON), so every value below is surfaced in the
/// printed breakdown — nothing is hidden inside a constant.
const QA_PASSES: f64 = 1.0;
const QA_SUSPICIOUS_SHARE: f64 = 0.25;
const QA_INPUT_MULTIPLIER: f64 = 1.25;
const QA_OUTPUT_MULTIPLIER: f64 = 0.20;
const DOUBLE_CHECK_INPUT_MULTIPLIER: f64 = 1.50;
const DOUBLE_CHECK_OUTPUT_MULTIPLIER: f64 = 0.15;
const REPAIR_INPUT_MULTIPLIER: f64 = 1.0;
const REPAIR_OUTPUT_MULTIPLIER: f64 = 1.0;
pub(crate) const DEFAULT_REPAIR_SHARE: f64 = 0.05;

fn qa_pass_share(qa_mode: Option<QaMode>) -> f64 {
    match qa_mode {
        None | Some(QaMode::All) => QA_PASSES,
        Some(QaMode::Suspicious) => QA_SUSPICIOUS_SHARE,
        Some(QaMode::Off) => 0.0,
    }
}

fn double_check_passes_for_mode(mode: DoubleCheckMode, override_passes: Option<u32>) -> u32 {
    override_passes.unwrap_or(match mode {
        DoubleCheckMode::Off => 0,
        DoubleCheckMode::Formatting | DoubleCheckMode::Semantic | DoubleCheckMode::Full => 1,
    })
}

#[cfg(test)]
fn double_check_passes_for_profile(
    profile: TranslationProfile,
    override_passes: Option<u32>,
) -> u32 {
    double_check_passes_for_mode(profile.resolve().double_check.mode, override_passes)
}

#[derive(Debug, Clone, PartialEq)]
struct PassCostRow {
    label: &'static str,
    input_tokens: u64,
    output_tokens: u64,
    usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq)]
struct PassCostBreakdown {
    qa_share: f64,
    double_check_passes: u32,
    repair_share: f64,
    rows: Vec<PassCostRow>,
    /// Sum of the per-pass surcharges only. This is never a run total on its
    /// own: the printed total adds it to the primary estimate.
    surcharge_total_usd: Option<f64>,
}

/// Deterministic token sizing only; USD is attached per catalog afterwards so
/// tests do not depend on bundled prices. Rows with zero tokens are never
/// emitted: an empty or degenerate input must not print zero-token rows.
#[cfg(test)]
fn size_pass_tokens(
    base_input_tokens: u64,
    base_output_tokens: u64,
    double_check_passes: u32,
    repair_share: f64,
) -> Vec<(&'static str, u64, u64)> {
    size_pass_tokens_with_qa(
        base_input_tokens,
        base_output_tokens,
        QA_PASSES,
        double_check_passes,
        repair_share,
    )
}

#[cfg(test)]
fn size_pass_tokens_with_qa(
    base_input_tokens: u64,
    base_output_tokens: u64,
    qa_share: f64,
    double_check_passes: u32,
    repair_share: f64,
) -> Vec<(&'static str, u64, u64)> {
    size_pass_tokens_with_qa_and_reasoning(
        base_input_tokens,
        base_output_tokens,
        base_output_tokens,
        qa_share,
        double_check_passes,
        repair_share,
    )
}

fn size_pass_tokens_with_qa_and_reasoning(
    base_input_tokens: u64,
    qa_base_output_tokens: u64,
    primary_output_tokens: u64,
    qa_share: f64,
    double_check_passes: u32,
    repair_share: f64,
) -> Vec<(&'static str, u64, u64)> {
    let mut rows = Vec::new();
    if qa_share > 0.0 {
        let qa_input = ((base_input_tokens as f64) * QA_INPUT_MULTIPLIER * qa_share).ceil() as u64;
        let qa_output =
            ((qa_base_output_tokens as f64) * QA_OUTPUT_MULTIPLIER * qa_share).ceil() as u64;
        if qa_input > 0 || qa_output > 0 {
            rows.push(("qa review", qa_input, qa_output));
        }
    }
    if double_check_passes > 0 {
        let passes = double_check_passes as f64;
        let input =
            ((base_input_tokens as f64) * DOUBLE_CHECK_INPUT_MULTIPLIER * passes).ceil() as u64;
        let output = ((primary_output_tokens as f64) * DOUBLE_CHECK_OUTPUT_MULTIPLIER * passes)
            .ceil() as u64;
        if input > 0 || output > 0 {
            rows.push(("double-check", input, output));
        }
    }
    if repair_share > 0.0 {
        let input =
            ((base_input_tokens as f64) * REPAIR_INPUT_MULTIPLIER * repair_share).round() as u64;
        let output = ((primary_output_tokens as f64) * REPAIR_OUTPUT_MULTIPLIER * repair_share)
            .round() as u64;
        if input > 0 || output > 0 {
            rows.push(("repair share", input, output));
        }
    }
    rows
}

#[cfg(test)]
fn build_pass_cost_breakdown(
    pricing: &bookforge_core::providers::PricingCatalog,
    provider: &str,
    model: &str,
    base_input_tokens: u64,
    base_output_tokens: u64,
    double_check_passes: u32,
    repair_share: f64,
) -> PassCostBreakdown {
    build_pass_cost_breakdown_with_qa(
        pricing,
        provider,
        model,
        base_input_tokens,
        base_output_tokens,
        QA_PASSES,
        double_check_passes,
        repair_share,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
fn build_pass_cost_breakdown_with_qa(
    pricing: &bookforge_core::providers::PricingCatalog,
    provider: &str,
    model: &str,
    base_input_tokens: u64,
    base_output_tokens: u64,
    qa_share: f64,
    double_check_passes: u32,
    repair_share: f64,
) -> PassCostBreakdown {
    build_pass_cost_breakdown_for_outputs(
        pricing,
        provider,
        model,
        base_input_tokens,
        base_output_tokens,
        base_output_tokens,
        qa_share,
        double_check_passes,
        repair_share,
    )
}

#[allow(clippy::too_many_arguments)]
fn build_pass_cost_breakdown_for_outputs(
    pricing: &bookforge_core::providers::PricingCatalog,
    provider: &str,
    model: &str,
    base_input_tokens: u64,
    qa_base_output_tokens: u64,
    primary_output_tokens: u64,
    qa_share: f64,
    double_check_passes: u32,
    repair_share: f64,
) -> PassCostBreakdown {
    let sized = size_pass_tokens_with_qa_and_reasoning(
        base_input_tokens,
        qa_base_output_tokens,
        primary_output_tokens,
        qa_share,
        double_check_passes,
        repair_share,
    );
    let mut rows = Vec::with_capacity(sized.len());
    for (label, input_tokens, output_tokens) in sized {
        rows.push(PassCostRow {
            label,
            input_tokens,
            output_tokens,
            usd: estimate_cost_usd_with_pricing(
                pricing,
                provider,
                model,
                input_tokens,
                0,
                output_tokens,
            ),
        });
    }
    let usd_rows = rows.iter().filter_map(|row| row.usd);
    // A surcharge total only exists when every pass itself priced: a row
    // pricing as unavailable must not silently shrink the printed total.
    let surcharge_total_usd = if rows.is_empty() {
        Some(0.0)
    } else {
        rows.iter()
            .all(|row| row.usd.is_some())
            .then(|| usd_rows.sum())
    };
    PassCostBreakdown {
        qa_share,
        double_check_passes,
        repair_share,
        rows,
        surcharge_total_usd,
    }
}

/// One pass label plus its planning surcharge (`None` when that pass priced
/// as unavailable for the provider/model).
#[cfg(feature = "serve")]
pub(crate) type PassSurchargeList = Vec<(&'static str, Option<f64>)>;

/// Per-pass planning surcharges for an already-computed primary estimate,
/// honoring the resolved QA mode and double-check mode. Shared by
/// `estimate --pass-costs` (text) and the dashboard's `/api/estimate` JSON so
/// both surfaces stay aligned. The surcharge total is `None` unless every pass
/// priced.
#[cfg(feature = "serve")]
pub(crate) fn pass_cost_surcharges(
    provider: &str,
    result: &EstimateResult,
    pricing_path: Option<&Path>,
) -> Result<(PassSurchargeList, Option<f64>)> {
    let pricing = load_pricing(pricing_path)?;
    let qa_base_output =
        ((result.prose_output_tokens as f64) * result.qa_reasoning_output_multiplier).ceil() as u64;
    let breakdown = build_pass_cost_breakdown_for_outputs(
        &pricing,
        provider,
        &result.model,
        result.input_tokens,
        qa_base_output,
        result.output_tokens,
        qa_pass_share(result.qa_mode),
        double_check_passes_for_mode(result.double_check_mode, None),
        DEFAULT_REPAIR_SHARE,
    );
    Ok((
        breakdown
            .rows
            .iter()
            .map(|row| (row.label, row.usd))
            .collect(),
        breakdown.surcharge_total_usd,
    ))
}

fn print_pass_cost_breakdown(
    args: &EstimateArgs,
    provider: &str,
    result: &EstimateResult,
) -> Result<()> {
    let double_check_passes =
        double_check_passes_for_mode(result.double_check_mode, args.double_check_passes);
    let repair_share = args
        .repair_share
        .unwrap_or(DEFAULT_REPAIR_SHARE)
        .clamp(0.0, 1.0);
    let qa_share = qa_pass_share(result.qa_mode);
    let pricing = load_pricing(args.pricing.as_deref())?;
    let qa_base_output =
        ((result.prose_output_tokens as f64) * result.qa_reasoning_output_multiplier).ceil() as u64;
    let breakdown = build_pass_cost_breakdown_for_outputs(
        &pricing,
        provider,
        &result.model,
        result.input_tokens,
        qa_base_output,
        result.output_tokens,
        qa_share,
        double_check_passes,
        repair_share,
    );

    println!();
    println!("Pass-cost estimates (planning heuristics; not metered):");
    println!(
        "  assumptions: {:.2} qa pass(es) (reasoning: {}) @{:.2}x in/{:.2}x out | {} double-check pass(es) @\
         {:.2}x in/{:.2}x out | repair share {:.2}",
        breakdown.qa_share,
        result.qa_reasoning_mode.as_str(),
        QA_INPUT_MULTIPLIER,
        QA_OUTPUT_MULTIPLIER * result.qa_reasoning_output_multiplier,
        breakdown.double_check_passes,
        DOUBLE_CHECK_INPUT_MULTIPLIER,
        DOUBLE_CHECK_OUTPUT_MULTIPLIER,
        breakdown.repair_share,
    );
    for row in &breakdown.rows {
        println!("{}", format_pass_cost_row(row));
    }
    match (result.cost_usd, breakdown.surcharge_total_usd) {
        (Some(primary), Some(surcharges)) => {
            println!("Estimated total incl. passes: ${:.4}", primary + surcharges)
        }
        (Some(_), None) | (None, Some(_)) | (None, None) => {
            println!("Estimated total incl. passes: unavailable for this provider/model");
        }
    }
    Ok(())
}

/// One pass-cost line in the printed breakdown. The label column and token
/// columns are padded so every per-pass surcharge lands in the same column:
///
/// ```text
///   qa review    ~130337 in / ~23982 out  (+$0.0250)
///   repair share ~5213 in / ~5996 out     (+$0.0024)
/// ```
fn format_pass_cost_row(row: &PassCostRow) -> String {
    let tokens = format!("~{} in / ~{} out", row.input_tokens, row.output_tokens);
    let surcharge = match row.usd {
        Some(usd) => format!("(+${usd:.4})"),
        None => "(+unavailable)".to_string(),
    };
    format!("  {:<12} {tokens:<23}  {surcharge}", row.label)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[derive(Debug, clap::Parser)]
    struct EstimateCli {
        #[command(flatten)]
        args: EstimateArgs,
    }

    #[derive(Debug, clap::Parser)]
    struct TranslateCli {
        #[command(flatten)]
        args: crate::commands::translate::TranslateArgs,
    }

    fn write_tiny_epub(path: &Path) {
        let mut zip = ZipWriter::new(std::fs::File::create(path).unwrap());
        let entries = [
            ("mimetype", "application/epub+zip"),
            (
                "META-INF/container.xml",
                r#"<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ),
            (
                "content.opf",
                r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">est-fixture</dc:identifier><dc:title>Estimate Fixture</dc:title><dc:language>en</dc:language></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#,
            ),
            (
                "ch1.xhtml",
                r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter One</title></head><body><p>The lantern flickered beside the wooden pier while harbor bells rang.</p><p>A small sailboat drifted past the breakwater under pale silver clouds.</p></body></html>"#,
            ),
        ];
        for (name, contents) in entries {
            zip.start_file(name, SimpleFileOptions::default()).unwrap();
            zip.write_all(contents.as_bytes()).unwrap();
        }
        zip.finish().unwrap();
    }

    #[test]
    fn default_estimate_segmentation_matches_default_translation_profile() {
        let estimate =
            resolve_estimate_segmentation(TranslationProfile::V1Fast, "Italian", None, None);
        let scheduler = TranslationProfile::V1Fast.resolve().segmentation;

        assert_eq!(estimate.max_segment_tokens, scheduler.max_segment_tokens);
        assert_eq!(estimate.context_tokens, scheduler.context_tokens);
        assert_eq!(estimate.max_segment_tokens, 12_000);
    }

    #[test]
    fn estimate_and_translate_cli_defaults_select_the_same_profile() {
        use clap::Parser as _;

        let estimate =
            EstimateCli::try_parse_from(["estimate", "book.epub", "--target", "Italian"])
                .expect("estimate arguments should parse");
        let translate =
            TranslateCli::try_parse_from(["translate", "book.epub", "--target", "Italian"])
                .expect("translate arguments should parse");

        assert_eq!(estimate.args.profile, translate.args.profile);
        assert_eq!(estimate.args.context_window, translate.args.context_window);
    }

    #[test]
    fn explicit_estimate_overrides_follow_translation_precedence() {
        let estimate = resolve_estimate_segmentation(
            TranslationProfile::V1Fast,
            "Toki Pona",
            Some(777),
            Some(33),
        );

        assert_eq!(estimate.max_segment_tokens, 777);
        assert_eq!(estimate.context_tokens, 33);
    }

    #[test]
    fn rendered_estimate_counts_prompt_overhead_glossary_and_preserves_unknown_cost() {
        let dir = tempfile::tempdir().unwrap();
        let epub = dir.path().join("book.epub");
        write_tiny_epub(&epub);
        let glossary_path = dir.path().join("glossary.toml");
        std::fs::write(
            &glossary_path,
            r#"
[meta]
schema_version = 1
source_language = "English"
target_language = "Italian"

[meta.scope]
kind = "global"

[[term]]
source = "lantern"
target = "lanterna"
category = "object"
"#,
        )
        .unwrap();

        let base_opts = EstimateOptions {
            source_language: Some("English"),
            target_language: "Italian",
            provider: "openai-compatible",
            model: Some("unpriced-custom"),
            pricing_path: None,
            profile: TranslationProfile::Balanced,
            provider_preset: None,
            timeout_seconds: None,
            max_segment_tokens: None,
            context_tokens: None,
            context_window: 0,
            context_budget_tokens: 1200,
            context_scope: ContextScope::Chapter,
            compact_prompts: Some(true),
            reasoning_mode: None,
            qa_reasoning_mode: None,
            qa: Some(QaMode::Off),
            double_check: None,
            glossary: &[],
            glossary_budget_tokens: 800,
            glossary_format: GlossaryFormat::Json,
            style: &[],
            entities: &[],
            book_id: None,
            store_path: None,
        };
        let compact = estimate_epub_with_options(&epub, &base_opts).unwrap();
        assert!(compact.source_tokens > 0);
        assert!(
            compact.input_tokens > compact.source_tokens,
            "rendered estimate must include system/user prompt overhead"
        );
        assert_eq!(
            compact.prompt_overhead_tokens,
            compact.input_tokens - compact.source_tokens
        );
        assert_eq!(
            compact.cost_usd, None,
            "unpriced model must preserve cost as unknown"
        );
        assert_eq!(compact.cost_low_usd, None);
        assert_eq!(compact.cost_high_usd, None);
        assert!(!compact.pricing_updated_at.is_empty());

        let mut full_prompt_opts = base_opts.clone();
        full_prompt_opts.compact_prompts = Some(false);
        full_prompt_opts.glossary = std::slice::from_ref(&glossary_path);
        let full = estimate_epub_with_options(&epub, &full_prompt_opts).unwrap();
        assert!(
            full.input_tokens > compact.input_tokens,
            "non-compact prompt + glossary must increase rendered input tokens"
        );
        let prose_only_output = (compact.source_tokens as f64 * 1.15).ceil() as u64;
        assert!(
            compact.output_tokens > prose_only_output,
            "batched estimate output tokens ({}) must exceed raw prose estimate ({prose_only_output}) due to JSON response envelope",
            compact.output_tokens
        );

        let mut deepseek_opts = base_opts.clone();
        deepseek_opts.provider = "deepseek";
        deepseek_opts.model = Some("deepseek-flash");
        let deepseek = estimate_epub_with_options(&epub, &deepseek_opts).unwrap();
        assert!(
            deepseek.cost_usd.is_some(),
            "bundled pricing must price deepseek/deepseek-flash without external override"
        );

        // Reasoning modes scale output tokens and cost predictably, while
        // non-reasoning QA keeps its pass output tied to prose rather than
        // inflating with primary-pass reasoning tokens.
        let mut off_opts = deepseek_opts.clone();
        off_opts.reasoning_mode = Some(ReasoningMode::Off);
        off_opts.qa = Some(QaMode::All);
        let est_off = estimate_epub_with_options(&epub, &off_opts).unwrap();

        let mut high_opts = off_opts.clone();
        high_opts.reasoning_mode = Some(ReasoningMode::High);
        let est_high = estimate_epub_with_options(&epub, &high_opts).unwrap();

        assert_eq!(est_off.reasoning_output_multiplier, 1.0);
        assert_eq!(est_high.reasoning_output_multiplier, 4.5);
        assert!(
            est_high.output_tokens > est_off.output_tokens * 2,
            "high={} off={}",
            est_high.output_tokens,
            est_off.output_tokens
        );
        assert!(
            est_high.cost_usd.unwrap() > est_off.cost_usd.unwrap(),
            "high={:?} off={:?}",
            est_high.cost_usd,
            est_off.cost_usd
        );
        assert_eq!(est_high.qa_reasoning_mode, ReasoningMode::Off);
        assert_eq!(est_high.qa_reasoning_output_multiplier, 1.0);

        let mut qa_high_opts = high_opts.clone();
        qa_high_opts.qa_reasoning_mode = Some(ReasoningMode::High);
        let est_qa_high = estimate_epub_with_options(&epub, &qa_high_opts).unwrap();
        assert_eq!(est_qa_high.qa_reasoning_output_multiplier, 4.5);
    }

    #[test]
    fn qa_mode_drives_qa_pass_surcharge_share() {
        assert_eq!(qa_pass_share(Some(QaMode::Off)), 0.0);
        assert_eq!(qa_pass_share(Some(QaMode::Suspicious)), QA_SUSPICIOUS_SHARE);
        assert_eq!(qa_pass_share(Some(QaMode::All)), QA_PASSES);
        assert_eq!(qa_pass_share(None), QA_PASSES);

        let rows_off = size_pass_tokens_with_qa(10_000, 10_000, 0.0, 0, 0.05);
        assert_eq!(rows_off.len(), 1);
        assert_eq!(rows_off[0].0, "repair share");

        let rows_susp = size_pass_tokens_with_qa(10_000, 10_000, QA_SUSPICIOUS_SHARE, 0, 0.05);
        let rows_all = size_pass_tokens_with_qa(10_000, 10_000, QA_PASSES, 0, 0.05);
        assert!(rows_susp[0].1 < rows_all[0].1);
    }

    #[test]
    fn pass_cost_token_sizing_is_deterministic() {
        let rows = size_pass_tokens(1_000_000, 400_000, 0, 0.05);

        assert_eq!(
            rows,
            vec![
                ("qa review", 1_250_000, 80_000),
                ("repair share", 50_000, 20_000)
            ]
        );
    }

    #[test]
    fn double_check_override_models_extra_audit_passes() {
        let rows = size_pass_tokens(1_000_000, 400_000, 2, 0.0);

        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0].0, "qa review");
        assert_eq!(rows[1], ("double-check", 3_000_000, 120_000));
    }

    #[test]
    fn empty_inputs_yield_no_pass_rows_for_every_pass_type() {
        // The zero-token-row guard must hold no matter which passes are
        // enabled: an empty input never prints a zero-token planning row.
        assert!(size_pass_tokens(0, 0, 0, 0.05).is_empty());
        assert!(size_pass_tokens(0, 0, 3, 0.05).is_empty());
        assert!(size_pass_tokens(0, 0, 0, 1.0).is_empty());
    }

    #[test]
    fn pass_cost_rows_render_with_aligned_surcharges() {
        let row = |label, input, output, usd| PassCostRow {
            label,
            input_tokens: input,
            output_tokens: output,
            usd,
        };
        let qa = format_pass_cost_row(&row("qa review", 130_337, 23_982, Some(0.025)));
        let repair = format_pass_cost_row(&row("repair share", 5_213, 5_996, Some(0.002_4)));
        let unavailable = format_pass_cost_row(&row("double-check", 1_234, 56, None));

        assert_eq!(qa, "  qa review    ~130337 in / ~23982 out  (+$0.0250)");
        assert_eq!(repair, "  repair share ~5213 in / ~5996 out     (+$0.0024)");
        assert_eq!(
            unavailable,
            "  double-check ~1234 in / ~56 out       (+unavailable)"
        );
        // Every surcharge lands in the same column.
        assert_eq!(qa.find("(+$"), repair.find("(+$"));
    }

    #[test]
    fn pass_cost_surcharge_total_requires_every_pass_to_price() {
        let pricing = load_pricing(None).expect("bundled pricing loads");
        let priced = build_pass_cost_breakdown(&pricing, "mock", "mock", 1_000, 400, 0, 0.05);
        assert!(priced.rows.iter().all(|row| row.usd == Some(0.0)));
        assert_eq!(priced.surcharge_total_usd, Some(0.0));

        // An unknown model prices no row, so no surcharge total exists and the
        // printed total cannot pretend one was computed.
        let unpriced = build_pass_cost_breakdown(&pricing, "mock", "mock", 1_000, 400, 0, 0.0);
        let no_catalog = build_pass_cost_breakdown(
            &pricing,
            "unknown-provider",
            "unknown-model",
            1_000,
            400,
            0,
            0.05,
        );
        assert!(no_catalog.rows.iter().all(|row| row.usd.is_none()));
        assert_eq!(no_catalog.surcharge_total_usd, None);
        assert_eq!(unpriced.rows.len(), 1, "qa review row still sizes tokens");
        assert_eq!(unpriced.rows[0].usd, Some(0.0));
        assert_eq!(unpriced.surcharge_total_usd, Some(0.0));
    }

    #[test]
    fn pass_cost_total_pins_primary_plus_surcharges() {
        // Fixed catalog so the pinned numbers do not move with bundled prices.
        let dir = tempfile::tempdir().expect("temp dir");
        let pricing_path = dir.path().join("pricing.json");
        std::fs::write(
            &pricing_path,
            r#"{
  "schema_version": 1,
  "updated_at": "2026-08-28T00:00:00Z",
  "providers": {
    "testprov": {
      "models": {
        "testmodel": {
          "input_per_million_usd": 2.0,
          "output_per_million_usd": 8.0,
          "input_cache_per_million_usd": null
        }
      }
    }
  }
}"#,
        )
        .expect("pricing fixture writes");
        let pricing = load_pricing(Some(&pricing_path)).expect("fixture pricing loads");

        // Primary: 100k in / 40k out -> 100000/1e6*2 + 40000/1e6*8 = $0.52.
        let primary =
            estimate_cost_usd_with_pricing(&pricing, "testprov", "testmodel", 100_000, 0, 40_000);
        assert_eq!(primary, Some(0.52));
        let breakdown =
            build_pass_cost_breakdown(&pricing, "testprov", "testmodel", 100_000, 40_000, 0, 0.05);

        let qa = breakdown
            .rows
            .iter()
            .find(|row| row.label == "qa review")
            .expect("qa row");
        // qa: 125000 in / 8000 out -> 0.25 + 0.064 = $0.314.
        assert!((qa.usd.expect("qa priced") - 0.314).abs() < 1e-12);
        let repair = breakdown
            .rows
            .iter()
            .find(|row| row.label == "repair share")
            .expect("repair row");
        // repair: 5000 in / 2000 out -> 0.01 + 0.016 = $0.026.
        assert!((repair.usd.expect("repair priced") - 0.026).abs() < 1e-12);

        let surcharges = breakdown.surcharge_total_usd.expect("every pass priced");
        assert!((surcharges - 0.34).abs() < 1e-9);
        let total = primary.expect("primary priced") + surcharges;
        // The printed total is a REAL total: primary + every surcharge.
        assert!(
            (total - 0.86).abs() < 1e-9,
            "total {total} must equal primary + surcharges"
        );
    }

    #[test]
    fn built_in_profiles_resolve_double_check_counts_from_config() {
        for profile in [
            TranslationProfile::Safe,
            TranslationProfile::Balanced,
            TranslationProfile::Fastest,
            TranslationProfile::FreeTier,
            TranslationProfile::TurboTextOnly,
            TranslationProfile::V1Fast,
        ] {
            assert_eq!(
                double_check_passes_for_profile(profile, None),
                0,
                "profile {profile:?} ships DoubleCheckMode::Off"
            );
            assert_eq!(
                double_check_passes_for_profile(profile, Some(3)),
                3,
                "explicit override must win over the profile mode"
            );
        }
    }
}

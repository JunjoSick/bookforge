use std::path::PathBuf;

use bookforge_core::{
    GlossaryFormat, JsonMode, ProviderPreset, ReasoningMode,
    config::{
        BilingualMode, BilingualStyle, ContextScope, DoubleCheckMode, FallbackScope,
        TranslationProfile,
    },
};
use clap::Args;

use crate::{LanguageArgs, ProviderArgs as CliProviderArgs, QaMode, progress::UiMode};

fn positive_limit(value: &str) -> Result<usize, String> {
    value
        .parse::<std::num::NonZeroUsize>()
        .map(std::num::NonZeroUsize::get)
        .map_err(|_| "expected a positive integer".into())
}

#[derive(Debug, Args)]
pub struct TranslateArgs {
    pub input: PathBuf,

    /// Inspect the EPUB and fill unset translation settings from the offline plan.
    #[arg(long, default_value_t = false)]
    pub plan: bool,

    #[command(flatten)]
    pub language: LanguageArgs,

    #[command(flatten)]
    pub provider: CliProviderArgs,

    #[arg(long, value_enum, default_value_t = TranslationProfile::V1Fast)]
    pub profile: TranslationProfile,

    #[arg(long, value_parser = positive_limit)]
    pub max_segment_tokens: Option<usize>,

    /// Context token budget per segment. Set to 0 to disable this context.
    #[arg(long)]
    pub context_tokens: Option<usize>,

    #[arg(long, value_parser = positive_limit)]
    pub batch_target_tokens: Option<usize>,

    #[arg(long, value_parser = positive_limit)]
    pub batch_max_items: Option<usize>,

    /// Emit compact prompts (fewer boilerplate tokens). Bare flag means
    /// true; use `--compact-prompts=false` to disable a plan preset.
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub compact_prompts: Option<bool>,

    /// Only retranslate segments marked failed in a snapshot resume.
    /// Bare flag means true; use `--retry-failed-only=false` to force off.
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub retry_failed_only: Option<bool>,

    /// Let the scheduler adapt concurrency to provider feedback. Bare flag
    /// means true; use `--adaptive-concurrency=false` to pin the fixed limit.
    #[arg(long, num_args = 0..=1, default_missing_value = "true")]
    pub adaptive_concurrency: Option<bool>,

    #[arg(long)]
    pub turbo_text_only: bool,

    #[arg(long, value_parser = positive_limit)]
    pub concurrency: Option<usize>,

    #[arg(long, value_parser = positive_limit)]
    pub max_attempts: Option<usize>,

    #[arg(long, value_parser = positive_limit)]
    pub provider_max_attempts: Option<usize>,

    #[arg(long, value_parser = positive_limit)]
    pub validation_max_attempts: Option<usize>,

    #[arg(long)]
    pub out: Option<PathBuf>,

    /// Override dc:creator in the rebuilt EPUB metadata.
    #[arg(long)]
    pub creator: Option<String>,

    #[arg(long, value_enum, default_value_t = BilingualMode::Replace)]
    pub mode: BilingualMode,

    #[arg(long)]
    pub bilingual_css: Option<PathBuf>,

    #[arg(long, value_enum, default_value_t = BilingualStyle::Minimal)]
    pub bilingual_style: BilingualStyle,

    #[arg(long, default_value = " / ")]
    pub bilingual_separator: String,

    /// Run BookForge validators and EPUBCheck on the rebuilt EPUB.
    #[arg(long, default_value_t = false)]
    pub validate_output: bool,

    /// Require EPUBCheck and treat its warnings as errors. Implies --validate-output.
    #[arg(long, default_value_t = false)]
    pub strict_epubcheck: bool,

    #[arg(long)]
    pub book_id: Option<String>,

    /// Automatically run a 1-call pre-flight Book Bible pass before translating
    /// Segment 1 (generates and binds book-scoped entities, glossary, and style
    /// sheet under `--book-id` or a deterministic hash ID).
    #[arg(long, default_value_t = false)]
    pub auto_bible: bool,

    #[arg(long)]
    pub series_id: Option<String>,

    #[arg(long = "glossary")]
    pub glossary: Vec<PathBuf>,

    #[arg(long, default_value_t = 800)]
    pub glossary_budget_tokens: usize,

    #[arg(long, value_enum, default_value_t = GlossaryFormat::Json)]
    pub glossary_format: GlossaryFormat,

    #[arg(long)]
    pub prompt_extra: Option<String>,

    /// Sliding context window: how many prior segments' source/target pairs
    /// to inject into each prompt. `0` disables; default `3` enables.
    #[arg(long, default_value_t = 3)]
    pub context_window: usize,

    /// Hard token cap on the sliding-context block; oldest pairs are
    /// dropped first when the budget is exceeded.
    #[arg(long, default_value_t = 1200)]
    pub context_budget_tokens: usize,

    /// Scope of the sliding context. `chapter` (default) limits context to
    /// the same chapter; `book` walks the entire book and, in strict mode,
    /// materially reduces cross-chapter concurrency.
    #[arg(long, value_enum, default_value_t = ContextScope::Chapter)]
    pub context_scope: ContextScope,

    /// Wait for all predecessor segments before translating, guaranteeing
    /// a complete sliding-context block at the cost of serializing
    /// segments within the context scope. Off by default: context is
    /// best-effort and segments never wait on each other.
    #[arg(long, default_value_t = false)]
    pub context_strict: bool,

    /// Style sheet TOML to merge into prompts (repeatable). Sheets merge
    /// with `book > series > global` precedence.
    #[arg(long = "style")]
    pub style: Vec<PathBuf>,

    /// Entities TOML to merge into prompts (repeatable). Entries become
    /// a grammatical-agreement table; helps the model keep gender concord
    /// consistent across paragraphs.
    #[arg(long = "entities")]
    pub entities: Vec<PathBuf>,

    #[arg(long, value_enum, default_value_t = QaMode::Off)]
    pub qa: QaMode,

    #[arg(long, default_value_t = 8, value_parser = positive_limit)]
    pub qa_concurrency: usize,

    #[arg(long, value_parser = positive_limit)]
    pub qa_batch_target_tokens: Option<usize>,

    /// Response token cap for QA batches (defaults to 8,192, or 24,576 when
    /// QA runs with reasoning enabled).
    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub qa_max_output_tokens: Option<u32>,

    /// Reasoning / thinking mode for QA review (defaults to `off` so QA does
    /// not inherit expensive primary-pass chain-of-thought unless requested).
    #[arg(long, value_enum)]
    pub qa_reasoning: Option<ReasoningMode>,

    #[arg(long)]
    pub qa_model: Option<String>,

    #[arg(long)]
    pub qa_provider: Option<String>,

    #[arg(long)]
    pub qa_base_url: Option<String>,

    #[arg(long)]
    pub qa_api_key_env: Option<String>,

    #[arg(long, value_enum, default_value_t = DoubleCheckMode::Off)]
    pub double_check: DoubleCheckMode,

    #[arg(long)]
    pub double_check_model: Option<String>,

    #[arg(long)]
    pub double_check_provider: Option<String>,

    #[arg(long)]
    pub double_check_base_url: Option<String>,

    #[arg(long)]
    pub double_check_api_key_env: Option<String>,

    /// Reasoning / thinking mode for the double-check / editorial reviewer
    /// pass (`auto`, `off`, `on`, `low`, `medium`, `high`).
    #[arg(long, value_enum)]
    pub double_check_reasoning: Option<ReasoningMode>,

    /// Skip the whole-book consistency scan during double-check / editorial
    /// review (default: enabled).
    #[arg(long, default_value_t = false)]
    pub no_double_check_consistency: bool,

    #[arg(long, default_value_t = 4, value_parser = positive_limit)]
    pub double_check_concurrency: usize,

    #[arg(long, value_parser = positive_limit)]
    pub double_check_batch_target_tokens: Option<usize>,

    #[arg(long, default_value_t = false)]
    pub auto_correct: bool,

    #[arg(long, default_value_t = 1)]
    pub correction_rounds: usize,

    #[arg(long)]
    pub fallback_provider: Option<String>,

    #[arg(long)]
    pub fallback_model: Option<String>,

    #[arg(long)]
    pub fallback_base_url: Option<String>,

    #[arg(long)]
    pub fallback_api_key_env: Option<String>,

    #[arg(long, value_enum, default_value_t = FallbackScope::Failed)]
    pub fallback_only: FallbackScope,

    /// Control model reasoning / thinking mode (`auto`, `off`, `on`, `low`,
    /// `medium`, `high`). Overrides profile and preset defaults.
    #[arg(long, value_enum)]
    pub reasoning: Option<ReasoningMode>,

    /// Ask DeepSeek-family endpoints to disable thinking mode (equivalent to
    /// `--reasoning off`; kept for backward compatibility).
    #[arg(long, default_value_t = false, conflicts_with = "reasoning")]
    pub no_thinking: bool,

    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub model_context_tokens: Option<u32>,

    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub max_output_tokens: Option<u32>,

    #[arg(long, value_parser = clap::value_parser!(u32).range(1..))]
    pub batch_max_output_tokens: Option<u32>,

    /// Whole-job ceiling on actual provider wire sends (retries, splits,
    /// repairs, fallback, QA, double-check, and resumes combined).
    #[arg(long, value_parser = crate::accounting::positive_u64_budget)]
    pub max_job_requests: Option<u64>,

    /// Whole-job ceiling on total input + output tokens across wire sends.
    #[arg(long, value_parser = crate::accounting::positive_u64_budget)]
    pub max_job_tokens: Option<u64>,

    /// Whole-job USD spend ceiling (fails closed if model pricing or prior
    /// attempt billing is unknown).
    #[arg(long, value_parser = crate::accounting::positive_usd_budget)]
    pub max_job_cost_usd: Option<f64>,

    /// Skip cross-job translation cache reuse and translate all segments fresh.
    #[arg(long, alias = "fresh", default_value_t = false)]
    pub no_cache: bool,

    /// Optional provider/model revision or deployment identifier pinned in
    /// the cache identity fingerprint so model updates never reuse old cache rows.
    #[arg(long, value_parser = non_blank_revision)]
    pub model_revision: Option<String>,

    #[arg(long, value_enum, default_value_t = JsonMode::Auto)]
    pub json_mode: JsonMode,

    #[arg(long, value_enum, default_value_t = UiMode::Auto)]
    pub ui: UiMode,

    #[arg(long)]
    pub progress_jsonl: Option<PathBuf>,

    #[arg(long, value_enum)]
    pub provider_preset: Option<ProviderPreset>,
}

fn non_blank_revision(raw: &str) -> std::result::Result<String, String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err("model revision must not be blank".to_string());
    }
    Ok(trimmed.to_string())
}

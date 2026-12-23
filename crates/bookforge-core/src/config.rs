use std::path::PathBuf;

use crate::scheduler::SchedulerConfig;

#[derive(Debug, Clone)]
pub struct TranslationConfig {
    pub source_language: Option<String>,
    pub target_language: String,
    pub provider: String,
    pub model: Option<String>,
    pub concurrency: usize,
    pub max_attempts: usize,
    pub output: PathBuf,
}

#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BilingualMode {
    #[default]
    Replace,
    AppendText,
    AppendBlock,
}

impl BilingualMode {
    pub fn is_append(self) -> bool {
        matches!(self, Self::AppendText | Self::AppendBlock)
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Replace => "replace",
            Self::AppendText => "append-text",
            Self::AppendBlock => "append-block",
        }
    }
}

#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum BilingualStyle {
    #[default]
    Minimal,
    Prominent,
    InlineOnly,
}

impl BilingualStyle {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Minimal => "minimal",
            Self::Prominent => "prominent",
            Self::InlineOnly => "inline-only",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SegmentationConfig {
    pub max_segment_tokens: usize,
    pub context_tokens: usize,
}

impl Default for SegmentationConfig {
    fn default() -> Self {
        Self {
            max_segment_tokens: 1_200,
            context_tokens: 160,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum PromptVersion {
    V2,
    /// Batch prompts (plain / marker-safe / run-preserving, and their
    /// compact variants) gained a per-item `retry_guidance` field. The
    /// underlying `bookforge-llm` templates moved from v2 to v3; this tag
    /// must move in lockstep so `segments.prompt_version` (the
    /// cross-job translation cache key — see
    /// `bookforge_store::JobStore::find_cached_translation`) stops
    /// matching translations produced under the old v2-era batch prompt
    /// text.
    BatchV3,
    /// Batch prompts preserve cited work titles unless guidance supplies a
    /// translation, translate prose inside markers once without added
    /// repetition, and ask repairs for the complete corrected text.
    BatchV4,
    /// Single-segment prompts prioritize idiomatic target-language prose,
    /// allow grammar-driven marker reordering, and enforce consistent
    /// proper-noun transliteration and typographic quotes.
    V3,
    /// Batch prompts prioritize idiomatic target-language prose, remove the
    /// contradictory "same position" marker wording so markers reorder freely
    /// for natural target syntax, and enforce consistent transliteration.
    BatchV5,
}

impl PromptVersion {
    pub fn as_str(self) -> &'static str {
        match self {
            PromptVersion::V2 => "v2",
            PromptVersion::V3 => "v3",
            PromptVersion::BatchV3 => "batch_v3",
            PromptVersion::BatchV4 => "batch_v4",
            PromptVersion::BatchV5 => "batch_v5",
        }
    }
}

#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TranslationProfile {
    Safe,
    Balanced,
    Fastest,
    FreeTier,
    TurboTextOnly,
    V1Fast,
}

impl TranslationProfile {
    pub fn namespace_str(self) -> &'static str {
        match self {
            TranslationProfile::Safe => "safe",
            TranslationProfile::Balanced => "balanced",
            TranslationProfile::Fastest => "fastest",
            TranslationProfile::FreeTier => "free_tier",
            TranslationProfile::TurboTextOnly => "turbo_text_only",
            TranslationProfile::V1Fast => "v1_fast",
        }
    }

    pub fn resolve(self) -> ResolvedRunSettings {
        match self {
            Self::Safe => ResolvedRunSettings {
                profile: self,
                segmentation: SegmentationConfig {
                    max_segment_tokens: 1_200,
                    context_tokens: 160,
                },
                batch: BatchConfig {
                    enabled: false,
                    target_tokens: 0,
                    max_items: 0,
                    adaptive_sizing: false,
                    split_on_json_failure: true,
                    repair_invalid_items: true,
                },
                scheduler: SchedulerConfig {
                    concurrency: 4,
                    max_attempts: 3,
                },
                compact_prompts: false,
                retry_failed_only: false,
                adaptive_concurrency: false,
                provider: ProviderRuntimeConfig {
                    timeout_seconds: 120,
                    provider_max_attempts: 6,
                    validation_max_attempts: 3,
                    retry_after_policy: RetryAfterPolicy::JitteredExponential,
                    max_backoff_seconds: 60,
                    reasoning_mode: ReasoningMode::Auto,
                    model_context_tokens: None,
                    max_output_tokens: None,
                    batch_max_output_tokens: None,
                    json_mode: JsonMode::Auto,
                    max_idle_per_host: 32,
                },
                qa: QaRunConfig {
                    max_output_tokens: None,
                    reasoning_mode: None,
                    concurrency: 4,
                    batch_target_tokens: 4_000,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                },
                double_check: DoubleCheckConfig {
                    mode: DoubleCheckMode::Off,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                    reasoning_mode: None,
                    consistency_pass: true,
                    concurrency: 4,
                    batch_target_tokens: 8_000,
                    auto_correct: false,
                    correction_rounds: 1,
                },
            },
            Self::Balanced => ResolvedRunSettings {
                profile: self,
                segmentation: SegmentationConfig {
                    max_segment_tokens: 2_500,
                    context_tokens: 80,
                },
                batch: BatchConfig {
                    enabled: true,
                    target_tokens: 8_000,
                    max_items: 64,
                    adaptive_sizing: false,
                    split_on_json_failure: true,
                    repair_invalid_items: true,
                },
                scheduler: SchedulerConfig {
                    concurrency: 16,
                    max_attempts: 2,
                },
                compact_prompts: true,
                retry_failed_only: true,
                adaptive_concurrency: true,
                provider: ProviderRuntimeConfig {
                    timeout_seconds: 120,
                    provider_max_attempts: 2,
                    validation_max_attempts: 1,
                    retry_after_policy: RetryAfterPolicy::JitteredExponential,
                    max_backoff_seconds: 30,
                    reasoning_mode: ReasoningMode::Auto,
                    model_context_tokens: None,
                    max_output_tokens: None,
                    batch_max_output_tokens: None,
                    json_mode: JsonMode::Auto,
                    max_idle_per_host: 32,
                },
                qa: QaRunConfig {
                    max_output_tokens: None,
                    reasoning_mode: None,
                    concurrency: 8,
                    batch_target_tokens: 8_000,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                },
                double_check: DoubleCheckConfig {
                    mode: DoubleCheckMode::Off,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                    reasoning_mode: None,
                    consistency_pass: true,
                    concurrency: 4,
                    batch_target_tokens: 8_000,
                    auto_correct: false,
                    correction_rounds: 1,
                },
            },
            Self::Fastest => ResolvedRunSettings {
                profile: self,
                segmentation: SegmentationConfig {
                    max_segment_tokens: 6_000,
                    context_tokens: 20,
                },
                batch: BatchConfig {
                    enabled: true,
                    target_tokens: 16_000,
                    max_items: 160,
                    adaptive_sizing: true,
                    split_on_json_failure: true,
                    repair_invalid_items: true,
                },
                scheduler: SchedulerConfig {
                    concurrency: 64,
                    max_attempts: 1,
                },
                compact_prompts: true,
                retry_failed_only: true,
                adaptive_concurrency: true,
                provider: ProviderRuntimeConfig {
                    timeout_seconds: 120,
                    provider_max_attempts: 2,
                    validation_max_attempts: 1,
                    retry_after_policy: RetryAfterPolicy::JitteredExponential,
                    max_backoff_seconds: 10,
                    reasoning_mode: ReasoningMode::Auto,
                    model_context_tokens: None,
                    max_output_tokens: None,
                    batch_max_output_tokens: None,
                    json_mode: JsonMode::Auto,
                    max_idle_per_host: 32,
                },
                qa: QaRunConfig {
                    max_output_tokens: None,
                    reasoning_mode: None,
                    concurrency: 16,
                    batch_target_tokens: 12_000,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                },
                double_check: DoubleCheckConfig {
                    mode: DoubleCheckMode::Off,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                    reasoning_mode: None,
                    consistency_pass: true,
                    concurrency: 4,
                    batch_target_tokens: 12_000,
                    auto_correct: false,
                    correction_rounds: 1,
                },
            },
            Self::FreeTier => ResolvedRunSettings {
                profile: self,
                segmentation: SegmentationConfig {
                    max_segment_tokens: 2_500,
                    context_tokens: 80,
                },
                batch: BatchConfig {
                    enabled: true,
                    target_tokens: 8_000,
                    max_items: 64,
                    adaptive_sizing: false,
                    split_on_json_failure: false,
                    repair_invalid_items: true,
                },
                scheduler: SchedulerConfig {
                    concurrency: 1,
                    max_attempts: 2,
                },
                compact_prompts: true,
                retry_failed_only: true,
                adaptive_concurrency: true,
                provider: ProviderRuntimeConfig {
                    timeout_seconds: 300,
                    provider_max_attempts: 2,
                    validation_max_attempts: 1,
                    retry_after_policy: RetryAfterPolicy::RespectHeader,
                    max_backoff_seconds: 90,
                    reasoning_mode: ReasoningMode::Auto,
                    model_context_tokens: None,
                    max_output_tokens: None,
                    batch_max_output_tokens: None,
                    json_mode: JsonMode::Auto,
                    max_idle_per_host: 8,
                },
                qa: QaRunConfig {
                    max_output_tokens: None,
                    reasoning_mode: None,
                    concurrency: 1,
                    batch_target_tokens: 4_000,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                },
                double_check: DoubleCheckConfig {
                    mode: DoubleCheckMode::Off,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                    reasoning_mode: None,
                    consistency_pass: true,
                    concurrency: 1,
                    batch_target_tokens: 4_000,
                    auto_correct: false,
                    correction_rounds: 1,
                },
            },
            Self::TurboTextOnly => ResolvedRunSettings {
                profile: self,
                segmentation: SegmentationConfig {
                    max_segment_tokens: 12_000,
                    context_tokens: 0,
                },
                batch: BatchConfig {
                    enabled: true,
                    target_tokens: 24_000,
                    max_items: 250,
                    adaptive_sizing: true,
                    split_on_json_failure: true,
                    repair_invalid_items: false,
                },
                scheduler: SchedulerConfig {
                    concurrency: 96,
                    max_attempts: 1,
                },
                compact_prompts: true,
                retry_failed_only: true,
                adaptive_concurrency: true,
                provider: ProviderRuntimeConfig {
                    timeout_seconds: 120,
                    provider_max_attempts: 1,
                    validation_max_attempts: 1,
                    retry_after_policy: RetryAfterPolicy::None,
                    max_backoff_seconds: 5,
                    reasoning_mode: ReasoningMode::Auto,
                    model_context_tokens: None,
                    max_output_tokens: None,
                    batch_max_output_tokens: None,
                    json_mode: JsonMode::Auto,
                    max_idle_per_host: 64,
                },
                qa: QaRunConfig {
                    max_output_tokens: None,
                    reasoning_mode: None,
                    concurrency: 16,
                    batch_target_tokens: 16_000,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                },
                double_check: DoubleCheckConfig {
                    mode: DoubleCheckMode::Off,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                    reasoning_mode: None,
                    consistency_pass: true,
                    concurrency: 4,
                    batch_target_tokens: 16_000,
                    auto_correct: false,
                    correction_rounds: 1,
                },
            },
            Self::V1Fast => ResolvedRunSettings {
                profile: self,
                segmentation: SegmentationConfig {
                    max_segment_tokens: 12_000,
                    context_tokens: 20,
                },
                batch: BatchConfig {
                    enabled: true,
                    target_tokens: 16_000,
                    max_items: 128,
                    adaptive_sizing: true,
                    split_on_json_failure: true,
                    repair_invalid_items: true,
                },
                scheduler: SchedulerConfig {
                    concurrency: 32,
                    max_attempts: 1,
                },
                compact_prompts: true,
                retry_failed_only: true,
                adaptive_concurrency: true,
                provider: ProviderRuntimeConfig {
                    timeout_seconds: 120,
                    provider_max_attempts: 1,
                    validation_max_attempts: 1,
                    retry_after_policy: RetryAfterPolicy::None,
                    max_backoff_seconds: 5,
                    reasoning_mode: ReasoningMode::Off,
                    model_context_tokens: None,
                    max_output_tokens: None,
                    batch_max_output_tokens: None,
                    json_mode: JsonMode::Auto,
                    max_idle_per_host: 64,
                },
                qa: QaRunConfig {
                    max_output_tokens: None,
                    reasoning_mode: None,
                    concurrency: 4,
                    batch_target_tokens: 4_000,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                },
                double_check: DoubleCheckConfig {
                    mode: DoubleCheckMode::Off,
                    model: None,
                    provider: None,
                    base_url: None,
                    api_key_env: None,
                    reasoning_mode: None,
                    consistency_pass: true,
                    concurrency: 4,
                    batch_target_tokens: 8_000,
                    auto_correct: false,
                    correction_rounds: 1,
                },
            },
        }
    }
}

#[derive(Debug, Clone)]
pub struct ResolvedRunSettings {
    pub profile: TranslationProfile,
    pub segmentation: SegmentationConfig,
    pub batch: BatchConfig,
    pub scheduler: SchedulerConfig,
    pub provider: ProviderRuntimeConfig,
    pub compact_prompts: bool,
    pub retry_failed_only: bool,
    pub adaptive_concurrency: bool,
    pub qa: QaRunConfig,
    pub double_check: DoubleCheckConfig,
}

impl ResolvedRunSettings {
    pub fn apply_provider_preset_runtime(&mut self, overrides: ProviderPresetRuntimeOverrides) {
        if let Some(v) = overrides.scheduler_concurrency {
            self.scheduler.concurrency = v.max(1);
        }
        if let Some(v) = overrides.provider_max_attempts {
            self.provider.provider_max_attempts = v.max(1);
        }
        if let Some(v) = overrides.validation_max_attempts {
            self.provider.validation_max_attempts = v.max(1);
        }
        if let Some(v) = overrides.retry_after_policy {
            self.provider.retry_after_policy = v;
        }
        if let Some(v) = overrides.max_backoff_seconds {
            self.provider.max_backoff_seconds = v;
        }
        if let Some(v) = overrides.timeout_seconds {
            self.provider.timeout_seconds = v;
        }
        if let Some(v) = overrides.batch_enabled {
            self.batch.enabled = v;
        }
        if let Some(v) = overrides.batch_target_tokens {
            self.batch.target_tokens = v;
        }
        if let Some(v) = overrides.batch_max_items {
            self.batch.max_items = v;
        }
        if let Some(v) = overrides.adaptive_batch_sizing {
            self.batch.adaptive_sizing = v;
        }
        if let Some(v) = overrides.compact_prompts {
            self.compact_prompts = v;
        }
        if let Some(v) = overrides.adaptive_concurrency {
            self.adaptive_concurrency = v;
        }
        if let Some(v) = overrides.reasoning_mode {
            self.provider.reasoning_mode = v;
        }
        if let Some(v) = overrides.model_context_tokens {
            self.provider.model_context_tokens = Some(v);
        }
        if let Some(v) = overrides.max_output_tokens {
            self.provider.max_output_tokens = Some(v);
        }
        if let Some(v) = overrides.batch_max_output_tokens {
            self.provider.batch_max_output_tokens = Some(v);
        }
        if let Some(v) = overrides.json_mode {
            self.provider.json_mode = v;
        }
        if let Some(v) = overrides.max_idle_per_host {
            self.provider.max_idle_per_host = v;
        }
    }
}

#[derive(Debug, Clone)]
pub struct BatchConfig {
    pub enabled: bool,
    pub target_tokens: usize,
    pub max_items: usize,
    pub adaptive_sizing: bool,
    pub split_on_json_failure: bool,
    pub repair_invalid_items: bool,
}

#[derive(Debug, Clone)]
pub struct QaRunConfig {
    pub concurrency: usize,
    pub batch_target_tokens: usize,
    /// Cap for each QA response; `None` uses the default (8,192 for
    /// non-reasoning QA, raised to 24,576 when QA runs with reasoning).
    pub max_output_tokens: Option<u32>,
    /// Reasoning / thinking mode for QA review; `None` defaults to `Off` so QA
    /// verdicts do not inherit expensive primary-pass chain-of-thought unless
    /// explicitly requested.
    pub reasoning_mode: Option<ReasoningMode>,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
}

impl QaRunConfig {
    pub fn effective_reasoning_mode(&self) -> ReasoningMode {
        self.reasoning_mode.unwrap_or(ReasoningMode::Off)
    }
}

#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum DoubleCheckMode {
    Off,
    Formatting,
    Semantic,
    Full,
}

#[derive(Debug, Clone)]
pub struct DoubleCheckConfig {
    pub mode: DoubleCheckMode,
    pub model: Option<String>,
    pub provider: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    /// Reasoning / thinking mode for double-check / editorial review; `None`
    /// inherits the reviewer provider's default (`Auto`) when a dedicated
    /// reviewer endpoint is configured, or the primary provider's reasoning
    /// mode otherwise.
    pub reasoning_mode: Option<ReasoningMode>,
    /// Whether to run a whole-book consistency pass before per-chunk auditing.
    pub consistency_pass: bool,
    pub concurrency: usize,
    pub batch_target_tokens: usize,
    pub auto_correct: bool,
    pub correction_rounds: usize,
}

impl DoubleCheckConfig {
    pub fn effective_reasoning_mode(&self, primary_mode: ReasoningMode) -> ReasoningMode {
        if let Some(explicit) = self.reasoning_mode {
            explicit
        } else if self.provider.is_some() || self.model.is_some() {
            ReasoningMode::Auto
        } else {
            primary_mode
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderRuntimeConfig {
    pub timeout_seconds: u64,
    pub provider_max_attempts: usize,
    pub validation_max_attempts: usize,
    pub retry_after_policy: RetryAfterPolicy,
    pub max_backoff_seconds: u64,
    pub reasoning_mode: ReasoningMode,
    pub model_context_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub batch_max_output_tokens: Option<u32>,
    pub json_mode: JsonMode,
    pub max_idle_per_host: usize,
}

/// Explicit reasoning / thinking control forwarded to supported providers.
///
/// * `Auto` omits any reasoning/thinking field and inherits the upstream default.
/// * `Off` explicitly suppresses reasoning (`thinking.type = "disabled"` on
///   DeepSeek, `reasoning.enabled = false` on OpenRouter,
///   `reasoning_effort = "none"` on OpenAI).
/// * `On` explicitly enables reasoning at the provider's default effort
///   (`thinking.type = "enabled"` on DeepSeek, `reasoning.enabled = true` on
///   OpenRouter, `reasoning_effort = "medium"` on OpenAI).
/// * `Low`, `Medium`, and `High` explicitly enable reasoning with that effort
///   on OpenRouter (`reasoning.effort`) and OpenAI (`reasoning_effort`), and
///   send `thinking.type = "enabled"` on DeepSeek.
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ReasoningMode {
    #[default]
    Auto,
    Off,
    On,
    Low,
    Medium,
    High,
}

impl ReasoningMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Auto => "auto",
            Self::Off => "off",
            Self::On => "on",
            Self::Low => "low",
            Self::Medium => "medium",
            Self::High => "high",
        }
    }

    pub fn is_disabled(self) -> bool {
        matches!(self, Self::Off)
    }

    pub fn is_enabled(self) -> bool {
        matches!(self, Self::On | Self::Low | Self::Medium | Self::High)
    }

    pub fn from_thinking_disabled(thinking_disabled: bool) -> Self {
        if thinking_disabled {
            Self::Off
        } else {
            Self::Auto
        }
    }
}

#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum JsonMode {
    Auto,
    ResponseFormat,
    PromptOnly,
}

/// Whether sliding-context injection considers all prior segments or only
/// those in the same chapter. Chapter scope keeps concurrency high; book
/// scope serializes across the whole document.
#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ContextScope {
    #[default]
    Chapter,
    Book,
}

impl ContextScope {
    pub fn as_str(self) -> &'static str {
        match self {
            ContextScope::Chapter => "chapter",
            ContextScope::Book => "book",
        }
    }
}

/// Resolve one request's output-token allowance.
///
/// `computed` is a planning preference and is raised to a 256-token floor.
/// The context remainder (window minus the estimated prompt minus 256 tokens
/// of headroom) and an explicit `user_cap` are ceilings: the floor never
/// raises the result past either, so a full window yields `0` and a 128-token
/// cap yields `128`. Callers must treat `0` as "no room to request output".
pub fn cap_output_tokens(
    computed: u32,
    estimated_prompt_tokens: usize,
    model_context_tokens: Option<u32>,
    user_cap: Option<u32>,
) -> u32 {
    // The planning floor is a preference; explicit limits remain ceilings.
    let mut out = computed.max(256);

    if let Some(context) = model_context_tokens {
        let prompt = u32::try_from(estimated_prompt_tokens).unwrap_or(u32::MAX);
        let remaining = context.saturating_sub(prompt);
        out = out.min(remaining.saturating_sub(256));
    }

    if let Some(cap) = user_cap {
        out = out.min(cap);
    }

    out
}

#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProviderPreset {
    Auto,
    OpenRouterFree,
    OpenRouterPaidFast,
    DeepSeekFree,
    DeepSeekPaid,
    GeminiFlashLite,
    LocalOllama,
    LocalLlamacpp,
    Custom,
}

impl ProviderPreset {
    pub fn resolve(self) -> Option<ProviderPresetResolved> {
        match self {
            ProviderPreset::Auto | ProviderPreset::Custom => None,
            ProviderPreset::OpenRouterFree => Some(ProviderPresetResolved {
                endpoint: ModelEndpoint {
                    provider: "openrouter".to_string(),
                    model: "google/gemini-2.5-flash-lite".to_string(),
                    base_url: Some("https://openrouter.ai/api/v1".to_string()),
                    api_key_env: Some("OPENROUTER_API_KEY".to_string()),
                },
                runtime: ProviderPresetRuntimeOverrides {
                    scheduler_concurrency: Some(2),
                    provider_max_attempts: Some(1),
                    validation_max_attempts: Some(1),
                    retry_after_policy: Some(RetryAfterPolicy::RespectHeader),
                    max_backoff_seconds: Some(90),
                    timeout_seconds: Some(180),
                    batch_enabled: Some(true),
                    batch_target_tokens: Some(6_000),
                    batch_max_items: Some(48),
                    compact_prompts: Some(true),
                    adaptive_concurrency: Some(true),
                    reasoning_mode: Some(ReasoningMode::Off),
                    json_mode: Some(JsonMode::Auto),
                    max_idle_per_host: Some(8),
                    ..Default::default()
                },
            }),
            ProviderPreset::OpenRouterPaidFast => Some(ProviderPresetResolved {
                endpoint: ModelEndpoint {
                    provider: "openrouter".to_string(),
                    model: "google/gemini-2.5-flash".to_string(),
                    base_url: Some("https://openrouter.ai/api/v1".to_string()),
                    api_key_env: Some("OPENROUTER_API_KEY".to_string()),
                },
                runtime: ProviderPresetRuntimeOverrides {
                    scheduler_concurrency: Some(32),
                    provider_max_attempts: Some(1),
                    validation_max_attempts: Some(1),
                    retry_after_policy: Some(RetryAfterPolicy::JitteredExponential),
                    max_backoff_seconds: Some(15),
                    timeout_seconds: Some(120),
                    batch_enabled: Some(true),
                    batch_target_tokens: Some(16_000),
                    batch_max_items: Some(128),
                    adaptive_batch_sizing: Some(true),
                    compact_prompts: Some(true),
                    adaptive_concurrency: Some(true),
                    reasoning_mode: Some(ReasoningMode::Off),
                    json_mode: Some(JsonMode::Auto),
                    max_idle_per_host: Some(64),
                    ..Default::default()
                },
            }),
            ProviderPreset::DeepSeekFree => Some(ProviderPresetResolved {
                endpoint: ModelEndpoint {
                    provider: "deepseek".to_string(),
                    model: "deepseek-v4-flash".to_string(),
                    base_url: Some("https://api.deepseek.com/v1".to_string()),
                    api_key_env: Some("DEEPSEEK_API_KEY".to_string()),
                },
                runtime: ProviderPresetRuntimeOverrides {
                    scheduler_concurrency: Some(1),
                    provider_max_attempts: Some(1),
                    validation_max_attempts: Some(1),
                    retry_after_policy: Some(RetryAfterPolicy::RespectHeader),
                    max_backoff_seconds: Some(120),
                    timeout_seconds: Some(240),
                    batch_enabled: Some(true),
                    batch_target_tokens: Some(4_000),
                    batch_max_items: Some(32),
                    compact_prompts: Some(true),
                    adaptive_concurrency: Some(false),
                    reasoning_mode: Some(ReasoningMode::Off),
                    json_mode: Some(JsonMode::Auto),
                    max_idle_per_host: Some(4),
                    ..Default::default()
                },
            }),
            ProviderPreset::DeepSeekPaid => Some(ProviderPresetResolved {
                endpoint: ModelEndpoint {
                    provider: "deepseek".to_string(),
                    model: "deepseek-v4-flash".to_string(),
                    base_url: Some("https://api.deepseek.com/v1".to_string()),
                    api_key_env: Some("DEEPSEEK_API_KEY".to_string()),
                },
                runtime: ProviderPresetRuntimeOverrides {
                    scheduler_concurrency: Some(8),
                    provider_max_attempts: Some(2),
                    validation_max_attempts: Some(1),
                    retry_after_policy: Some(RetryAfterPolicy::JitteredExponential),
                    max_backoff_seconds: Some(30),
                    timeout_seconds: Some(180),
                    batch_enabled: Some(true),
                    batch_target_tokens: Some(12_000),
                    batch_max_items: Some(96),
                    adaptive_batch_sizing: Some(true),
                    compact_prompts: Some(true),
                    adaptive_concurrency: Some(true),
                    reasoning_mode: Some(ReasoningMode::Off),
                    json_mode: Some(JsonMode::Auto),
                    max_idle_per_host: Some(16),
                    ..Default::default()
                },
            }),
            ProviderPreset::GeminiFlashLite => Some(ProviderPresetResolved {
                endpoint: ModelEndpoint {
                    provider: "openrouter".to_string(),
                    model: "google/gemini-2.5-flash-lite".to_string(),
                    base_url: Some("https://openrouter.ai/api/v1".to_string()),
                    api_key_env: Some("OPENROUTER_API_KEY".to_string()),
                },
                runtime: ProviderPresetRuntimeOverrides {
                    scheduler_concurrency: Some(40),
                    provider_max_attempts: Some(1),
                    validation_max_attempts: Some(1),
                    retry_after_policy: Some(RetryAfterPolicy::JitteredExponential),
                    max_backoff_seconds: Some(15),
                    timeout_seconds: Some(120),
                    batch_enabled: Some(true),
                    batch_target_tokens: Some(20_000),
                    batch_max_items: Some(160),
                    adaptive_batch_sizing: Some(true),
                    compact_prompts: Some(true),
                    adaptive_concurrency: Some(true),
                    reasoning_mode: Some(ReasoningMode::Off),
                    json_mode: Some(JsonMode::Auto),
                    max_idle_per_host: Some(64),
                    ..Default::default()
                },
            }),
            ProviderPreset::LocalOllama => Some(ProviderPresetResolved {
                endpoint: ModelEndpoint {
                    provider: "openai-compatible".to_string(),
                    model: "qwen2.5:14b".to_string(),
                    base_url: Some("http://localhost:11434/v1".to_string()),
                    api_key_env: Some("OLLAMA_API_KEY".to_string()),
                },
                runtime: ProviderPresetRuntimeOverrides {
                    scheduler_concurrency: Some(1),
                    provider_max_attempts: Some(1),
                    validation_max_attempts: Some(1),
                    retry_after_policy: Some(RetryAfterPolicy::None),
                    timeout_seconds: Some(300),
                    batch_enabled: Some(true),
                    batch_target_tokens: Some(4_000),
                    batch_max_items: Some(24),
                    compact_prompts: Some(true),
                    adaptive_concurrency: Some(false),
                    reasoning_mode: Some(ReasoningMode::Off),
                    json_mode: Some(JsonMode::Auto),
                    max_idle_per_host: Some(2),
                    ..Default::default()
                },
            }),
            ProviderPreset::LocalLlamacpp => Some(ProviderPresetResolved {
                endpoint: ModelEndpoint {
                    provider: "openai-compatible".to_string(),
                    model: "local-model".to_string(),
                    base_url: Some("http://localhost:8080/v1".to_string()),
                    api_key_env: Some("LLAMACPP_API_KEY".to_string()),
                },
                runtime: ProviderPresetRuntimeOverrides {
                    scheduler_concurrency: Some(1),
                    provider_max_attempts: Some(1),
                    validation_max_attempts: Some(1),
                    retry_after_policy: Some(RetryAfterPolicy::None),
                    timeout_seconds: Some(300),
                    batch_enabled: Some(true),
                    batch_target_tokens: Some(4_000),
                    batch_max_items: Some(24),
                    compact_prompts: Some(true),
                    adaptive_concurrency: Some(false),
                    reasoning_mode: Some(ReasoningMode::Off),
                    json_mode: Some(JsonMode::Auto),
                    max_idle_per_host: Some(2),
                    ..Default::default()
                },
            }),
        }
    }

    pub fn endpoint_or_default(self, custom: Option<ModelEndpoint>) -> ModelEndpoint {
        if let Some(resolved) = self.resolve() {
            return resolved.endpoint;
        }
        match self {
            ProviderPreset::Auto => ModelEndpoint {
                provider: "deepseek".to_string(),
                model: "deepseek-v4-flash".to_string(),
                base_url: Some("https://api.deepseek.com/v1".to_string()),
                api_key_env: Some("DEEPSEEK_API_KEY".to_string()),
            },
            ProviderPreset::Custom => custom.unwrap_or_else(|| ModelEndpoint {
                provider: "deepseek".to_string(),
                model: "deepseek-v4-flash".to_string(),
                base_url: Some("https://api.deepseek.com/v1".to_string()),
                api_key_env: Some("DEEPSEEK_API_KEY".to_string()),
            }),
            _ => unreachable!("resolved presets returned above"),
        }
    }
}

#[derive(Debug, Clone)]
pub struct ProviderPresetResolved {
    pub endpoint: ModelEndpoint,
    pub runtime: ProviderPresetRuntimeOverrides,
}

#[derive(Debug, Clone, Default)]
pub struct ProviderPresetRuntimeOverrides {
    pub scheduler_concurrency: Option<usize>,
    pub provider_max_attempts: Option<usize>,
    pub validation_max_attempts: Option<usize>,
    pub retry_after_policy: Option<RetryAfterPolicy>,
    pub max_backoff_seconds: Option<u64>,
    pub timeout_seconds: Option<u64>,
    pub batch_enabled: Option<bool>,
    pub batch_target_tokens: Option<usize>,
    pub batch_max_items: Option<usize>,
    pub adaptive_batch_sizing: Option<bool>,
    pub compact_prompts: Option<bool>,
    pub adaptive_concurrency: Option<bool>,
    pub reasoning_mode: Option<ReasoningMode>,
    pub model_context_tokens: Option<u32>,
    pub max_output_tokens: Option<u32>,
    pub batch_max_output_tokens: Option<u32>,
    pub json_mode: Option<JsonMode>,
    pub max_idle_per_host: Option<usize>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum RetryAfterPolicy {
    RespectHeader,
    JitteredExponential,
    Fixed,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum ProviderErrorKind {
    RateLimit,
    Timeout,
    Server,
    Client,
    InvalidResponse,
    Unknown,
}

#[derive(Debug, Clone, Default, serde::Serialize)]
pub struct ProviderRequestMetric {
    pub request_id: String,
    pub batch_id: Option<String>,
    pub provider: String,
    pub model: String,
    pub profile: String,
    pub items: usize,
    pub estimated_input_tokens: usize,
    pub max_output_tokens: Option<u32>,
    pub input_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub latency_ms: u64,
    pub finish_reason: Option<String>,
    pub status: String,
    pub status_code: Option<u16>,
    pub retry_count: usize,
    pub backoff_ms: u64,
    pub error_kind: Option<ProviderErrorKind>,
}

#[derive(Debug, Clone)]
pub struct ModelEndpoint {
    pub provider: String,
    pub model: String,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
}

#[cfg_attr(feature = "cli", derive(clap::ValueEnum))]
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum FallbackScope {
    Failed,
    NeedsReview,
    FailedAndNeedsReview,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn output_budget_never_exceeds_user_or_context_limit() {
        assert_eq!(cap_output_tokens(2_048, 100, None, Some(128)), 128);
        assert_eq!(cap_output_tokens(2_048, 700, Some(1_200), None), 244);
        assert_eq!(cap_output_tokens(2_048, 700, Some(1_200), Some(100)), 100);
        assert_eq!(cap_output_tokens(2_048, 1_200, Some(1_200), None), 0);
        assert_eq!(cap_output_tokens(2_048, usize::MAX, Some(1_200), None), 0);
        assert_eq!(cap_output_tokens(10, 100, None, None), 256);
    }

    #[test]
    fn openrouter_paid_fast_preset_sets_runtime_overrides() {
        let resolved = ProviderPreset::OpenRouterPaidFast
            .resolve()
            .expect("preset should resolve");
        assert_eq!(resolved.endpoint.provider, "openrouter");
        assert_eq!(resolved.runtime.scheduler_concurrency, Some(32));
        assert_eq!(resolved.runtime.provider_max_attempts, Some(1));
        assert_eq!(resolved.runtime.batch_target_tokens, Some(16_000));
        assert_eq!(resolved.runtime.adaptive_batch_sizing, Some(true));
        assert_eq!(resolved.runtime.max_idle_per_host, Some(64));
    }

    #[test]
    fn openrouter_free_preset_uses_low_concurrency_and_respect_retry_after() {
        let resolved = ProviderPreset::OpenRouterFree
            .resolve()
            .expect("preset should resolve");
        assert_eq!(resolved.runtime.scheduler_concurrency, Some(2));
        assert_eq!(resolved.runtime.provider_max_attempts, Some(1));
        assert_eq!(
            resolved.runtime.retry_after_policy,
            Some(RetryAfterPolicy::RespectHeader)
        );
        assert_eq!(resolved.runtime.max_idle_per_host, Some(8));
    }

    #[test]
    fn local_presets_use_openai_compatible_loopback_endpoints() {
        let ollama = ProviderPreset::LocalOllama
            .resolve()
            .expect("Ollama preset should resolve");
        assert_eq!(ollama.endpoint.provider, "openai-compatible");
        assert_eq!(
            ollama.endpoint.base_url.as_deref(),
            Some("http://localhost:11434/v1")
        );
        assert_eq!(
            ollama.endpoint.api_key_env.as_deref(),
            Some("OLLAMA_API_KEY")
        );
        assert_eq!(ollama.runtime.scheduler_concurrency, Some(1));

        let llamacpp = ProviderPreset::LocalLlamacpp
            .resolve()
            .expect("llama.cpp preset should resolve");
        assert_eq!(llamacpp.endpoint.provider, "openai-compatible");
        assert_eq!(
            llamacpp.endpoint.base_url.as_deref(),
            Some("http://localhost:8080/v1")
        );
        assert_eq!(
            llamacpp.endpoint.api_key_env.as_deref(),
            Some("LLAMACPP_API_KEY")
        );
    }

    #[test]
    fn deepseek_translation_presets_disable_thinking() {
        for preset in [ProviderPreset::DeepSeekFree, ProviderPreset::DeepSeekPaid] {
            let resolved = preset.resolve().expect("preset should resolve");
            assert_eq!(
                resolved.runtime.reasoning_mode,
                Some(ReasoningMode::Off),
                "translation presets should reserve output tokens for translated prose"
            );
        }
    }

    #[test]
    fn reasoning_mode_helpers_match_wire_semantics() {
        assert!(!ReasoningMode::Auto.is_disabled());
        assert!(!ReasoningMode::Auto.is_enabled());
        assert!(ReasoningMode::Off.is_disabled());
        assert!(!ReasoningMode::Off.is_enabled());
        for mode in [
            ReasoningMode::On,
            ReasoningMode::Low,
            ReasoningMode::Medium,
            ReasoningMode::High,
        ] {
            assert!(!mode.is_disabled(), "{mode:?}");
            assert!(mode.is_enabled(), "{mode:?}");
        }
        assert_eq!(
            ReasoningMode::from_thinking_disabled(false),
            ReasoningMode::Auto
        );
        assert_eq!(
            ReasoningMode::from_thinking_disabled(true),
            ReasoningMode::Off
        );
    }

    #[test]
    fn runtime_config_event_includes_provider_preset_values() {
        let event = crate::ProgressEvent::RuntimeConfigResolved {
            profile: "v1_fast".to_string(),
            provider_preset: Some("OpenRouterPaidFast".to_string()),
            provider: "openrouter".to_string(),
            model: "google/gemini-2.5-flash".to_string(),
            concurrency: 32,
            max_attempts: 1,
            provider_max_attempts: 1,
            validation_max_attempts: 1,
            retry_after_policy: "JitteredExponential".to_string(),
            max_backoff_seconds: 15,
            timeout_seconds: 120,
            batch_enabled: true,
            batch_target_tokens: 16_000,
            batch_max_items: 128,
            adaptive_batch_sizing: true,
            adaptive_concurrency: true,
            compact_prompts: true,
            thinking_disabled: true,
            reasoning_mode: Some(ReasoningMode::Off),
            json_mode: "Auto".to_string(),
            model_context_tokens: None,
            max_output_tokens: None,
            batch_max_output_tokens: None,
            timestamp_ms: 0,
        };
        match event {
            crate::ProgressEvent::RuntimeConfigResolved {
                provider_preset,
                batch_target_tokens,
                adaptive_batch_sizing,
                provider_max_attempts,
                ..
            } => {
                assert_eq!(provider_preset.as_deref(), Some("OpenRouterPaidFast"));
                assert_eq!(batch_target_tokens, 16_000);
                assert!(adaptive_batch_sizing);
                assert_eq!(provider_max_attempts, 1);
            }
            _ => unreachable!("constructed runtime event"),
        }
    }

    #[test]
    fn v1_fast_uses_single_provider_attempt() {
        let settings = TranslationProfile::V1Fast.resolve();
        assert_eq!(settings.scheduler.max_attempts, 1);
        assert_eq!(settings.provider.provider_max_attempts, 1);
        assert_eq!(settings.provider.validation_max_attempts, 1);
        assert!(settings.batch.repair_invalid_items);
        assert!(settings.adaptive_concurrency);
        assert!(settings.batch.adaptive_sizing);
    }
}

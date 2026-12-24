use super::*;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/options", get(dashboard_options))
        .route("/api/providers", get(provider_status))
        .route("/api/providers/models", post(provider_models))
}

async fn dashboard_options() -> Json<DashboardOptions> {
    Json(dashboard_options_payload())
}

/// Report which providers already have a usable key — either remembered in this
/// session or present in the server's environment — so the UI only prompts when
/// a key is actually needed. Never returns key material.
async fn provider_status(
    State(state): State<AppState>,
) -> Result<Json<serde_json::Value>, AppError> {
    let remembered = lock_keys(&state)?;
    let mut status = serde_json::Map::new();
    for (provider, env) in PROVIDER_KEY_ENVS {
        let configured = remembered.contains_key(*provider)
            || std::env::var(env).map(|v| !v.is_empty()).unwrap_or(false);
        status.insert((*provider).to_string(), json!(configured));
    }
    for (provider, env) in AUDIO_PROVIDER_KEY_ENVS {
        let configured = remembered.contains_key(&format!("audio:{provider}"))
            || std::env::var(env)
                .map(|value| !value.is_empty())
                .unwrap_or(false);
        status.insert(format!("audio:{provider}"), json!(configured));
    }
    Ok(Json(serde_json::Value::Object(status)))
}

/// One translation-provider chip in the dashboard form, sourced from
/// [`bookforge_core::providers::PROVIDER_ENDPOINT_DEFAULTS`] wherever the
/// core registry carries the truth (base-URL requirement, key requirement,
/// default model) so this list cannot drift from doctor/plan/estimate tooling
/// that already consults it. Curated model lists remain local to the UI.
fn provider_option(
    id: &'static str,
    label: &'static str,
    models: &'static [&'static str],
    fallback_default_model: &'static str,
) -> ProviderOption {
    let defaults = bookforge_core::providers::provider_defaults(id);
    let registered = defaults.is_some();
    ProviderOption {
        id,
        label,
        models,
        // Registry-backed providers publish their default there; entries the
        // registry deliberately does not own keep their curated UI default.
        default_model: defaults
            .and_then(|defaults| defaults.default_model)
            .unwrap_or(fallback_default_model),
        requires_base_url: matches!(defaults, Some(defaults) if defaults.base_url.is_none()),
        requires_key: registered,
    }
}

pub(super) fn dashboard_options_payload() -> DashboardOptions {
    let language_tags = LANGUAGE_OPTIONS
        .iter()
        .map(|label| (*label, bookforge_epub::epub_language_tag(label)))
        .collect();
    DashboardOptions {
        version: env!("CARGO_PKG_VERSION"),
        revision: option_env!("BOOKFORGE_REVISION"),
        languages: LANGUAGE_OPTIONS,
        language_tags,
        providers: vec![
            provider_option("mock", "mock (offline test)", MOCK_MODELS, "mock-identity"),
            provider_option("deepseek", "deepseek", DEEPSEEK_MODELS, "deepseek-v4-flash"),
            provider_option(
                "openrouter",
                "openrouter",
                OPENROUTER_MODELS,
                "openrouter/auto",
            ),
            provider_option(
                "anthropic",
                "Anthropic (Claude)",
                ANTHROPIC_MODELS,
                "claude-sonnet-4-5",
            ),
            provider_option("gemini", "Google Gemini", GEMINI_MODELS, "gemini-2.5-flash"),
            provider_option(
                "openai-compatible",
                "openai-compatible",
                OPENAI_COMPATIBLE_MODELS,
                "gpt-4o-mini",
            ),
        ],
        audio_providers: vec![
            AudioProviderOption {
                id: "mock",
                label: "mock (offline test)",
                models: AUDIO_MOCK_MODELS,
                default_model: "mock-silence",
                default_voice: "mock",
                formats: &["wav"],
                default_format: "wav",
                requires_voice: false,
                requires_key: false,
                supports_auto_model: false,
                supports_instructions: false,
                supports_speed: true,
                supports_text_normalization: text_normalization_supported("mock"),
                max_chars: 40_000,
                model_max_chars: BTreeMap::new(),
            },
            AudioProviderOption {
                id: "openai",
                label: "OpenAI-compatible",
                models: AUDIO_OPENAI_MODELS,
                default_model: "gpt-4o-mini-tts",
                default_voice: "alloy",
                formats: &["mp3", "opus", "aac", "flac", "wav", "pcm"],
                default_format: "mp3",
                requires_voice: false,
                requires_key: true,
                supports_auto_model: false,
                supports_instructions: true,
                supports_speed: true,
                supports_text_normalization: text_normalization_supported("openai"),
                max_chars: 4_096,
                model_max_chars: BTreeMap::new(),
            },
            AudioProviderOption {
                id: "gemini",
                label: "Gemini TTS",
                models: AUDIO_GEMINI_MODELS,
                default_model: "gemini-3.1-flash-tts-preview",
                default_voice: "Kore",
                formats: &["wav", "pcm"],
                default_format: "wav",
                requires_voice: false,
                requires_key: true,
                supports_auto_model: false,
                supports_instructions: true,
                supports_speed: false,
                supports_text_normalization: text_normalization_supported("gemini"),
                max_chars: 4_096,
                model_max_chars: BTreeMap::new(),
            },
            AudioProviderOption {
                id: "elevenlabs",
                label: "ElevenLabs",
                models: AUDIO_ELEVENLABS_MODELS,
                default_model: "",
                default_voice: "",
                formats: &["mp3", "opus", "wav", "pcm"],
                default_format: "mp3",
                requires_voice: true,
                requires_key: true,
                supports_auto_model: true,
                supports_instructions: false,
                supports_speed: true,
                supports_text_normalization: text_normalization_supported("elevenlabs"),
                max_chars: bookforge_audio::elevenlabs_model_max_input_chars(
                    "eleven_multilingual_v2",
                ),
                model_max_chars: AUDIO_ELEVENLABS_MODELS
                    .iter()
                    .map(|model| {
                        (
                            *model,
                            bookforge_audio::elevenlabs_model_max_input_chars(model),
                        )
                    })
                    .collect(),
            },
        ],
        ffmpeg_available: bookforge_audio::ffmpeg_available(),
    }
}

#[derive(Serialize)]
pub(super) struct DashboardOptions {
    pub(super) version: &'static str,
    pub(super) revision: Option<&'static str>,
    pub(super) languages: &'static [&'static str],
    pub(super) language_tags: BTreeMap<&'static str, String>,
    pub(super) providers: Vec<ProviderOption>,
    pub(super) audio_providers: Vec<AudioProviderOption>,
    ffmpeg_available: bool,
}

#[derive(Serialize)]
pub(super) struct ProviderOption {
    pub(super) id: &'static str,
    label: &'static str,
    pub(super) models: &'static [&'static str],
    pub(super) default_model: &'static str,
    pub(super) requires_base_url: bool,
    pub(super) requires_key: bool,
}

#[derive(Serialize)]
pub(super) struct AudioProviderOption {
    pub(super) id: &'static str,
    label: &'static str,
    pub(super) models: &'static [&'static str],
    pub(super) default_model: &'static str,
    pub(super) default_voice: &'static str,
    pub(super) formats: &'static [&'static str],
    default_format: &'static str,
    pub(super) requires_voice: bool,
    requires_key: bool,
    pub(super) supports_auto_model: bool,
    pub(super) supports_instructions: bool,
    pub(super) supports_speed: bool,
    /// Wave-wired capability from the provider feature matrix (single source
    /// of truth shared with synthesis), served so the browser shows the
    /// text-normalization control only where it can actually be honored.
    pub(super) supports_text_normalization: bool,
    pub(super) max_chars: usize,
    /// Per-model input ceilings, so the browser never keeps its own copy of a
    /// provider's limits. Empty when every model shares `max_chars`.
    pub(super) model_max_chars: BTreeMap<&'static str, usize>,
}

fn text_normalization_supported(provider_id: &str) -> bool {
    bookforge_audio::feature_set_for_id(provider_id)
        .is_some_and(|features| features.text_normalization)
}

// ---------------------------------------------------------------------------
// Live provider model catalog discovery (`POST /api/providers/models`)
// ---------------------------------------------------------------------------

const PROVIDER_MODELS_CACHE_TTL: Duration = Duration::from_secs(5 * 60);
const PROVIDER_MODELS_CACHE_MAX_ENTRIES: usize = 16;
const PROVIDER_MODELS_TIMEOUT: Duration = Duration::from_secs(10);
const PROVIDER_MODELS_CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const PROVIDER_MODELS_MAX_BODY_BYTES: usize = 4 * 1024 * 1024;
const PROVIDER_MODELS_MAX_ITEMS: usize = 1500;

#[derive(Deserialize)]
struct ProviderModelsRequest {
    provider: String,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    refresh: bool,
}

#[derive(Clone, Debug, Serialize)]
pub(super) struct ProviderModelItem {
    pub(super) id: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) name: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) owned_by: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) context_length: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) input_per_million_usd: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub(super) output_per_million_usd: Option<f64>,
    pub(super) curated: bool,
}

#[derive(Serialize)]
struct ProviderModelsResponse {
    provider: String,
    source: &'static str,
    live_count: usize,
    fetched_at_ms: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    note: Option<String>,
    models: Vec<ProviderModelItem>,
}

enum LiveModelsFetchError {
    Unauthorized,
    Unavailable,
}

async fn provider_models(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(req): Json<ProviderModelsRequest>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }

    let provider = req.provider.trim().to_ascii_lowercase();
    if provider != "mock" && provider_key_env(&provider).is_none() {
        return Ok(bad_request("unsupported provider"));
    }

    let curated = curated_provider_models(&provider);
    if provider == "mock" {
        return Ok(Json(ProviderModelsResponse {
            provider,
            source: "built-in",
            live_count: 0,
            fetched_at_ms: now_ms(),
            note: None,
            models: curated,
        })
        .into_response());
    }

    let endpoint = match resolve_models_endpoint(&state, &provider, req.base_url.as_deref()) {
        Ok(Some(url)) => url,
        Ok(None) => {
            return Ok(Json(ProviderModelsResponse {
                provider,
                source: "curated",
                live_count: 0,
                fetched_at_ms: now_ms(),
                note: Some(
                    "Enter an https:// base URL to fetch live models from this endpoint."
                        .to_string(),
                ),
                models: curated,
            })
            .into_response());
        }
        Err(message) => return Ok(bad_request(message)),
    };

    let bearer = resolve_transient_provider_credential(&state, &provider, req.api_key.as_deref())?;
    let authenticated = bearer.is_some();

    if matches!(provider.as_str(), "deepseek" | "anthropic" | "gemini") && !authenticated {
        let label = match provider.as_str() {
            "deepseek" => "DeepSeek",
            "anthropic" => "Anthropic",
            "gemini" => "Gemini",
            _ => "provider",
        };
        return Ok(Json(ProviderModelsResponse {
            provider,
            source: "curated",
            live_count: 0,
            fetched_at_ms: now_ms(),
            note: Some(format!(
                "Showing curated models — configure or paste a {label} API key and click Refresh to fetch live models."
            )),
            models: curated,
        })
        .into_response());
    }

    let cache_key = ProviderModelsCacheKey {
        provider: provider.clone(),
        endpoint: endpoint.clone(),
        authenticated,
    };

    if !req.refresh
        && let Ok(cache) = state.provider_models_cache.lock()
        && let Some(entry) = cache.get(&cache_key)
        && entry.fetched_at.elapsed() < PROVIDER_MODELS_CACHE_TTL
    {
        return Ok(Json(ProviderModelsResponse {
            provider,
            source: "cached",
            live_count: entry.live_count,
            fetched_at_ms: entry.fetched_at_ms,
            note: None,
            models: entry.models.clone(),
        })
        .into_response());
    }

    match fetch_live_provider_models(&provider, &endpoint, bearer.as_deref()).await {
        Ok(live_models) => {
            let live_count = live_models.len();
            let merged = merge_curated_and_live_models(&provider, curated, live_models);
            let fetched_at_ms = now_ms();
            if let Ok(mut cache) = state.provider_models_cache.lock() {
                if cache.len() >= PROVIDER_MODELS_CACHE_MAX_ENTRIES {
                    cache.clear();
                }
                cache.insert(
                    cache_key,
                    ProviderModelsCacheEntry {
                        fetched_at: Instant::now(),
                        fetched_at_ms,
                        live_count,
                        models: merged.clone(),
                    },
                );
            }
            Ok(Json(ProviderModelsResponse {
                provider,
                source: "live",
                live_count,
                fetched_at_ms,
                note: None,
                models: merged,
            })
            .into_response())
        }
        Err(err) => {
            let note = match err {
                LiveModelsFetchError::Unauthorized => {
                    "Provider rejected credentials while listing models — check your API key. Showing built-in catalog."
                }
                LiveModelsFetchError::Unavailable => {
                    "Could not reach provider model list — showing built-in catalog."
                }
            };
            Ok(Json(ProviderModelsResponse {
                provider,
                source: "curated",
                live_count: 0,
                fetched_at_ms: now_ms(),
                note: Some(note.to_string()),
                models: curated,
            })
            .into_response())
        }
    }
}

fn resolve_models_endpoint(
    state: &AppState,
    provider: &str,
    supplied_base_url: Option<&str>,
) -> std::result::Result<Option<String>, &'static str> {
    #[cfg(test)]
    if let Some(override_base) = state.provider_models_base_url_override.as_deref() {
        return Ok(Some(format!(
            "{}/models",
            override_base.trim_end_matches('/')
        )));
    }
    #[cfg(not(test))]
    let _ = state;

    match provider {
        "openrouter" | "deepseek" | "anthropic" | "gemini" => {
            let base = bookforge_core::providers::provider_defaults(provider)
                .and_then(|defaults| defaults.base_url)
                .ok_or("unsupported provider")?;
            Ok(Some(format!("{}/models", base.trim_end_matches('/'))))
        }
        "openai-compatible" => {
            let Some(raw) = supplied_base_url.map(str::trim).filter(|s| !s.is_empty()) else {
                return Ok(None);
            };
            if !valid_https_models_base_url(raw) {
                return Err("base URL must use https:// for openai-compatible");
            }
            Ok(Some(format!("{}/models", raw.trim_end_matches('/'))))
        }
        _ => Err("unsupported provider"),
    }
}

fn valid_https_models_base_url(raw: &str) -> bool {
    let Ok(parsed) = reqwest::Url::parse(raw) else {
        return false;
    };
    parsed.scheme() == "https"
        && parsed.host().is_some()
        && parsed.username().is_empty()
        && parsed.password().is_none()
        && parsed.fragment().is_none()
}

fn resolve_transient_provider_credential(
    state: &AppState,
    provider: &str,
    supplied: Option<&str>,
) -> Result<Option<String>> {
    if let Some(value) = supplied.map(str::trim).filter(|s| !s.is_empty()) {
        return Ok(Some(value.to_string()));
    }
    if let Some(value) = lock_keys(state)?.get(provider).cloned() {
        return Ok(Some(value));
    }
    Ok(provider_key_env(provider)
        .and_then(|env_name| std::env::var(env_name).ok())
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty()))
}

fn curated_provider_models(provider: &str) -> Vec<ProviderModelItem> {
    let pricing = bookforge_core::providers::load_pricing(None).ok();
    let preset_ids: &[&str] = match provider {
        "mock" => MOCK_MODELS,
        "deepseek" => DEEPSEEK_MODELS,
        "openrouter" => OPENROUTER_MODELS,
        "anthropic" => ANTHROPIC_MODELS,
        "gemini" => GEMINI_MODELS,
        "openai-compatible" => OPENAI_COMPATIBLE_MODELS,
        _ => &[],
    };

    let mut seen = std::collections::HashSet::new();
    let mut items = Vec::new();

    for &id in preset_ids {
        let lower = id.to_ascii_lowercase();
        if !seen.insert(lower) {
            continue;
        }
        let prices = pricing
            .as_ref()
            .and_then(|catalog| catalog.token_prices(provider, id));
        items.push(ProviderModelItem {
            id: id.to_string(),
            name: None,
            owned_by: owner_from_model_id(provider, id),
            context_length: None,
            input_per_million_usd: prices.map(|p| p.input_per_million),
            output_per_million_usd: prices.map(|p| p.output_per_million),
            curated: true,
        });
    }

    if let Some(catalog) = pricing.as_ref() {
        for (id, prices) in catalog.provider_models(provider) {
            let lower = id.to_ascii_lowercase();
            if !seen.insert(lower) {
                continue;
            }
            items.push(ProviderModelItem {
                id: id.clone(),
                name: None,
                owned_by: owner_from_model_id(provider, &id),
                context_length: None,
                input_per_million_usd: Some(prices.input_per_million),
                output_per_million_usd: Some(prices.output_per_million),
                curated: true,
            });
        }
    }

    items
}

fn owner_from_model_id(provider: &str, id: &str) -> Option<String> {
    if let Some((prefix, _)) = id.split_once('/')
        && !prefix.is_empty()
    {
        return Some(prefix.to_string());
    }
    match provider {
        "deepseek" => Some("deepseek".to_string()),
        "anthropic" => Some("anthropic".to_string()),
        "gemini" => Some("google".to_string()),
        "mock" => Some("mock".to_string()),
        _ => None,
    }
}

async fn fetch_live_provider_models(
    provider: &str,
    endpoint: &str,
    credential: Option<&str>,
) -> std::result::Result<Vec<ProviderModelItem>, LiveModelsFetchError> {
    let client = reqwest::Client::builder()
        .timeout(PROVIDER_MODELS_TIMEOUT)
        .connect_timeout(PROVIDER_MODELS_CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(concat!("bookforge/", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| LiveModelsFetchError::Unavailable)?;

    let mut request = client
        .get(endpoint)
        .header(reqwest::header::ACCEPT, "application/json");
    match provider {
        "anthropic" => {
            request = request.header("anthropic-version", "2023-06-01");
            if let Some(secret) = credential {
                request = request.header("x-api-key", secret);
            }
        }
        "gemini" => {
            // Always send Gemini API keys via header — never as a `?key=` URL query
            // parameter where credentials could leak into logs or error messages.
            if let Some(secret) = credential {
                request = request.header("x-goog-api-key", secret);
            }
        }
        _ => {
            if let Some(secret) = credential {
                request = request.bearer_auth(secret);
            }
        }
    }

    let mut response = request
        .send()
        .await
        .map_err(|_| LiveModelsFetchError::Unavailable)?;

    let status = response.status();
    if status == reqwest::StatusCode::UNAUTHORIZED || status == reqwest::StatusCode::FORBIDDEN {
        return Err(LiveModelsFetchError::Unauthorized);
    }
    if !status.is_success() {
        return Err(LiveModelsFetchError::Unavailable);
    }

    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| LiveModelsFetchError::Unavailable)?
    {
        if body.len().saturating_add(chunk.len()) > PROVIDER_MODELS_MAX_BODY_BYTES {
            return Err(LiveModelsFetchError::Unavailable);
        }
        body.extend_from_slice(&chunk);
    }

    let payload: serde_json::Value =
        serde_json::from_slice(&body).map_err(|_| LiveModelsFetchError::Unavailable)?;
    parse_provider_models_json(provider, &payload).ok_or(LiveModelsFetchError::Unavailable)
}

fn parse_provider_models_json(
    provider: &str,
    payload: &serde_json::Value,
) -> Option<Vec<ProviderModelItem>> {
    // Google Gemini `/v1beta/models` shape:
    // `{ "models": [{ "name": "models/gemini-2.5-flash", "displayName": "...", "inputTokenLimit": 1048576, "supportedGenerationMethods": ["generateContent"] }] }`
    if let Some(gemini_models) = payload.get("models").and_then(|v| v.as_array()) {
        let mut seen = std::collections::HashSet::new();
        let mut parsed = Vec::with_capacity(gemini_models.len().min(PROVIDER_MODELS_MAX_ITEMS));
        for entry in gemini_models {
            if parsed.len() >= PROVIDER_MODELS_MAX_ITEMS {
                break;
            }
            let supports_generate = entry
                .get("supportedGenerationMethods")
                .and_then(|v| v.as_array())
                .is_none_or(|methods| {
                    methods
                        .iter()
                        .any(|m| m.as_str() == Some("generateContent"))
                });
            if !supports_generate {
                continue;
            }
            let Some(raw_name) = entry
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
            else {
                continue;
            };
            let id = raw_name.strip_prefix("models/").unwrap_or(raw_name).trim();
            if id.is_empty() || id.len() > 256 || !seen.insert(id.to_ascii_lowercase()) {
                continue;
            }
            let name = entry
                .get("displayName")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(id))
                .map(str::to_string);
            let context_length = entry
                .get("inputTokenLimit")
                .and_then(|v| v.as_u64())
                .filter(|&len| len > 0);
            parsed.push(ProviderModelItem {
                id: id.to_string(),
                name,
                owned_by: Some("google".to_string()),
                context_length,
                input_per_million_usd: None,
                output_per_million_usd: None,
                curated: false,
            });
        }
        return Some(parsed);
    }

    let raw_list = payload
        .get("data")
        .and_then(|v| v.as_array())
        .or_else(|| payload.as_array())?;

    let mut seen = std::collections::HashSet::new();
    let mut parsed = Vec::with_capacity(raw_list.len().min(PROVIDER_MODELS_MAX_ITEMS));

    for entry in raw_list {
        if parsed.len() >= PROVIDER_MODELS_MAX_ITEMS {
            break;
        }
        let Some(id) = entry
            .get("id")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && s.len() <= 256)
        else {
            continue;
        };
        if !seen.insert(id.to_ascii_lowercase()) {
            continue;
        }

        let name = entry
            .get("name")
            .or_else(|| entry.get("display_name"))
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case(id))
            .map(str::to_string);
        let owned_by = entry
            .get("owned_by")
            .and_then(|v| v.as_str())
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_string)
            .or_else(|| {
                id.split_once('/')
                    .map(|(prefix, _)| prefix.to_string())
                    .filter(|s| !s.is_empty())
            })
            .or_else(|| owner_from_model_id(provider, id));
        let context_length = entry
            .get("context_length")
            .and_then(|v| v.as_u64())
            .or_else(|| {
                entry
                    .get("top_provider")
                    .and_then(|tp| tp.get("context_length"))
                    .and_then(|v| v.as_u64())
            })
            .filter(|&len| len > 0);

        let pricing_obj = entry.get("pricing");
        let input_per_million_usd = pricing_obj
            .and_then(|p| p.get("prompt"))
            .and_then(parse_per_token_usd_to_per_million);
        let output_per_million_usd = pricing_obj
            .and_then(|p| p.get("completion"))
            .and_then(parse_per_token_usd_to_per_million);

        parsed.push(ProviderModelItem {
            id: id.to_string(),
            name,
            owned_by,
            context_length,
            input_per_million_usd,
            output_per_million_usd,
            curated: false,
        });
    }

    Some(parsed)
}

fn parse_per_token_usd_to_per_million(value: &serde_json::Value) -> Option<f64> {
    let per_token = match value {
        serde_json::Value::String(s) => s.trim().parse::<f64>().ok()?,
        serde_json::Value::Number(n) => n.as_f64()?,
        _ => return None,
    };
    if !per_token.is_finite() || per_token < 0.0 {
        return None;
    }
    let per_million = (per_token * 1_000_000.0 * 10_000.0).round() / 10_000.0;
    Some(per_million)
}

fn merge_curated_and_live_models(
    provider: &str,
    curated: Vec<ProviderModelItem>,
    live: Vec<ProviderModelItem>,
) -> Vec<ProviderModelItem> {
    let pricing = bookforge_core::providers::load_pricing(None).ok();
    let mut live_by_id: HashMap<String, ProviderModelItem> = HashMap::with_capacity(live.len());
    for item in live {
        live_by_id.insert(item.id.to_ascii_lowercase(), item);
    }

    let mut result = Vec::with_capacity(curated.len() + live_by_id.len());
    let mut emitted = std::collections::HashSet::new();

    // Curated & bundled favorites appear first in deterministic order, enriched
    // with any live metadata (display name, context length, live price).
    for mut preset in curated {
        let key = preset.id.to_ascii_lowercase();
        if let Some(live_item) = live_by_id.remove(&key) {
            preset.name = live_item.name.or(preset.name);
            preset.owned_by = live_item.owned_by.or(preset.owned_by);
            preset.context_length = live_item.context_length.or(preset.context_length);
            preset.input_per_million_usd = live_item
                .input_per_million_usd
                .or(preset.input_per_million_usd);
            preset.output_per_million_usd = live_item
                .output_per_million_usd
                .or(preset.output_per_million_usd);
        }
        emitted.insert(key);
        result.push(preset);
    }

    // Remaining live models sorted alphabetically by id, backfilling pricing from
    // the bundled catalog when the provider's /models response omits it.
    let mut remaining: Vec<ProviderModelItem> = live_by_id
        .into_values()
        .filter(|item| !emitted.contains(&item.id.to_ascii_lowercase()))
        .map(|mut item| {
            if (item.input_per_million_usd.is_none() || item.output_per_million_usd.is_none())
                && let Some(prices) = pricing
                    .as_ref()
                    .and_then(|catalog| catalog.token_prices(provider, &item.id))
            {
                item.input_per_million_usd
                    .get_or_insert(prices.input_per_million);
                item.output_per_million_usd
                    .get_or_insert(prices.output_per_million);
            }
            item
        })
        .collect();
    remaining.sort_by_key(|a| a.id.to_ascii_lowercase());
    result.extend(remaining);
    result
}

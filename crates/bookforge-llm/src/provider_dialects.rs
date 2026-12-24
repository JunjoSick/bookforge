//! Wire protocol adapters for direct provider APIs sharing the resilient HTTP
//! transport, retry/backoff, cancellation, and wire-attempt ledger of
//! [`crate::OpenAiCompatibleProvider`].
//!
//! Supporting `OpenAiCompatible`, native `Anthropic` Messages API (with
//! ephemeral system prompt caching and extended thinking), and native Google
//! `Gemini` GenerateContent API (with native JSON MIME mode, header-based API
//! key auth, and `thinkingConfig`) through one small dialect abstraction keeps
//! transport, cancellation, and accounting invariants in a single place.

use bookforge_core::ReasoningMode;
use serde_json::{Value, json};

use crate::{CompletionRequest, FinishReason, LlmError, OpenAiCompatibleConfig, ResponseFormat};

pub const ANTHROPIC_API_VERSION: &str = "2023-06-01";
const DEFAULT_ANTHROPIC_MAX_TOKENS: u32 = 8_192;
const DEFAULT_ANTHROPIC_THINKING_MAX_TOKENS: u32 = 16_384;

/// Native wire protocol spoken by an HTTP LLM endpoint.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WireDialect {
    #[default]
    OpenAiCompatible,
    Anthropic,
    Gemini,
}

impl WireDialect {
    /// Infer the wire protocol from the canonical provider host or API key env.
    pub fn infer(base_url: &str, api_key_env: &str) -> Self {
        let host = reqwest::Url::parse(base_url)
            .ok()
            .and_then(|url| url.host_str().map(str::to_ascii_lowercase));
        match host.as_deref() {
            Some("api.anthropic.com") => return Self::Anthropic,
            Some("generativelanguage.googleapis.com") => return Self::Gemini,
            _ => {}
        }
        match api_key_env {
            "ANTHROPIC_API_KEY" => Self::Anthropic,
            "GEMINI_API_KEY" => Self::Gemini,
            _ => Self::OpenAiCompatible,
        }
    }

    /// Resolve the request URL for this dialect and model.
    pub fn endpoint_url(self, base_url: &str, model: &str) -> String {
        let trimmed = base_url.trim_end_matches('/');
        match self {
            Self::OpenAiCompatible => format!("{trimmed}/chat/completions"),
            Self::Anthropic => {
                if trimmed.ends_with("/messages") {
                    trimmed.to_string()
                } else {
                    format!("{trimmed}/messages")
                }
            }
            Self::Gemini => {
                let clean_model = model.trim().strip_prefix("models/").unwrap_or(model.trim());
                format!("{trimmed}/models/{clean_model}:generateContent")
            }
        }
    }

    /// Attach dialect-specific authentication and protocol headers.
    ///
    /// Note: Gemini credentials are sent exclusively via the `x-goog-api-key`
    /// header (never as a URL query parameter) so secrets cannot appear in
    /// transport error messages or URL logs.
    pub fn apply_auth(
        self,
        mut builder: reqwest::RequestBuilder,
        credential: Option<&str>,
    ) -> reqwest::RequestBuilder {
        match self {
            Self::OpenAiCompatible => {
                if let Some(secret) = credential {
                    builder = builder.bearer_auth(secret);
                }
            }
            Self::Anthropic => {
                builder = builder.header("anthropic-version", ANTHROPIC_API_VERSION);
                if let Some(secret) = credential {
                    builder = builder.header("x-api-key", secret);
                }
            }
            Self::Gemini => {
                if let Some(secret) = credential {
                    builder = builder.header("x-goog-api-key", secret);
                }
            }
        }
        builder
    }

    /// Remove any JSON schema/MIME constraint from a serialized body when an
    /// endpoint rejects structured JSON mode with HTTP 400. Returns `true` if a
    /// field was actually removed.
    pub fn strip_json_mode(self, body: &mut Value) -> bool {
        match self {
            Self::OpenAiCompatible => body
                .as_object_mut()
                .and_then(|o| o.remove("response_format"))
                .is_some(),
            Self::Gemini => body
                .get_mut("generationConfig")
                .and_then(Value::as_object_mut)
                .and_then(|cfg| cfg.remove("responseMimeType"))
                .is_some(),
            Self::Anthropic => false,
        }
    }
}

/// Normalized output extracted from a raw dialect JSON response.
#[derive(Debug, Clone)]
pub(crate) struct ParsedDialectResponse {
    pub content: Option<String>,
    pub finish_reason: FinishReason,
    pub input_tokens: Option<u64>,
    pub input_cached_tokens: Option<u64>,
    pub output_tokens: Option<u64>,
    pub has_reasoning: bool,
}

/// Build an Anthropic Messages API request body with native ephemeral prompt
/// caching on the system prompt and native extended-thinking controls.
pub(crate) fn build_anthropic_body(
    config: &OpenAiCompatibleConfig,
    request: &CompletionRequest,
) -> Value {
    let thinking_budget = anthropic_thinking_budget(config.reasoning_mode);
    let default_cap = if thinking_budget.is_some() {
        DEFAULT_ANTHROPIC_THINKING_MAX_TOKENS
    } else {
        DEFAULT_ANTHROPIC_MAX_TOKENS
    };
    let mut max_tokens = request.max_output_tokens.unwrap_or(default_cap).max(1);

    let mut body = json!({
        "model": config.model,
        "messages": [
            { "role": "user", "content": request.user }
        ]
    });

    if !request.system.trim().is_empty() {
        // Ephemeral prompt caching keeps the shared translation/audit system
        // prompt cached across batches (90% read discount on Anthropic).
        body["system"] = json!([
            {
                "type": "text",
                "text": request.system,
                "cache_control": { "type": "ephemeral" }
            }
        ]);
    }

    if let Some(budget) = thinking_budget {
        // Anthropic requires `max_tokens > budget_tokens` and `budget_tokens >= 1024`,
        // and rejects non-1.0 temperature when extended thinking is enabled.
        let effective_budget = budget.max(1024);
        if max_tokens <= effective_budget {
            max_tokens = effective_budget.saturating_add(4_096);
        }
        body["thinking"] = json!({
            "type": "enabled",
            "budget_tokens": effective_budget
        });
    } else {
        body["temperature"] = json!(request.temperature);
    }

    body["max_tokens"] = json!(max_tokens);
    body
}

fn anthropic_thinking_budget(mode: ReasoningMode) -> Option<u32> {
    match mode {
        ReasoningMode::Auto | ReasoningMode::Off => None,
        ReasoningMode::Low => Some(2_048),
        ReasoningMode::On | ReasoningMode::Medium => Some(6_144),
        ReasoningMode::High => Some(12_288),
    }
}

/// Parse an Anthropic Messages API JSON response into normalized fields.
pub(crate) fn parse_anthropic_response(raw: &Value) -> ParsedDialectResponse {
    let finish_reason = match raw.get("stop_reason").and_then(Value::as_str) {
        Some("end_turn" | "stop_sequence" | "tool_use") => FinishReason::Stop,
        Some("max_tokens") => FinishReason::Length,
        Some("refusal") => FinishReason::ContentFilter,
        _ => FinishReason::Unknown,
    };

    let mut text_parts = Vec::new();
    let mut has_reasoning = false;
    if let Some(blocks) = raw.get("content").and_then(Value::as_array) {
        for block in blocks {
            match block.get("type").and_then(Value::as_str) {
                Some("text") => {
                    if let Some(text) = block.get("text").and_then(Value::as_str) {
                        text_parts.push(text);
                    }
                }
                Some("thinking" | "redacted_thinking") => {
                    has_reasoning = true;
                }
                _ => {}
            }
        }
    }

    let content = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join(""))
    };

    let uncached_in = raw.pointer("/usage/input_tokens").and_then(Value::as_u64);
    let cache_read = raw
        .pointer("/usage/cache_read_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let cache_create = raw
        .pointer("/usage/cache_creation_input_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let input_tokens =
        uncached_in.map(|u| u.saturating_add(cache_read).saturating_add(cache_create));
    let output_tokens = raw.pointer("/usage/output_tokens").and_then(Value::as_u64);

    ParsedDialectResponse {
        content,
        finish_reason,
        input_tokens,
        input_cached_tokens: Some(cache_read),
        output_tokens,
        has_reasoning,
    }
}

/// Build a Google Gemini `generateContent` request body with native system
/// instruction, JSON MIME mode, and `thinkingConfig`.
pub(crate) fn build_gemini_body(
    config: &OpenAiCompatibleConfig,
    request: &CompletionRequest,
    use_json_format: bool,
) -> Value {
    let mut gen_cfg = json!({
        "temperature": request.temperature
    });

    if let Some(max_tokens) = request.max_output_tokens {
        gen_cfg["maxOutputTokens"] = json!(max_tokens.max(1));
    }

    if use_json_format && request.response_format == ResponseFormat::Json {
        gen_cfg["responseMimeType"] = json!("application/json");
    }

    if let Some(budget) = gemini_thinking_budget(&config.model, config.reasoning_mode) {
        gen_cfg["thinkingConfig"] = json!({ "thinkingBudget": budget });
    }

    let mut body = json!({
        "contents": [
            {
                "role": "user",
                "parts": [{ "text": request.user }]
            }
        ],
        "generationConfig": gen_cfg
    });

    if !request.system.trim().is_empty() {
        body["systemInstruction"] = json!({
            "parts": [{ "text": request.system }]
        });
    }

    body
}

fn gemini_thinking_budget(model: &str, mode: ReasoningMode) -> Option<u32> {
    let lower = model.trim().to_ascii_lowercase();
    match mode {
        ReasoningMode::Auto => None,
        ReasoningMode::Off => {
            // Gemini 2.5 Pro does not support budget 0 (it requires thinking);
            // omit thinkingConfig there while cleanly disabling on Flash/Lite.
            if lower.contains("2.5-pro") {
                None
            } else {
                Some(0)
            }
        }
        ReasoningMode::Low => Some(2_048),
        ReasoningMode::On | ReasoningMode::Medium => Some(8_192),
        ReasoningMode::High => Some(16_384),
    }
}

/// Parse a Google Gemini `generateContent` JSON response into normalized fields.
pub(crate) fn parse_gemini_response(raw: &Value) -> ParsedDialectResponse {
    let finish_reason = match raw
        .pointer("/candidates/0/finishReason")
        .and_then(Value::as_str)
    {
        Some("STOP") => FinishReason::Stop,
        Some("MAX_TOKENS") => FinishReason::Length,
        Some("SAFETY" | "RECITATION" | "PROHIBITED_CONTENT" | "BLOCKLIST" | "SPII") => {
            FinishReason::ContentFilter
        }
        _ => FinishReason::Unknown,
    };

    let mut text_parts = Vec::new();
    let mut has_reasoning = false;
    if let Some(parts) = raw
        .pointer("/candidates/0/content/parts")
        .and_then(Value::as_array)
    {
        for part in parts {
            let is_thought = part
                .get("thought")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if is_thought {
                has_reasoning = true;
                continue;
            }
            if let Some(text) = part.get("text").and_then(Value::as_str) {
                text_parts.push(text);
            }
        }
    }

    let content = if text_parts.is_empty() {
        None
    } else {
        Some(text_parts.join(""))
    };

    let input_tokens = raw
        .pointer("/usageMetadata/promptTokenCount")
        .and_then(Value::as_u64);
    let input_cached_tokens = raw
        .pointer("/usageMetadata/cachedContentTokenCount")
        .and_then(Value::as_u64)
        .or(Some(0));
    let candidates_tokens = raw
        .pointer("/usageMetadata/candidatesTokenCount")
        .and_then(Value::as_u64);
    let thoughts_tokens = raw
        .pointer("/usageMetadata/thoughtsTokenCount")
        .and_then(Value::as_u64);
    if thoughts_tokens.is_some_and(|n| n > 0) {
        has_reasoning = true;
    }
    let output_from_total = raw
        .pointer("/usageMetadata/totalTokenCount")
        .and_then(Value::as_u64)
        .zip(input_tokens)
        .map(|(total, prompt)| total.saturating_sub(prompt));
    let output_tokens = match (candidates_tokens, thoughts_tokens) {
        (Some(c), Some(t)) => Some(c.saturating_add(t)),
        (Some(c), None) => output_from_total.map_or(Some(c), |tot| Some(tot.max(c))),
        (None, Some(t)) => Some(t),
        (None, None) => output_from_total,
    };

    ParsedDialectResponse {
        content,
        finish_reason,
        input_tokens,
        input_cached_tokens,
        output_tokens,
        has_reasoning,
    }
}

/// Format an empty-content diagnostic when a non-OpenAI dialect yields no text.
pub(crate) fn dialect_empty_content_error(
    dialect: WireDialect,
    finish_reason: FinishReason,
) -> LlmError {
    let label = match dialect {
        WireDialect::Anthropic => "Anthropic Messages",
        WireDialect::Gemini => "Gemini generateContent",
        WireDialect::OpenAiCompatible => "OpenAI-compatible",
    };
    LlmError::InvalidResponse(format!(
        "{label} response contained no text content (finish_reason={finish_reason:?})"
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{LlmProvider, OpenAiCompatibleProvider, RequestMetadata};
    use bookforge_core::{JsonMode, RetryAfterPolicy};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::TcpListener;

    fn sample_config(
        base_url: &str,
        env: &str,
        model: &str,
        reasoning: ReasoningMode,
    ) -> OpenAiCompatibleConfig {
        OpenAiCompatibleConfig {
            base_url: base_url.to_string(),
            api_key_env: env.to_string(),
            model: model.to_string(),
            timeout_seconds: 15,
            provider_max_attempts: 2,
            reasoning_mode: reasoning,
            retry_after_policy: RetryAfterPolicy::Fixed,
            max_backoff_seconds: 1,
            max_idle_per_host: 2,
            json_mode: JsonMode::Auto,
        }
    }

    fn sample_request() -> CompletionRequest {
        CompletionRequest {
            system: "You are a literary translator.".to_string(),
            user: "Translate: Hello world.".to_string(),
            response_format: ResponseFormat::Json,
            temperature: 0.2,
            max_output_tokens: Some(4096),
            metadata: RequestMetadata::default(),
        }
    }

    #[test]
    fn dialect_inference_and_endpoint_urls_are_exact() {
        assert_eq!(
            WireDialect::infer("https://api.anthropic.com/v1", "ANTHROPIC_API_KEY"),
            WireDialect::Anthropic
        );
        assert_eq!(
            WireDialect::infer(
                "https://generativelanguage.googleapis.com/v1beta",
                "GEMINI_API_KEY"
            ),
            WireDialect::Gemini
        );
        assert_eq!(
            WireDialect::infer("https://api.deepseek.com/v1", "DEEPSEEK_API_KEY"),
            WireDialect::OpenAiCompatible
        );

        assert_eq!(
            WireDialect::Anthropic
                .endpoint_url("https://api.anthropic.com/v1", "claude-sonnet-4-5"),
            "https://api.anthropic.com/v1/messages"
        );
        assert_eq!(
            WireDialect::Gemini.endpoint_url(
                "https://generativelanguage.googleapis.com/v1beta",
                "gemini-2.5-flash"
            ),
            "https://generativelanguage.googleapis.com/v1beta/models/gemini-2.5-flash:generateContent"
        );
    }

    #[test]
    fn anthropic_body_sets_ephemeral_cache_and_thinking_budget() {
        let cfg_std = sample_config(
            "https://api.anthropic.com/v1",
            "ANTHROPIC_API_KEY",
            "claude-sonnet-4-5",
            ReasoningMode::Off,
        );
        let body_std = build_anthropic_body(&cfg_std, &sample_request());
        assert_eq!(body_std["system"][0]["cache_control"]["type"], "ephemeral");
        assert!(body_std.get("temperature").is_some());
        assert!(body_std.get("thinking").is_none());

        let cfg_think = sample_config(
            "https://api.anthropic.com/v1",
            "ANTHROPIC_API_KEY",
            "claude-sonnet-4-5",
            ReasoningMode::High,
        );
        let body_think = build_anthropic_body(&cfg_think, &sample_request());
        assert_eq!(body_think["thinking"]["type"], "enabled");
        assert_eq!(body_think["thinking"]["budget_tokens"], 12_288);
        assert!(body_think["max_tokens"].as_u64().unwrap() > 12_288);
        assert!(body_think.get("temperature").is_none());
    }

    #[test]
    fn anthropic_parser_skips_thinking_blocks_and_accounts_cached_tokens() {
        let raw = json!({
            "content": [
                { "type": "thinking", "thinking": "Internal draft..." },
                { "type": "text", "text": "{\"translation\":\"Ciao mondo.\"}" }
            ],
            "stop_reason": "end_turn",
            "usage": {
                "input_tokens": 100,
                "cache_read_input_tokens": 800,
                "cache_creation_input_tokens": 50,
                "output_tokens": 42
            }
        });
        let parsed = parse_anthropic_response(&raw);
        assert_eq!(
            parsed.content.as_deref(),
            Some("{\"translation\":\"Ciao mondo.\"}")
        );
        assert_eq!(parsed.finish_reason, FinishReason::Stop);
        assert_eq!(parsed.input_tokens, Some(950));
        assert_eq!(parsed.input_cached_tokens, Some(800));
        assert_eq!(parsed.output_tokens, Some(42));
        assert!(parsed.has_reasoning);
    }

    #[test]
    fn gemini_body_and_parser_handle_json_mime_thinking_and_cached_tokens() {
        let cfg = sample_config(
            "https://generativelanguage.googleapis.com/v1beta",
            "GEMINI_API_KEY",
            "gemini-2.5-flash",
            ReasoningMode::Off,
        );
        let mut body = build_gemini_body(&cfg, &sample_request(), true);
        assert_eq!(
            body["generationConfig"]["responseMimeType"],
            "application/json"
        );
        assert_eq!(
            body["generationConfig"]["thinkingConfig"]["thinkingBudget"],
            0
        );
        assert!(WireDialect::Gemini.strip_json_mode(&mut body));
        assert!(body["generationConfig"].get("responseMimeType").is_none());

        let raw = json!({
            "candidates": [{
                "finishReason": "STOP",
                "content": {
                    "parts": [
                        { "text": "chain of thought", "thought": true },
                        { "text": "{\"translation\":\"Ciao mondo.\"}" }
                    ]
                }
            }],
            "usageMetadata": {
                "promptTokenCount": 500,
                "cachedContentTokenCount": 320,
                "candidatesTokenCount": 25,
                "thoughtsTokenCount": 60,
                "totalTokenCount": 585
            }
        });
        let parsed = parse_gemini_response(&raw);
        assert_eq!(
            parsed.content.as_deref(),
            Some("{\"translation\":\"Ciao mondo.\"}")
        );
        assert_eq!(parsed.finish_reason, FinishReason::Stop);
        assert_eq!(parsed.input_tokens, Some(500));
        assert_eq!(parsed.input_cached_tokens, Some(320));
        assert_eq!(parsed.output_tokens, Some(85));
        assert!(parsed.has_reasoning);
    }

    async fn read_full_http_request<S>(stream: &mut S) -> String
    where
        S: tokio::io::AsyncRead + Unpin,
    {
        let mut request = Vec::new();
        let mut scratch = [0u8; 4096];
        loop {
            match stream.read(&mut scratch).await {
                Ok(0) | Err(_) => break,
                Ok(n) => request.extend_from_slice(&scratch[..n]),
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
        String::from_utf8_lossy(&request).to_string()
    }

    #[tokio::test]
    async fn anthropic_and_gemini_dialects_complete_over_loopback_http() {
        // Test 1: Anthropic Messages wire protocol.
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (mut sock, _) = listener.accept().await.unwrap();
            let req_text = read_full_http_request(&mut sock).await;
            let body = r#"{"content":[{"type":"text","text":"{\"ok\":true}"}],"stop_reason":"end_turn","usage":{"input_tokens":20,"cache_read_input_tokens":80,"output_tokens":12}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
            req_text
        });

        let cfg = sample_config(
            &format!("http://{addr}/v1"),
            "ANTHROPIC_API_KEY",
            "claude-sonnet-4-5",
            ReasoningMode::Off,
        );
        let provider = OpenAiCompatibleProvider::new(cfg)
            .unwrap()
            .with_bearer_credential(Some("test-anth-cred".to_string()));
        let res = provider.complete(sample_request()).await.unwrap();
        let captured = server.await.unwrap();
        assert!(captured.starts_with("POST /v1/messages "));
        assert!(
            captured
                .to_ascii_lowercase()
                .contains("x-api-key: test-anth-cred")
        );
        assert!(
            captured
                .to_ascii_lowercase()
                .contains("anthropic-version: 2023-06-01")
        );
        assert_eq!(res.content, r#"{"ok":true}"#);
        assert_eq!(res.input_tokens, Some(100));
        assert_eq!(res.input_cached_tokens, Some(80));
        assert_eq!(res.output_tokens, Some(12));

        // Test 2: Gemini generateContent wire protocol.
        let g_listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let g_addr = g_listener.local_addr().unwrap();
        let g_server = tokio::spawn(async move {
            let (mut sock, _) = g_listener.accept().await.unwrap();
            let req_text = read_full_http_request(&mut sock).await;
            let body = r#"{"candidates":[{"finishReason":"STOP","content":{"parts":[{"text":"{\"ok\":true}"}]}}],"usageMetadata":{"promptTokenCount":60,"cachedContentTokenCount":15,"candidatesTokenCount":10,"totalTokenCount":70}}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = sock.write_all(resp.as_bytes()).await;
            let _ = sock.shutdown().await;
            req_text
        });

        let g_cfg = sample_config(
            &format!("http://{g_addr}/v1beta"),
            "GEMINI_API_KEY",
            "gemini-2.5-flash",
            ReasoningMode::Low,
        );
        let g_provider = OpenAiCompatibleProvider::new(g_cfg)
            .unwrap()
            .with_bearer_credential(Some("test-gem-cred".to_string()));
        let g_res = g_provider.complete(sample_request()).await.unwrap();
        let g_captured = g_server.await.unwrap();
        assert!(
            g_captured.starts_with("POST /v1beta/models/gemini-2.5-flash:generateContent "),
            "unexpected Gemini path: {g_captured}"
        );
        assert!(
            g_captured
                .to_ascii_lowercase()
                .contains("x-goog-api-key: test-gem-cred")
        );
        assert!(
            !g_captured.contains("?key="),
            "Gemini key must never be in URL query"
        );
        assert_eq!(g_res.content, r#"{"ok":true}"#);
        assert_eq!(g_res.input_tokens, Some(60));
        assert_eq!(g_res.input_cached_tokens, Some(15));
        assert_eq!(g_res.output_tokens, Some(10));
    }
}

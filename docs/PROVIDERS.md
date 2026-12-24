# Providers

BookForge supports direct native cloud providers, OpenRouter, custom
OpenAI-compatible endpoints (including local Ollama and llama.cpp), and an
offline `mock` engine.

## Supported Providers

| Provider ID | Wire dialect | Default base URL | Default API key env | Default model |
| --- | --- | --- | --- | --- |
| `deepseek` | OpenAI-compatible (`/chat/completions`) | `https://api.deepseek.com/v1` | `DEEPSEEK_API_KEY` | `deepseek-v4-flash` |
| `openrouter` | OpenAI-compatible (`/chat/completions`) | `https://openrouter.ai/api/v1` | `OPENROUTER_API_KEY` | `openrouter/auto` |
| `anthropic` | Native Anthropic Messages (`/messages`) | `https://api.anthropic.com/v1` | `ANTHROPIC_API_KEY` | `claude-sonnet-4-5` |
| `gemini` | Native Google Gemini (`/models/{model}:generateContent`) | `https://generativelanguage.googleapis.com/v1beta` | `GEMINI_API_KEY` | `gemini-2.5-flash` |
| `openai-compatible` | OpenAI-compatible (`/chat/completions`) | *(requires `--base-url`)* | `OPENAI_API_KEY` | *(requires `--model`)* |
| `local-ollama` / `local-llamacpp` | OpenAI-compatible (via provider preset) | Loopback preset URL | Optional (`OLLAMA_API_KEY` / `LLAMACPP_API_KEY`) | Preset / `--model` |
| `mock` | Offline deterministic test engine | — | None | `mock-identity` |

All networked providers run through the shared `OpenAiCompatibleProvider`
transport paired with a `WireDialect` (`OpenAiCompatible`, `Anthropic`, or
`Gemini` in `crates/bookforge-llm/src/provider_dialects.rs`). Every provider
therefore inherits the same HTTP connection pooling, latency-aware timeouts,
per-wire-send `WireAttemptGuard` accounting, retry-after / 429 / 5xx (including
Anthropic `529 Overloaded`) backoff, body-size caps, and Ctrl+C cancellation
across `translate`, `resume`, `fallback`, `qa`, `double-check`,
`editorial-review`, `bible`, `glossary propose`, and `doctor`.

### Direct Anthropic (Claude)

- **Endpoint & headers:** `POST {base_url}/messages` with `x-api-key` and
  `anthropic-version: 2023-06-01`.
- **Prompt caching:** The shared system prompt block is marked with
  `cache_control: {"type": "ephemeral"}`, and both `cache_read_input_tokens`
  and `cache_creation_input_tokens` are accounted in the job ledger.
- **Extended thinking:** When `--reasoning` is `on`, `low`, `medium`, or
  `high`, BookForge sends `thinking: {"type": "enabled", "budget_tokens": ...}`
  and omits `temperature` as required by the Messages API. Thinking blocks in
  responses are skipped cleanly while their tokens stay counted in billable
  output.

### Direct Google Gemini

- **Endpoint & auth:** `POST {base_url}/models/{model}:generateContent` with
  the API key sent strictly via the `x-goog-api-key` header (never in URL query
  parameters, preventing credential leakage into error strings or logs).
- **Prompting & JSON mode:** Sends `systemInstruction`, sets
  `generationConfig.responseMimeType = "application/json"` when JSON mode is
  active (automatically stripped on HTTP 400 fallback in `Auto` mode), and
  accounts `cachedContentTokenCount` and `thoughtsTokenCount` from
  `usageMetadata`.
- **Thinking control:** Uses `generationConfig.thinkingConfig.thinkingBudget`
  (omitting `thinkingBudget: 0` on `gemini-2.5-pro`, which always thinks).

## Reasoning & Thinking Controls (`--reasoning`)

Use `--reasoning <mode>` on `translate`, `estimate`, `bible`, and
`editorial-review` (and `--double-check-reasoning` on `translate`, or the
**Reasoning / thinking** chip selector in the browser dashboard). Supported
modes are `auto` (default), `off`, `on`, `low`, `medium`, and `high`. The
legacy `--no-thinking` flag remains supported as an alias for `--reasoning off`.

| Provider / host | `auto` | `off` | `on` / `low` / `medium` / `high` |
| --- | --- | --- | --- |
| OpenRouter (`openrouter.ai`) | Omits `reasoning` | `"reasoning": {"enabled": false}` | `{"enabled": true}` or `{"effort": "low"\|"medium"\|"high"}` |
| DeepSeek (`api.deepseek.com`) | Omits `thinking` | `"thinking": {"type": "disabled"}` | `"thinking": {"type": "enabled"}` |
| Anthropic (`api.anthropic.com`) | Omits `thinking` | Omits `thinking` | `"thinking": {"type": "enabled", "budget_tokens": 2048\|4096\|8192}` |
| Google Gemini (`generativelanguage.googleapis.com`) | Omits `thinkingConfig` | `"thinkingBudget": 0` *(omitted on `gemini-2.5-pro`)* | `"thinkingBudget": 1024\|4096\|8192` |
| OpenAI (`api.openai.com`) | Omits `reasoning_effort` | `"reasoning_effort": "none"` | `"reasoning_effort": "low"\|"medium"\|"high"` |
| Other `openai-compatible` URLs | Omits field | Omits field and warns once | Omits field and warns once |

When explicit reasoning is requested (or a model ships with thinking enabled by
default, such as DeepSeek V4/reasoner, GPT-5/6, or Gemini 2.5/3.1 Pro),
BookForge raises the client timeout floor to ≥300s and scales output token
estimates accordingly in `bookforge estimate` and `/api/estimate`.

## DeepSeek Off-Peak Pricing Window

DeepSeek publishes a daily UTC off-peak discount window (**16:30–00:30 UTC**):

- **50% off** (`0.50×`) on chat/flash models (`deepseek-v4-flash`,
  `deepseek-flash`, `deepseek-chat`).
- **75% off** (`0.25×`) on reasoner/pro models (`deepseek-reasoner`,
  `deepseek-v4-pro`, `r1`).

`POST /api/estimate` attaches a `deepseek_pricing_window` object whenever
`provider == "deepseek"`, and Wizard Step 4 displays whether off-peak is
currently active alongside the discounted estimate and an optional cancellable
**Schedule for 16:30 UTC** countdown launcher.

## Reasoning Token Accounting

OpenAI-format usage reports define
`completion_tokens_details.reasoning_tokens` as a breakdown of
`completion_tokens`, not an additional token count. BookForge therefore stores
the billable completion aggregate in `segments.tokens_output`; adding the
reasoning detail again would double-count standards-compliant responses.

As a defensive compatibility measure, BookForge compares `completion_tokens`
with `total_tokens - prompt_tokens` and keeps the larger output aggregate. For
Gemini, `candidatesTokenCount + thoughtsTokenCount` is computed cleanly when
both are reported. Cost estimates price the resulting `tokens_output` aggregate
once.

## Live Model Catalog Discovery

In the browser dashboard, `POST /api/providers/models` fetches live model
catalogs and merges them with bundled pricing from
`crates/bookforge-core/pricing/providers.json` (cached in memory for 5 minutes):

- **OpenRouter:** `GET https://openrouter.ai/api/v1/models` (works with or
  without an API key; includes live pricing and context lengths).
- **DeepSeek:** `GET https://api.deepseek.com/v1/models` with Bearer auth.
- **Anthropic:** `GET https://api.anthropic.com/v1/models` with `x-api-key` +
  `anthropic-version: 2023-06-01`.
- **Google Gemini:** `GET https://generativelanguage.googleapis.com/v1beta/models`
  with `x-goog-api-key` header, filtered to models supporting `generateContent`.
- **OpenAI-compatible:** `GET {https_base_url}/models` with optional Bearer auth.

If credentials are not yet entered or an upstream endpoint is unreachable, the
endpoint falls back cleanly to the curated bundled catalog with an explanatory
note.

## Presets And Profiles

Provider presets (`--provider-preset`) can change both endpoint/model defaults
and runtime knobs such as concurrency, provider attempts, batch target size,
adaptive batch sizing, and retry policy. Explicit CLI flags always win over
preset values.

Translation profiles (`--profile`) control segmentation, scheduler, batching,
compact prompts, and provider defaults. The CLI default is `v1-fast`, which
enables batching by default (`batch_v5` prompt contract; single-segment mode
uses `v3`).

## JSON Mode

The `--json-mode` flag on `translate` selects how BookForge requests structured
responses:

| Mode | Behavior |
| --- | --- |
| `Auto` (default) | Sends provider-native JSON mode (`response_format: {"type": "json_object"}` on OpenAI-compatible endpoints, `generationConfig.responseMimeType = "application/json"` on Gemini; prompt-enforced on Anthropic). On HTTP 400, Auto strips the JSON mode field and retries once. |
| `ResponseFormat` | Always sends native JSON mode where the wire dialect supports it; HTTP 400 surfaces as a provider error instead of retrying without it. |
| `PromptOnly` | Never sends native JSON mode fields; structured output is enforced by prompt instructions and BookForge's JSON validator. |

There is no `Strict` mode: strictness comes from BookForge's own response and
marker validation, which applies to every mode.

## Retry Boundaries

Provider attempts handle network and provider errors (including 429, 408, 425,
and 5xx / 529). Scheduler attempts handle translation validation failures.
Batch repair and bisection recover invalid batch items, and `resume`/`retry`
commands use the SQLite checkpoint store to avoid paying again for already
terminal segments.

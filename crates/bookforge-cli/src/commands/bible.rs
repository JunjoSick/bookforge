use std::{
    collections::HashSet,
    fs,
    io::Read,
    path::{Path, PathBuf},
};

use anyhow::{Context, Result};
use bookforge_core::{
    GlossaryCategory, GlossaryScopeKind, GlossaryStatus, GlossaryTerm, ReasoningMode,
    config::{JsonMode, RetryAfterPolicy},
    entity::EntityGender,
    style::{
        DoNotFields, RegisterFields, StyleSheet, VoiceFields, merge_style_sheets, style_fingerprint,
    },
};
use bookforge_epub::read_epub;
use bookforge_llm::{
    BookBibleConfig, BookBibleProposal, MockProvider, OpenAiCompatibleProvider, generate_book_bible,
};
use bookforge_store::{JobStore, NewEntity, NewStyleSheet};
use clap::Args;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio_util::sync::CancellationToken;

use super::translate::{mock_mode, provider_config};
use crate::{LanguageArgs, ProviderArgs};

#[derive(Debug, Args)]
pub struct BibleArgs {
    /// Input EPUB to analyze before translating.
    pub input: PathBuf,

    #[command(flatten)]
    pub language: LanguageArgs,

    #[command(flatten)]
    pub provider: ProviderArgs,

    /// Reasoning / thinking mode for Book Bible generation (`auto`, `off`,
    /// `on`, `low`, `medium`, `high`). Defaults to `auto`.
    #[arg(long, value_enum)]
    pub reasoning: Option<ReasoningMode>,

    /// Book identifier used when saving into the Knowledge Base (defaults to a
    /// deterministic `book_<sha12>` derived from the EPUB file hash).
    #[arg(long)]
    pub book_id: Option<String>,

    /// Scope to save into (`book` by default, or `global`).
    #[arg(long, value_enum, default_value_t = GlossaryScopeKind::Book)]
    pub scope: GlossaryScopeKind,

    /// Maximum number of named entities to propose.
    #[arg(long, default_value_t = 35)]
    pub max_entities: usize,

    /// Maximum number of conceptual glossary terms to propose.
    #[arg(long, default_value_t = 40)]
    pub max_glossary_terms: usize,

    /// Inspect the generated Book Bible without persisting it to SQLite.
    #[arg(long, default_value_t = false)]
    pub dry_run: bool,

    /// Optional directory to export `glossary.toml`, `entities.toml`, and
    /// `style.toml` for version control or manual editing.
    #[arg(long, value_name = "DIR")]
    pub out_dir: Option<PathBuf>,

    /// Print the generated Book Bible report as JSON.
    #[arg(long, default_value_t = false)]
    pub json: bool,
}

#[derive(Debug, Clone)]
pub(crate) struct BookBibleRequest {
    pub input_path: PathBuf,
    pub source_language: Option<String>,
    pub target_language: String,
    pub provider: String,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub api_key_env: Option<String>,
    /// Optional in-memory credential supplied by the dashboard server; never logged.
    pub bearer_credential: Option<String>,
    pub reasoning: Option<ReasoningMode>,
    pub book_id: Option<String>,
    pub max_entities: usize,
    pub max_glossary_terms: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct BookBibleRunOutcome {
    pub book_id: String,
    pub book_title: Option<String>,
    pub source_language: String,
    pub target_language: String,
    pub provider: String,
    pub model: String,
    pub reasoning_mode: String,
    pub detected_candidates: usize,
    pub sampled_chapters: usize,
    pub input_tokens: u64,
    pub input_cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_usd: Option<f64>,
    pub proposal: BookBibleProposal,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ApplyBookBibleOutcome {
    pub scope_kind: String,
    pub scope_id: Option<String>,
    pub glossary_saved: usize,
    pub entities_saved: usize,
    pub style_saved: bool,
}

#[cfg(any(test, feature = "serve"))]
pub(crate) fn deterministic_book_id_from_bytes(bytes: &[u8]) -> String {
    let digest = Sha256::digest(bytes);
    let mut hex = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        hex.push_str(&format!("{byte:02x}"));
    }
    format!("book_{hex}")
}

pub(crate) fn deterministic_book_id_for_file(path: &Path) -> Result<String> {
    let mut file = fs::File::open(path)
        .with_context(|| format!("failed to open {} for book id hashing", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(12);
    for byte in digest.iter().take(6) {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok(format!("book_{hex}"))
}

#[derive(Debug, Serialize)]
struct StyleTomlOut {
    meta: StyleTomlMetaOut,
    register: RegisterFields,
    voice: VoiceFields,
    do_not: DoNotFields,
    #[serde(skip_serializing_if = "Option::is_none")]
    free_text: Option<FreeTextOut>,
}

#[derive(Debug, Serialize)]
struct StyleTomlMetaOut {
    schema_version: u32,
    target_language: String,
    scope: ScopeOut,
}

#[derive(Debug, Serialize)]
struct ScopeOut {
    kind: GlossaryScopeKind,
    #[serde(skip_serializing_if = "Option::is_none")]
    id: Option<String>,
}

#[derive(Debug, Serialize)]
struct FreeTextOut {
    instructions: String,
}

#[derive(Debug, Serialize)]
struct GlossaryTomlOut {
    meta: LangMetaOut,
    #[serde(rename = "term")]
    terms: Vec<GlossaryTermOut>,
}

#[derive(Debug, Serialize)]
struct EntitiesTomlOut {
    meta: LangMetaOut,
    #[serde(rename = "entity")]
    entities: Vec<EntityOut>,
}

#[derive(Debug, Serialize)]
struct LangMetaOut {
    schema_version: u32,
    source_language: String,
    target_language: String,
    scope: ScopeOut,
}

#[derive(Debug, Serialize)]
struct GlossaryTermOut {
    source: String,
    target: String,
    category: GlossaryCategory,
    case_sensitive: bool,
    always_active: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
    status: GlossaryStatus,
    source_count: usize,
}

#[derive(Debug, Serialize)]
struct EntityOut {
    source_name: String,
    target_name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    gender_target: Option<EntityGender>,
    #[serde(skip_serializing_if = "Option::is_none")]
    role: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    notes: Option<String>,
}

pub(crate) fn serialize_style_sheet_toml(sheet: &StyleSheet) -> Result<String> {
    let free_text = sheet
        .free_text_instructions
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|instructions| FreeTextOut {
            instructions: instructions.to_string(),
        });
    let doc = StyleTomlOut {
        meta: StyleTomlMetaOut {
            schema_version: 1,
            target_language: sheet.target_language.clone(),
            scope: ScopeOut {
                kind: sheet.scope_kind,
                id: if sheet.scope_kind == GlossaryScopeKind::Global {
                    None
                } else {
                    sheet.scope_id.clone()
                },
            },
        },
        register: sheet.register.clone(),
        voice: sheet.voice.clone(),
        do_not: sheet.do_not.clone(),
        free_text,
    };
    toml::to_string_pretty(&doc).context("failed to serialize style sheet TOML")
}

/// Persist an approved Book Bible (entities, conceptual glossary terms, and
/// style sheet) into SQLite under the selected scope (`book` or `global`),
/// deduplicating cleanly.
pub(crate) fn apply_book_bible_to_store(
    store: &JobStore,
    scope_kind: GlossaryScopeKind,
    scope_id: Option<&str>,
    source_language: &str,
    target_language: &str,
    proposal: &BookBibleProposal,
) -> Result<ApplyBookBibleOutcome> {
    let normalized_scope_id = if scope_kind == GlossaryScopeKind::Global {
        None
    } else {
        scope_id.map(str::trim).filter(|s| !s.is_empty())
    };
    if scope_kind != GlossaryScopeKind::Global && normalized_scope_id.is_none() {
        anyhow::bail!("book_id / scope_id is required for non-global Book Bible scope");
    }
    let effective_source = {
        let trimmed = source_language.trim();
        if trimmed.is_empty() { "auto" } else { trimmed }
    };
    let effective_target = target_language.trim();
    if effective_target.is_empty() {
        anyhow::bail!("target_language cannot be empty");
    }

    let mut seen_terms = HashSet::new();
    let glossary_terms: Vec<GlossaryTerm> = proposal
        .glossary_terms
        .iter()
        .filter_map(|item| {
            let source = item.source_text.trim().to_string();
            let target = item.target_text.trim().to_string();
            if source.is_empty() || target.is_empty() || !seen_terms.insert(source.to_lowercase()) {
                return None;
            }
            Some(GlossaryTerm {
                id: None,
                scope_kind,
                scope_id: normalized_scope_id.map(str::to_string),
                source_text: source,
                target_text: target,
                category: item.category,
                notes: item
                    .notes
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                case_sensitive: item.case_sensitive,
                always_active: false,
                status: GlossaryStatus::UserSeeded,
                source_language: effective_source.to_string(),
                target_language: effective_target.to_string(),
                source_count: 1,
            })
        })
        .collect();
    let glossary_saved = store.upsert_glossary_terms(&glossary_terms)?;

    let mut seen_entities = HashSet::new();
    struct OwnedEnt {
        source_name: String,
        target_name: String,
        gender_target: Option<EntityGender>,
        role: Option<String>,
        notes: Option<String>,
    }
    let owned_entities: Vec<OwnedEnt> = proposal
        .entities
        .iter()
        .filter_map(|item| {
            let source = item.source_name.trim().to_string();
            let target = item.target_name.trim().to_string();
            if source.is_empty()
                || target.is_empty()
                || !seen_entities.insert(source.to_lowercase())
            {
                return None;
            }
            Some(OwnedEnt {
                source_name: source,
                target_name: target,
                gender_target: item.gender_target,
                role: item
                    .role
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
                notes: item
                    .notes
                    .as_deref()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(str::to_string),
            })
        })
        .collect();
    let entity_rows: Vec<NewEntity<'_>> = owned_entities
        .iter()
        .map(|e| NewEntity {
            scope_kind,
            scope_id: normalized_scope_id,
            source_name: &e.source_name,
            target_name: &e.target_name,
            gender_target: e.gender_target,
            role: e.role.as_deref(),
            notes: e.notes.as_deref(),
            source_language: effective_source,
            target_language: effective_target,
        })
        .collect();
    let entities_saved = store.upsert_entities(&entity_rows)?;

    let style_saved = if !proposal.style.is_empty() {
        let sheet = proposal.style.to_style_sheet(
            scope_kind,
            normalized_scope_id.map(str::to_string),
            effective_target,
        );
        let content_toml = serialize_style_sheet_toml(&sheet)?;
        let merged = merge_style_sheets(&[sheet]);
        let fp = style_fingerprint(merged.as_ref());
        store.upsert_style_sheet(&NewStyleSheet {
            scope_kind,
            scope_id: normalized_scope_id,
            target_language: effective_target,
            content_toml: &content_toml,
            fingerprint: &fp,
        })?;
        true
    } else {
        false
    };

    Ok(ApplyBookBibleOutcome {
        scope_kind: scope_kind.as_str().to_string(),
        scope_id: normalized_scope_id.map(str::to_string),
        glossary_saved,
        entities_saved,
        style_saved,
    })
}

pub(crate) fn export_book_bible_toml(
    out_dir: &Path,
    scope_kind: GlossaryScopeKind,
    scope_id: Option<&str>,
    source_language: &str,
    target_language: &str,
    proposal: &BookBibleProposal,
) -> Result<Vec<PathBuf>> {
    fs::create_dir_all(out_dir)?;
    let normalized_scope_id = if scope_kind == GlossaryScopeKind::Global {
        None
    } else {
        scope_id.map(str::to_string)
    };
    let mut written = Vec::new();

    if !proposal.glossary_terms.is_empty() {
        let doc = GlossaryTomlOut {
            meta: LangMetaOut {
                schema_version: 1,
                source_language: source_language.to_string(),
                target_language: target_language.to_string(),
                scope: ScopeOut {
                    kind: scope_kind,
                    id: normalized_scope_id.clone(),
                },
            },
            terms: proposal
                .glossary_terms
                .iter()
                .map(|t| GlossaryTermOut {
                    source: t.source_text.clone(),
                    target: t.target_text.clone(),
                    category: t.category,
                    case_sensitive: t.case_sensitive,
                    always_active: false,
                    notes: t.notes.clone(),
                    status: GlossaryStatus::UserSeeded,
                    source_count: 1,
                })
                .collect(),
        };
        let path = out_dir.join("glossary.toml");
        fs::write(&path, toml::to_string_pretty(&doc)?)?;
        written.push(path);
    }

    if !proposal.entities.is_empty() {
        let doc = EntitiesTomlOut {
            meta: LangMetaOut {
                schema_version: 1,
                source_language: source_language.to_string(),
                target_language: target_language.to_string(),
                scope: ScopeOut {
                    kind: scope_kind,
                    id: normalized_scope_id.clone(),
                },
            },
            entities: proposal
                .entities
                .iter()
                .map(|e| EntityOut {
                    source_name: e.source_name.clone(),
                    target_name: e.target_name.clone(),
                    gender_target: e.gender_target,
                    role: e.role.clone(),
                    notes: e.notes.clone(),
                })
                .collect(),
        };
        let path = out_dir.join("entities.toml");
        fs::write(&path, toml::to_string_pretty(&doc)?)?;
        written.push(path);
    }

    if !proposal.style.is_empty() {
        let sheet = proposal
            .style
            .to_style_sheet(scope_kind, normalized_scope_id, target_language);
        let path = out_dir.join("style.toml");
        fs::write(&path, serialize_style_sheet_toml(&sheet)?)?;
        written.push(path);
    }

    Ok(written)
}

pub(crate) async fn execute_book_bible(
    request: BookBibleRequest,
    cancel_token: CancellationToken,
) -> Result<BookBibleRunOutcome> {
    let input_path = request.input_path.clone();
    let explicit_book_id = request.book_id.clone();
    let (book, book_id) = tokio::task::spawn_blocking(move || -> Result<_> {
        let book = read_epub(&input_path)?;
        let book_id = match explicit_book_id
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            Some(id) => id.to_string(),
            None => deterministic_book_id_for_file(&input_path)?,
        };
        Ok((book, book_id))
    })
    .await??;

    let provider_name = request.provider.trim().to_string();
    let reasoning_mode = request.reasoning.unwrap_or(ReasoningMode::Auto);
    let effective_source = request
        .source_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto")
        .to_string();

    let (resolved_model, report) = if provider_name == "mock" {
        let model = request
            .model
            .clone()
            .unwrap_or_else(|| "mock-identity".to_string());
        let mut cfg = BookBibleConfig::new(
            request.source_language.clone(),
            &request.target_language,
            &provider_name,
            &model,
        );
        cfg.max_entities = request.max_entities.clamp(1, 100);
        cfg.max_glossary_terms = request.max_glossary_terms.clamp(1, 120);
        let provider = MockProvider::new(mock_mode(&model), &request.target_language)
            .with_cancel(cancel_token);
        let report = generate_book_bible(provider, &book, &cfg)
            .await
            .map_err(|err| anyhow::anyhow!("book bible generation failed: {err}"))?;
        (model, report)
    } else {
        let cfg_wire = provider_config(
            &provider_name,
            request.model.as_deref(),
            request.base_url.as_deref(),
            request.api_key_env.as_deref(),
            180,
            2,
            reasoning_mode,
            RetryAfterPolicy::JitteredExponential,
            30,
            4,
            JsonMode::Auto,
        )?;
        let model = cfg_wire.model.clone();
        let mut cfg = BookBibleConfig::new(
            request.source_language.clone(),
            &request.target_language,
            &provider_name,
            &model,
        );
        cfg.max_entities = request.max_entities.clamp(1, 100);
        cfg.max_glossary_terms = request.max_glossary_terms.clamp(1, 120);
        let provider = OpenAiCompatibleProvider::new_with_cancel(cfg_wire, cancel_token)
            .map_err(|err| anyhow::anyhow!("{err}"))?
            .with_bearer_credential(request.bearer_credential);
        let report = generate_book_bible(provider, &book, &cfg)
            .await
            .map_err(|err| anyhow::anyhow!("book bible generation failed: {err}"))?;
        (model, report)
    };

    let cost_usd = crate::cost::estimate_cost_usd_with_cached(
        &provider_name,
        &resolved_model,
        report.input_tokens,
        report.input_cached_tokens,
        report.output_tokens,
    );

    Ok(BookBibleRunOutcome {
        book_id,
        book_title: book.metadata.title.clone(),
        source_language: effective_source,
        target_language: request.target_language,
        provider: provider_name,
        model: resolved_model,
        reasoning_mode: reasoning_mode.as_str().to_string(),
        detected_candidates: report.detected_candidates,
        sampled_chapters: report.sampled_chapters,
        input_tokens: report.input_tokens,
        input_cached_tokens: report.input_cached_tokens,
        output_tokens: report.output_tokens,
        cost_usd,
        proposal: report.proposal,
    })
}

pub async fn run(args: BibleArgs, cancel_token: CancellationToken) -> Result<()> {
    let request = BookBibleRequest {
        input_path: args.input,
        source_language: args.language.source,
        target_language: args.language.target,
        provider: args.provider.provider,
        model: args.provider.model,
        base_url: args.provider.base_url,
        api_key_env: args.provider.api_key_env,
        bearer_credential: None,
        reasoning: args.reasoning,
        book_id: args.book_id,
        max_entities: args.max_entities,
        max_glossary_terms: args.max_glossary_terms,
    };

    let outcome = execute_book_bible(request, cancel_token).await?;

    let scope_id = if args.scope == GlossaryScopeKind::Global {
        None
    } else {
        Some(outcome.book_id.as_str())
    };
    let saved = if !args.dry_run {
        let store = JobStore::open_default()?;
        Some(apply_book_bible_to_store(
            &store,
            args.scope,
            scope_id,
            &outcome.source_language,
            &outcome.target_language,
            &outcome.proposal,
        )?)
    } else {
        None
    };

    let exported_files = if let Some(ref out_dir) = args.out_dir {
        export_book_bible_toml(
            out_dir,
            args.scope,
            scope_id,
            &outcome.source_language,
            &outcome.target_language,
            &outcome.proposal,
        )?
    } else {
        Vec::new()
    };

    if args.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "bible": outcome,
                "saved": saved,
                "exported_files": exported_files,
            }))?
        );
        return Ok(());
    }

    println!(
        "Book Bible ready for {} ({} -> {}, {} / {}, reasoning {})",
        outcome
            .book_title
            .as_deref()
            .unwrap_or(outcome.book_id.as_str()),
        outcome.source_language,
        outcome.target_language,
        outcome.provider,
        outcome.model,
        outcome.reasoning_mode
    );
    println!("Book ID: {}", outcome.book_id);
    if let Some(summary) = outcome.proposal.summary.as_deref() {
        println!("Brief: {summary}");
    }
    println!(
        "Proposed: {} entities · {} glossary terms · style sheet: {}",
        outcome.proposal.entities.len(),
        outcome.proposal.glossary_terms.len(),
        if outcome.proposal.style.is_empty() {
            "none"
        } else {
            "ready"
        }
    );
    if let Some(saved) = saved {
        println!(
            "Saved to Knowledge Base ({}{}): {} glossary · {} entities · style={}",
            saved.scope_kind,
            saved
                .scope_id
                .as_deref()
                .map(|id| format!(":{id}"))
                .unwrap_or_default(),
            saved.glossary_saved,
            saved.entities_saved,
            saved.style_saved
        );
        println!(
            "Use `--book-id {}` when running `bookforge translate` to activate this Book Bible from Segment 1.",
            outcome.book_id
        );
    } else {
        println!("Dry run: nothing persisted to SQLite.");
    }
    for path in exported_files {
        println!("Exported: {}", path.display());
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn deterministic_book_id_matches_bytes_and_file() {
        let dir = std::env::temp_dir().join(format!("bookforge-bible-hash-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let path = dir.join("sample.epub");
        let payload = b"bookforge-book-bible-hash-test";
        fs::write(&path, payload).unwrap();
        let from_bytes = deterministic_book_id_from_bytes(payload);
        let from_file = deterministic_book_id_for_file(&path).unwrap();
        assert_eq!(from_bytes, from_file);
        assert!(from_bytes.starts_with("book_"));
        assert_eq!(from_bytes.len(), 17);
        let _ = fs::remove_dir_all(dir);
    }

    #[test]
    fn apply_and_export_book_bible_round_trip_through_store_and_toml() {
        let dir =
            std::env::temp_dir().join(format!("bookforge-bible-roundtrip-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        let db_path = dir.join("jobs.sqlite");
        let store = JobStore::open(&db_path).unwrap();

        let proposal = BookBibleProposal {
            summary: Some("Sharp polemical translation brief.".to_string()),
            entities: vec![bookforge_llm::BookBibleEntity {
                source_name: "Plekhanov".to_string(),
                target_name: "Plechanov".to_string(),
                gender_target: Some(EntityGender::Masculine),
                role: Some("theorist".to_string()),
                notes: Some("Italian transliteration".to_string()),
            }],
            glossary_terms: vec![bookforge_llm::BookBibleGlossaryTerm {
                source_text: "Economism".to_string(),
                target_text: "economicismo".to_string(),
                category: GlossaryCategory::Style,
                notes: Some("Lowercase".to_string()),
                case_sensitive: false,
            }],
            style: bookforge_llm::BookBibleStyle {
                narration: Some("Crisp non-fiction".to_string()),
                narration_tense: Some("passato prossimo".to_string()),
                do_not_translate: vec!["Iskra".to_string()],
                preserve_punctuation: vec!["« »".to_string()],
                free_text_instructions: Some("Use Italian guillemets consistently.".to_string()),
                ..bookforge_llm::BookBibleStyle::default()
            },
        };

        let saved = apply_book_bible_to_store(
            &store,
            GlossaryScopeKind::Book,
            Some("book_abc123def456"),
            "English",
            "Italian",
            &proposal,
        )
        .unwrap();
        assert_eq!(saved.glossary_saved, 1);
        assert_eq!(saved.entities_saved, 1);
        assert!(saved.style_saved);

        let terms = store
            .load_active_glossary_terms("English", "Italian", Some("book_abc123def456"), None)
            .unwrap();
        assert_eq!(terms.len(), 1);
        assert_eq!(terms[0].target_text, "economicismo");

        let entities = store
            .load_active_entities("English", "Italian", Some("book_abc123def456"), None)
            .unwrap();
        assert_eq!(entities.len(), 1);
        assert_eq!(entities[0].target_name, "Plechanov");

        let styles = store
            .load_active_style_sheets("Italian", Some("book_abc123def456"), None)
            .unwrap();
        assert_eq!(styles.len(), 1);
        let parsed_sheet =
            crate::commands::style::parse_style_toml(&styles[0].content_toml).unwrap();
        assert_eq!(parsed_sheet.scope_id.as_deref(), Some("book_abc123def456"));
        assert_eq!(
            parsed_sheet.do_not.translate_terms,
            vec!["Iskra".to_string()]
        );

        let export_dir = dir.join("exported");
        let files = export_book_bible_toml(
            &export_dir,
            GlossaryScopeKind::Book,
            Some("book_abc123def456"),
            "English",
            "Italian",
            &proposal,
        )
        .unwrap();
        assert_eq!(files.len(), 3);
        assert!(
            crate::commands::glossary::read_glossary_file(&export_dir.join("glossary.toml"))
                .is_ok()
        );
        assert!(
            crate::commands::entity::read_entities_file(&export_dir.join("entities.toml")).is_ok()
        );
        assert!(crate::commands::style::read_style_file(&export_dir.join("style.toml")).is_ok());

        let _ = fs::remove_dir_all(dir);
    }
}

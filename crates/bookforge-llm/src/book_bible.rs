use std::collections::{HashMap, HashSet};

use bookforge_core::{
    entity::EntityGender,
    glossary::{GlossaryCategory, GlossaryScopeKind, extract_glossary_candidates},
    ir::{Block, BlockKind, Book},
    segment::estimate_tokens,
    style::{DoNotFields, RegisterFields, StyleSheet, VoiceFields},
};
use serde::{Deserialize, Serialize};

use crate::{
    AttemptPhase, CompletionRequest, LlmError, LlmProvider, PromptLibrary, RequestMetadata,
    ResponseFormat, Substitutions, provider::TokenUsage,
};

const DEFAULT_BIBLE_DIGEST_BUDGET_TOKENS: usize = 14_000;
const MIN_BIBLE_DIGEST_BUDGET_TOKENS: usize = 4_000;
const DEFAULT_BIBLE_MAX_OUTPUT_TOKENS: u32 = 8_192;
const DEFAULT_REASONING_BIBLE_MAX_OUTPUT_TOKENS: u32 = 16_384;

/// Configuration for the 1-call Pre-Translation Book Bible generator.
#[derive(Debug, Clone)]
pub struct BookBibleConfig {
    pub source_language: Option<String>,
    pub target_language: String,
    pub provider: String,
    pub model: String,
    pub max_entities: usize,
    pub max_glossary_terms: usize,
    pub digest_budget_tokens: usize,
    pub max_output_tokens: Option<u32>,
}

impl BookBibleConfig {
    pub fn new(
        source_language: Option<String>,
        target_language: impl Into<String>,
        provider: impl Into<String>,
        model: impl Into<String>,
    ) -> Self {
        Self {
            source_language,
            target_language: target_language.into(),
            provider: provider.into(),
            model: model.into(),
            max_entities: 35,
            max_glossary_terms: 40,
            digest_budget_tokens: DEFAULT_BIBLE_DIGEST_BUDGET_TOKENS,
            max_output_tokens: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookBibleEntity {
    pub source_name: String,
    pub target_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gender_target: Option<EntityGender>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookBibleGlossaryTerm {
    pub source_text: String,
    pub target_text: String,
    #[serde(default = "default_glossary_category")]
    pub category: GlossaryCategory,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    #[serde(default)]
    pub case_sensitive: bool,
}

fn default_glossary_category() -> GlossaryCategory {
    GlossaryCategory::Other
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookBibleStyle {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narration_tense: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialogue_default: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loanword_policy: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub narrator_register: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preserve_anglicisms: Option<bool>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target_audience: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub gender_of_unspecified_narrator: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub do_not_translate: Vec<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub preserve_punctuation: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub free_text_instructions: Option<String>,
}

impl BookBibleStyle {
    pub fn is_empty(&self) -> bool {
        self.narration.is_none()
            && self.narration_tense.is_none()
            && self.dialogue_default.is_none()
            && self.loanword_policy.is_none()
            && self.narrator_register.is_none()
            && self.preserve_anglicisms.is_none()
            && self.target_audience.is_none()
            && self.gender_of_unspecified_narrator.is_none()
            && self.do_not_translate.is_empty()
            && self.preserve_punctuation.is_empty()
            && self.free_text_instructions.is_none()
    }

    pub fn to_style_sheet(
        &self,
        scope_kind: GlossaryScopeKind,
        scope_id: Option<String>,
        target_language: &str,
    ) -> StyleSheet {
        StyleSheet {
            scope_kind,
            scope_id: if scope_kind == GlossaryScopeKind::Global {
                None
            } else {
                scope_id
            },
            target_language: target_language.to_string(),
            register: RegisterFields {
                narration: clean_opt(self.narration.clone()),
                narration_tense: clean_opt(self.narration_tense.clone()),
                dialogue_default: clean_opt(self.dialogue_default.clone()),
                loanword_policy: clean_opt(self.loanword_policy.clone()),
            },
            voice: VoiceFields {
                narrator_register: clean_opt(self.narrator_register.clone()),
                preserve_anglicisms: self.preserve_anglicisms,
                target_audience: clean_opt(self.target_audience.clone()),
                gender_of_unspecified_narrator: clean_opt(
                    self.gender_of_unspecified_narrator.clone(),
                ),
            },
            free_text_instructions: clean_opt(self.free_text_instructions.clone()),
            do_not: DoNotFields {
                translate_terms: clean_vec(&self.do_not_translate),
                preserve_punctuation: clean_vec(&self.preserve_punctuation),
            },
        }
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BookBibleProposal {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    #[serde(default)]
    pub entities: Vec<BookBibleEntity>,
    #[serde(default)]
    pub glossary_terms: Vec<BookBibleGlossaryTerm>,
    #[serde(default)]
    pub style: BookBibleStyle,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct BookBibleReport {
    pub proposal: BookBibleProposal,
    pub detected_candidates: usize,
    pub sampled_chapters: usize,
    pub input_tokens: u64,
    pub input_cached_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Debug, Deserialize)]
struct RawBibleResponse {
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    entities: Vec<RawBibleEntity>,
    #[serde(default)]
    glossary_terms: Vec<RawBibleGlossaryTerm>,
    #[serde(default)]
    style: RawBibleStyle,
}

#[derive(Debug, Deserialize)]
struct RawBibleEntity {
    #[serde(default)]
    source_name: String,
    #[serde(default)]
    target_name: String,
    #[serde(default)]
    gender_target: Option<String>,
    #[serde(default)]
    role: Option<String>,
    #[serde(default)]
    notes: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawBibleGlossaryTerm {
    #[serde(default)]
    source_text: String,
    #[serde(default)]
    target_text: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    case_sensitive: bool,
}

#[derive(Debug, Default, Deserialize)]
struct RawBibleStyle {
    #[serde(default)]
    narration: Option<String>,
    #[serde(default)]
    narration_tense: Option<String>,
    #[serde(default)]
    dialogue_default: Option<String>,
    #[serde(default)]
    loanword_policy: Option<String>,
    #[serde(default)]
    narrator_register: Option<String>,
    #[serde(default)]
    preserve_anglicisms: Option<bool>,
    #[serde(default)]
    target_audience: Option<String>,
    #[serde(default)]
    gender_of_unspecified_narrator: Option<String>,
    #[serde(default)]
    do_not_translate: Vec<String>,
    #[serde(default)]
    preserve_punctuation: Vec<String>,
    #[serde(default)]
    free_text_instructions: Option<String>,
}

/// Generate a pre-translation Book Bible (entities, conceptual glossary, and
/// style/typography sheet) in a single structured LLM call fed by EPUB
/// metadata, chapter outline, deterministically mined proper nouns/terms, and
/// 4-6 representative chapter excerpts.
pub async fn generate_book_bible<P>(
    provider: P,
    book: &Book,
    config: &BookBibleConfig,
) -> Result<BookBibleReport, LlmError>
where
    P: LlmProvider,
{
    let library = PromptLibrary::global();
    let source_lang = config
        .source_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .or_else(|| {
            book.metadata
                .language
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
        })
        .unwrap_or("auto");

    let max_output_tokens = config.max_output_tokens.unwrap_or_else(|| {
        if provider.is_reasoning() {
            DEFAULT_REASONING_BIBLE_MAX_OUTPUT_TOKENS
        } else {
            DEFAULT_BIBLE_MAX_OUTPUT_TOKENS
        }
    });

    let mut effective_budget = config
        .digest_budget_tokens
        .max(MIN_BIBLE_DIGEST_BUDGET_TOKENS);

    let (response, detected_candidates, sampled_chapters) = loop {
        let (digest, detected_candidates, sampled_chapters) =
            build_book_bible_digest(book, source_lang, effective_budget);

        let mut vars = Substitutions::new();
        vars.string("source_language", source_lang)
            .string("target_language", &config.target_language)
            .number("max_entities", config.max_entities.max(1))
            .number("max_glossary_terms", config.max_glossary_terms.max(1))
            .raw("book_digest", &digest);

        let rendered = library
            .book_bible
            .render(&vars)
            .map_err(|err| LlmError::InvalidResponse(err.to_string()))?;

        match provider
            .complete(CompletionRequest {
                system: rendered.system,
                user: rendered.user,
                response_format: ResponseFormat::Json,
                temperature: 0.15,
                max_output_tokens: Some(max_output_tokens),
                metadata: RequestMetadata {
                    provider: Some(config.provider.clone()),
                    model: Some(config.model.clone()),
                    segment_id: Some("book_bible".to_string()),
                    batch_id: Some("book_bible".to_string()),
                    segment_ids: Vec::new(),
                    phase: Some(AttemptPhase::Primary),
                    block_ids: Vec::new(),
                    prompt_template: Some("book_bible".to_string()),
                    prompt_version: Some(library.book_bible.version.clone()),
                    ..RequestMetadata::default()
                },
            })
            .await
        {
            Ok(resp) => break (resp, detected_candidates, sampled_chapters),
            Err(err)
                if is_context_limit_error(&err)
                    && effective_budget > MIN_BIBLE_DIGEST_BUDGET_TOKENS =>
            {
                effective_budget = (effective_budget / 2).max(MIN_BIBLE_DIGEST_BUDGET_TOKENS);
            }
            Err(err) => return Err(err),
        }
    };

    let usage = TokenUsage::from(&response);
    let parsed: RawBibleResponse = parse_json_response(&response.content)?;
    let proposal = normalize_proposal(parsed, config.max_entities, config.max_glossary_terms);

    Ok(BookBibleReport {
        proposal,
        detected_candidates,
        sampled_chapters,
        input_tokens: usage.input.unwrap_or(0),
        input_cached_tokens: usage.cached_input.unwrap_or(0),
        output_tokens: usage.output.unwrap_or(0),
    })
}

/// Build the deterministic pre-flight source digest: metadata, chapter outline,
/// mined recurring proper nouns/concepts, and 4-6 representative chapter
/// samples bounded to `budget_tokens`.
pub fn build_book_bible_digest(
    book: &Book,
    source_language: &str,
    budget_tokens: usize,
) -> (String, usize, usize) {
    let mut out = String::new();
    let title = book
        .metadata
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("Untitled book");
    out.push_str("=== Book Metadata ===\n");
    out.push_str(&format!("Title: {title}\n"));
    if !book.metadata.creators.is_empty() {
        out.push_str(&format!("Authors: {}\n", book.metadata.creators.join(", ")));
    }
    if let Some(lang) = book
        .metadata
        .language
        .as_deref()
        .filter(|s| !s.trim().is_empty())
    {
        out.push_str(&format!("Metadata language: {lang}\n"));
    }

    let translatable_blocks: Vec<Block> = book
        .blocks
        .iter()
        .filter(|b| !matches!(b.kind, BlockKind::PageFurniture | BlockKind::Code))
        .cloned()
        .collect();
    let blocks_by_id: HashMap<&str, &Block> =
        book.blocks.iter().map(|b| (b.id.0.as_str(), b)).collect();
    let total_tokens: usize = translatable_blocks
        .iter()
        .map(|b| estimate_tokens(block_plain_text(b).trim()))
        .sum();
    out.push_str(&format!(
        "Sections: {} | Blocks: {} | Est. source tokens: {}\n\n",
        book.sections.len(),
        translatable_blocks.len(),
        total_tokens
    ));

    // Chapter / section outline (capped at 45 rows so huge anthologies stay compact).
    out.push_str("=== Chapter Outline ===\n");
    for (idx, section) in book.sections.iter().take(45).enumerate() {
        let heading = section
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(section.id.0.as_str());
        let non_empty = section
            .block_ids
            .iter()
            .filter_map(|id| blocks_by_id.get(id.0.as_str()).copied())
            .filter(|b| {
                !matches!(b.kind, BlockKind::PageFurniture | BlockKind::Code)
                    && !block_plain_text(b).trim().is_empty()
            })
            .count();
        out.push_str(&format!(
            "{}. {} ({} blocks)\n",
            idx + 1,
            heading,
            non_empty
        ));
    }
    if book.sections.len() > 45 {
        out.push_str(&format!(
            "... (+{} more sections)\n",
            book.sections.len() - 45
        ));
    }
    out.push('\n');

    // Deterministic glossary/entity candidate mining.
    let candidates =
        extract_glossary_candidates(&translatable_blocks, source_language, 2, Some(80));
    let detected_candidates = candidates.len();
    if !candidates.is_empty() {
        out.push_str("=== Deterministically Mined Recurring Names & Terms ===\n");
        for cand in &candidates {
            out.push_str(&format!(
                "- {} [{}] ({}x)\n",
                cand.source_text,
                cand.category.as_str(),
                cand.source_count
            ));
        }
        out.push('\n');
    }

    // Select 4-6 stratified substantive sections spanning the book.
    let substantive_indices: Vec<usize> = book
        .sections
        .iter()
        .enumerate()
        .filter(|(_, s)| {
            s.block_ids
                .iter()
                .filter_map(|id| blocks_by_id.get(id.0.as_str()).copied())
                .filter(|b| !matches!(b.kind, BlockKind::PageFurniture | BlockKind::Code))
                .map(|b| block_plain_text(b).trim().len())
                .sum::<usize>()
                >= 80
        })
        .map(|(i, _)| i)
        .collect();
    let sample_indices = if substantive_indices.is_empty() {
        (0..book.sections.len().min(6)).collect::<Vec<_>>()
    } else {
        pick_stratified_indices(&substantive_indices, 6)
    };
    let sampled_chapters = sample_indices.len();

    let header_tokens = estimate_tokens(&out);
    let remaining_budget = budget_tokens.saturating_sub(header_tokens).max(1_000);
    let per_section_budget = remaining_budget
        .checked_div(sampled_chapters)
        .map_or(remaining_budget, |v| v.max(400));

    out.push_str("=== Representative Chapter Excerpts ===\n");
    for sec_idx in sample_indices {
        let section = &book.sections[sec_idx];
        let heading = section
            .title
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(section.id.0.as_str());
        out.push_str(&format!("\n--- Section {}: {} ---\n", sec_idx + 1, heading));
        let mut used = 0usize;
        for bid in &section.block_ids {
            let Some(block) = blocks_by_id.get(bid.0.as_str()).copied() else {
                continue;
            };
            if matches!(block.kind, BlockKind::PageFurniture | BlockKind::Code) {
                continue;
            }
            let text = block_plain_text(block);
            let trimmed = text.trim();
            if trimmed.is_empty() {
                continue;
            }
            let t = estimate_tokens(trimmed).max(1);
            if used > 0 && used + t > per_section_budget {
                out.push_str("[... excerpt truncated ...]\n");
                break;
            }
            out.push_str(trimmed);
            out.push_str("\n\n");
            used += t;
        }
    }

    (out, detected_candidates, sampled_chapters)
}

fn block_plain_text(block: &Block) -> String {
    let mut out = String::new();
    for run in &block.text_runs {
        out.push_str(&run.text);
    }
    out
}

fn pick_stratified_indices(indices: &[usize], max_samples: usize) -> Vec<usize> {
    if indices.len() <= max_samples {
        return indices.to_vec();
    }
    let mut picked = Vec::with_capacity(max_samples);
    let last = indices.len() - 1;
    for slot in 0..max_samples {
        let pos = (slot * last) / (max_samples - 1);
        let idx = indices[pos];
        if !picked.contains(&idx) {
            picked.push(idx);
        }
    }
    picked
}

fn normalize_proposal(
    raw: RawBibleResponse,
    max_entities: usize,
    max_glossary_terms: usize,
) -> BookBibleProposal {
    let mut seen_entities = HashSet::new();
    let mut entities = Vec::new();
    for item in raw.entities {
        let source_name = item.source_name.trim().to_string();
        let target_name = item.target_name.trim().to_string();
        if source_name.is_empty() || target_name.is_empty() {
            continue;
        }
        if !seen_entities.insert(source_name.to_lowercase()) {
            continue;
        }
        entities.push(BookBibleEntity {
            source_name,
            target_name,
            gender_target: item.gender_target.as_deref().and_then(parse_gender),
            role: clean_opt(item.role),
            notes: clean_opt(item.notes),
        });
        if entities.len() >= max_entities {
            break;
        }
    }

    let mut seen_terms = HashSet::new();
    let mut glossary_terms = Vec::new();
    for item in raw.glossary_terms {
        let source_text = item.source_text.trim().to_string();
        let target_text = item.target_text.trim().to_string();
        if source_text.is_empty() || target_text.is_empty() {
            continue;
        }
        if !seen_terms.insert(source_text.to_lowercase()) {
            continue;
        }
        let category = item
            .category
            .as_deref()
            .and_then(|raw| {
                raw.trim()
                    .to_ascii_lowercase()
                    .parse::<GlossaryCategory>()
                    .ok()
            })
            .unwrap_or(GlossaryCategory::Other);
        glossary_terms.push(BookBibleGlossaryTerm {
            source_text,
            target_text,
            category,
            notes: clean_opt(item.notes),
            case_sensitive: item.case_sensitive,
        });
        if glossary_terms.len() >= max_glossary_terms {
            break;
        }
    }

    let style = BookBibleStyle {
        narration: clean_opt(raw.style.narration),
        narration_tense: clean_opt(raw.style.narration_tense),
        dialogue_default: clean_opt(raw.style.dialogue_default),
        loanword_policy: clean_opt(raw.style.loanword_policy),
        narrator_register: clean_opt(raw.style.narrator_register),
        preserve_anglicisms: raw.style.preserve_anglicisms,
        target_audience: clean_opt(raw.style.target_audience),
        gender_of_unspecified_narrator: clean_opt(raw.style.gender_of_unspecified_narrator),
        do_not_translate: clean_vec(&raw.style.do_not_translate),
        preserve_punctuation: clean_vec(&raw.style.preserve_punctuation),
        free_text_instructions: clean_opt(raw.style.free_text_instructions),
    };

    BookBibleProposal {
        summary: clean_opt(raw.summary),
        entities,
        glossary_terms,
        style,
    }
}

fn parse_gender(raw: &str) -> Option<EntityGender> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "m" | "masculine" | "male" => Some(EntityGender::Masculine),
        "f" | "feminine" | "female" => Some(EntityGender::Feminine),
        "n" | "neuter" | "neutral" => Some(EntityGender::Neuter),
        _ => None,
    }
}

fn clean_opt(value: Option<String>) -> Option<String> {
    value
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty() && !s.eq_ignore_ascii_case("null"))
}

fn clean_vec(items: &[String]) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for raw in items {
        let trimmed = raw.trim();
        if !trimmed.is_empty() && seen.insert(trimmed.to_string()) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn is_context_limit_error(err: &LlmError) -> bool {
    let lower = err.to_string().to_ascii_lowercase();
    lower.contains("context length")
        || lower.contains("maximum context")
        || lower.contains("too many tokens")
        || lower.contains("prompt is too long")
        || lower.contains("token limit")
        || lower.contains("http 413")
}

fn parse_json_response<T: serde::de::DeserializeOwned>(raw: &str) -> Result<T, LlmError> {
    let trimmed = raw.trim();
    if let Ok(parsed) = serde_json::from_str::<T>(trimmed) {
        return Ok(parsed);
    }
    let unfenced = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .map(str::trim)
        .and_then(|s| s.strip_suffix("```"))
        .map(str::trim)
        .unwrap_or(trimmed);
    if let Ok(parsed) = serde_json::from_str::<T>(unfenced) {
        return Ok(parsed);
    }
    if let (Some(start), Some(end)) = (unfenced.find('{'), unfenced.rfind('}'))
        && start < end
        && let Ok(parsed) = serde_json::from_str::<T>(&unfenced[start..=end])
    {
        return Ok(parsed);
    }
    Err(LlmError::InvalidResponse(format!(
        "book bible returned invalid JSON: {}",
        trimmed.chars().take(180).collect::<String>()
    )))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{CompletionResponse, FinishReason, MockMode, MockProvider, ProviderCapabilities};
    use bookforge_core::ir::{
        BlockId, BlockKind, BookFormat, BookId, DomPath, Metadata, Section, SectionId, TextRun,
    };
    use std::sync::{Arc, Mutex};

    fn make_test_book() -> Book {
        let mut sections = Vec::new();
        let mut blocks = Vec::new();
        for i in 1..=8 {
            let sec_id = SectionId(format!("ch_{i}"));
            let b1 = BlockId(format!("b_{i}_1"));
            let b2 = BlockId(format!("b_{i}_2"));
            let t1 = "Plekhanov and Martov debated Economism in Iskra while Rabocheye Dyelo objected strenuously across Saint Petersburg.";
            let t2 =
                "In this chapter Plekhanov argues that Economism narrows political consciousness.";
            blocks.push(Block {
                id: b1.clone(),
                section_id: sec_id.clone(),
                kind: BlockKind::Paragraph,
                dom_path: DomPath(vec![i, 1]),
                text_runs: vec![TextRun {
                    id: format!("r_{i}_1"),
                    text: t1.to_string(),
                }],
                inline_marks: Vec::new(),
                protected_spans: Vec::new(),
                token_estimate: estimate_tokens(t1),
            });
            blocks.push(Block {
                id: b2.clone(),
                section_id: sec_id.clone(),
                kind: BlockKind::Paragraph,
                dom_path: DomPath(vec![i, 2]),
                text_runs: vec![TextRun {
                    id: format!("r_{i}_2"),
                    text: t2.to_string(),
                }],
                inline_marks: Vec::new(),
                protected_spans: Vec::new(),
                token_estimate: estimate_tokens(t2),
            });
            sections.push(Section {
                id: sec_id,
                href: format!("ch_{i}.xhtml"),
                spine_index: i - 1,
                title: Some(format!("Chapter {i}")),
                heading_level: Some(1),
                block_ids: vec![b1, b2],
                prev: (i > 1).then(|| SectionId(format!("ch_{}", i - 1))),
                next: (i < 8).then(|| SectionId(format!("ch_{}", i + 1))),
            });
        }
        Book {
            source_path: None,
            id: BookId("book_lenin".to_string()),
            format: BookFormat::Epub,
            metadata: Metadata {
                title: Some("What Is To Be Done?".to_string()),
                creators: vec!["V. I. Lenin".to_string()],
                language: Some("en".to_string()),
            },
            manifest: Vec::new(),
            spine: Vec::new(),
            sections,
            blocks,
        }
    }

    #[test]
    fn digest_mines_proper_nouns_and_samples_stratified_chapters() {
        let book = make_test_book();
        let (digest, detected, sampled) = build_book_bible_digest(&book, "English", 14_000);
        assert!(digest.contains("What Is To Be Done?"));
        assert!(digest.contains("V. I. Lenin"));
        assert!(digest.contains("Plekhanov"));
        assert!(detected >= 2);
        assert_eq!(sampled, 6);
        assert!(digest.contains("Section 1: Chapter 1"));
        assert!(digest.contains("Section 8: Chapter 8"));
    }

    #[tokio::test]
    async fn generate_book_bible_works_with_mock_provider() {
        let book = make_test_book();
        let provider = MockProvider::new(MockMode::Identity, "Italian");
        let cfg = BookBibleConfig::new(
            Some("English".to_string()),
            "Italian",
            "mock",
            "mock-identity",
        );
        let report = generate_book_bible(provider, &book, &cfg)
            .await
            .expect("mock book bible should succeed");
        assert!(report.proposal.summary.is_some());
        assert!(!report.proposal.entities.is_empty());
        assert!(!report.proposal.glossary_terms.is_empty());
        assert!(!report.proposal.style.is_empty());
        let sheet = report.proposal.style.to_style_sheet(
            GlossaryScopeKind::Book,
            Some("book_test".to_string()),
            "Italian",
        );
        assert_eq!(sheet.scope_kind, GlossaryScopeKind::Book);
        assert_eq!(sheet.scope_id.as_deref(), Some("book_test"));
    }

    #[tokio::test]
    async fn generate_book_bible_deduplicates_normalizes_and_retries_context_limit() {
        struct ScriptedBibleProvider {
            attempts: Arc<Mutex<usize>>,
        }
        impl LlmProvider for ScriptedBibleProvider {
            async fn complete(
                &self,
                _req: CompletionRequest,
            ) -> crate::provider::Result<CompletionResponse> {
                let mut n = self.attempts.lock().unwrap();
                *n += 1;
                if *n == 1 {
                    return Err(LlmError::Provider(
                        "HTTP 400: maximum context length exceeded".to_string(),
                    ));
                }
                Ok(CompletionResponse {
                    content: r#"```json
                    {
                      "summary": "Polemical historical monograph.",
                      "entities": [
                        {"source_name": "Plekhanov", "target_name": "Plechanov", "gender_target": "m", "role": "theorist", "notes": "Use Italian transliteration"},
                        {"source_name": "plekhanov", "target_name": "Plekhanov-dup", "gender_target": "m"},
                        {"source_name": "Iskra", "target_name": "Iskra", "gender_target": "f", "role": "newspaper"}
                      ],
                      "glossary_terms": [
                        {"source_text": "Economism", "target_text": "economicismo", "category": "style", "notes": "Lowercase"},
                        {"source_text": "economism", "target_text": "dup", "category": "other"}
                      ],
                      "style": {
                        "narration": "Sharp polemical non-fiction",
                        "narration_tense": "passato prossimo",
                        "do_not_translate": ["Iskra", "Iskra"],
                        "preserve_punctuation": ["« »", "’"],
                        "free_text_instructions": "Use Italian guillemets."
                      }
                    }
                    ```"#.to_string(),
                    input_tokens: Some(1200),
                    input_cached_tokens: Some(0),
                    output_tokens: Some(320),
                    finish_reason: FinishReason::Stop,
                    provider_latency_ms: 10,
                    raw: serde_json::Value::Null,
                })
            }

            fn capabilities(&self) -> ProviderCapabilities {
                ProviderCapabilities {
                    supports_json_response_format: true,
                    supports_usage_tokens: true,
                }
            }
        }

        let attempts = Arc::new(Mutex::new(0));
        let book = make_test_book();
        let cfg = BookBibleConfig::new(
            Some("English".to_string()),
            "Italian",
            "deepseek",
            "deepseek-flash",
        );
        let report = generate_book_bible(
            ScriptedBibleProvider {
                attempts: attempts.clone(),
            },
            &book,
            &cfg,
        )
        .await
        .expect("should recover from context limit and parse JSON");

        assert_eq!(*attempts.lock().unwrap(), 2);
        assert_eq!(report.proposal.entities.len(), 2);
        assert_eq!(report.proposal.entities[0].target_name, "Plechanov");
        assert_eq!(
            report.proposal.entities[0].gender_target,
            Some(EntityGender::Masculine)
        );
        assert_eq!(
            report.proposal.entities[1].gender_target,
            Some(EntityGender::Feminine)
        );
        assert_eq!(report.proposal.glossary_terms.len(), 1);
        assert_eq!(
            report.proposal.glossary_terms[0].category,
            GlossaryCategory::Style
        );
        assert_eq!(
            report.proposal.style.do_not_translate,
            vec!["Iskra".to_string()]
        );
        assert_eq!(report.input_tokens, 1200);
        assert_eq!(report.output_tokens, 320);
    }
}

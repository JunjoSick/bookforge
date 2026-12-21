use crate::util::is_block_level_name;
use std::{
    collections::{HashMap, HashSet},
    fs::{self, File},
    io::Write,
    path::Path,
};

use bookforge_core::{
    BookforgeError, Result,
    config::{BilingualMode, BilingualStyle},
    ir::{Block, BlockId, Book, DomPath, TEXT_NODE_PATH_BASE},
    marker::{parse_empty_marker, parse_paired_marker_open},
    segment::BlockTranslation,
};
use quick_xml::{
    Reader, Writer,
    events::{BytesEnd, BytesText, Event},
};
use serde::{Deserialize, Serialize};
use zip::{CompressionMethod, ZipArchive, ZipWriter, write::SimpleFileOptions};

use crate::{
    archive_limits::{
        ArchiveReadBudget, DEFAULT_ARCHIVE_LIMITS, preflight_archive_path, read_archive_text,
        validate_archive_metadata,
    },
    util::{
        MAX_MARKER_DEPTH, attr_value_unescaped, commit_staged_output, create_sibling_work_file,
        deterministic_zip_time, is_xhtml_resource_name, join_epub_path, local_name, marker_id,
        normalize_translation_entities, opaque_subtree, package_base_dir, resolve_general_ref,
        validate_xml,
    },
    xml_text::read_text_chunk,
};

const TRANSLATION_CLASS: &str = "bookforge-translation";
const HEADING_TRANSLATION_CLASS: &str = "bookforge-heading-translation";
const BILINGUAL_STYLESHEET_BASENAME: &str = "bookforge-bilingual";
const BILINGUAL_STYLESHEET_EXTENSION: &str = "css";
const DEFAULT_APPEND_TEXT_SEPARATOR: &str = " / ";

#[derive(Debug, Clone)]
pub struct RebuildOptions {
    pub target_language: Option<String>,
    pub creator: Option<String>,
    pub mode: BilingualMode,
    pub bilingual_separator: String,
    pub bilingual_style: BilingualStyle,
    pub bilingual_css: Option<String>,
}

impl Default for RebuildOptions {
    fn default() -> Self {
        Self {
            target_language: None,
            creator: None,
            mode: BilingualMode::Replace,
            bilingual_separator: DEFAULT_APPEND_TEXT_SEPARATOR.to_string(),
            bilingual_style: BilingualStyle::Minimal,
            bilingual_css: None,
        }
    }
}

impl RebuildOptions {
    pub fn replace_with_target_language(target_language: Option<&str>) -> Self {
        Self {
            target_language: target_language.map(ToOwned::to_owned),
            ..Self::default()
        }
    }
}

/// One block whose supplied translation could not be applied to the XHTML DOM
/// and fell back to the original source content to protect inline structure.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RebuildBlockOutcome {
    pub block_id: String,
    pub section_id: String,
    pub href: String,
    pub reason: String,
}

/// Per-section accounting of how each extracted block was handled during EPUB
/// rebuild: applied, skipped (inline fallback), excluded (e.g. page furniture),
/// or left untranslated because no translation was available.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct SectionRebuildCoverage {
    pub section_id: String,
    pub href: String,
    pub applied_blocks: usize,
    pub skipped_blocks: usize,
    pub excluded_blocks: usize,
    pub untranslated_blocks: usize,
}

/// Structured block-level rebuild accounting returned by
/// [`rebuild_epub_with_report`].
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct RebuildCoverageReport {
    pub total_blocks: usize,
    pub applied_blocks: usize,
    pub skipped_blocks: usize,
    pub excluded_blocks: usize,
    pub untranslated_blocks: usize,
    pub sections: Vec<SectionRebuildCoverage>,
    pub skipped_details: Vec<RebuildBlockOutcome>,
}

pub fn rebuild_epub(book: &Book, translations: &[BlockTranslation], output: &Path) -> Result<()> {
    rebuild_epub_with_options(book, translations, output, &RebuildOptions::default())
}

pub fn rebuild_epub_with_options(
    book: &Book,
    translations: &[BlockTranslation],
    output: &Path,
    options: &RebuildOptions,
) -> Result<()> {
    rebuild_epub_with_report(book, translations, output, options).map(|_| ())
}

pub fn rebuild_epub_with_report(
    book: &Book,
    translations: &[BlockTranslation],
    output: &Path,
    options: &RebuildOptions,
) -> Result<RebuildCoverageReport> {
    let (staged, staged_file) = create_sibling_work_file(output, "tmp")?;
    let result = write_rebuilt_epub(book, translations, staged_file, options);
    let coverage = match result {
        Ok(coverage) => coverage,
        Err(error) => {
            let _ = fs::remove_file(&staged);
            return Err(error);
        }
    };
    if let Err(error) = commit_staged_output(&staged, output) {
        let _ = fs::remove_file(&staged);
        return Err(error);
    }

    if coverage.skipped_blocks > 0 {
        tracing::warn!(
            skipped_blocks = coverage.skipped_blocks,
            "rebuild left {} block(s) untranslated to preserve inline structure",
            coverage.skipped_blocks
        );
    }

    Ok(coverage)
}

fn write_rebuilt_epub(
    book: &Book,
    translations: &[BlockTranslation],
    output_file: File,
    options: &RebuildOptions,
) -> Result<RebuildCoverageReport> {
    let source_path = book.source_path.as_deref().ok_or_else(|| {
        BookforgeError::InvalidInput("book IR does not include a source EPUB path".to_string())
    })?;
    let source = File::open(source_path)?;
    preflight_archive_path(source_path)?;
    let mut archive = ZipArchive::new(source)?;
    let mut read_budget = validate_archive_metadata(&mut archive, DEFAULT_ARCHIVE_LIMITS)?;

    let translations_by_block = index_translations(book, translations)?;
    let prepared_patches = book
        .blocks
        .iter()
        .filter_map(|block| {
            if matches!(block.kind, bookforge_core::ir::BlockKind::PageFurniture) {
                Some((block, String::new()))
            } else {
                translations_by_block
                    .get(&block.id)
                    .map(|translation| (block, (*translation).to_string()))
            }
        })
        .collect::<Vec<_>>();
    let patches = prepared_patches
        .iter()
        .map(|(block, translation)| (*block, translation.as_str()))
        .collect::<Vec<_>>();
    let patches_by_href = patches_by_href(book, &patches)?;
    ensure_patch_targets_exist(&mut archive, patches_by_href.keys().copied())?;
    let archive_names = archive_entry_names(&mut archive)?;
    let stylesheet = stylesheet_plan(book.id.0.as_str(), &archive_names, options);

    let mut writer = ZipWriter::new(output_file);
    write_mimetype_first(&mut archive, &mut writer, &mut read_budget)?;

    let mut skipped_by_block: HashMap<String, String> = HashMap::new();
    for index in 0..archive.len() {
        // A raw (metadata-only) handle answers cheap questions — name,
        // directory-ness, declared compression — before any bytes move.
        let raw = archive.by_index_raw(index)?;
        let name = raw.name()?.into_owned();

        if name == "mimetype" {
            continue;
        }

        if raw.is_dir() {
            writer.add_directory(name, normalized_entry_options(CompressionMethod::Deflated))?;
            continue;
        }

        // `raw_copy_file` would replay the source entry's original
        // timestamp, breaking output determinism; every entry is therefore
        // rewritten through the bounded read with fixed epoch metadata and
        // its compression method preserved (stored stays stored, anything
        // else is deflated).
        let compression_method = match raw.compression() {
            CompressionMethod::Stored => CompressionMethod::Stored,
            _ => CompressionMethod::Deflated,
        };
        drop(raw);

        let requires_rebuild = patches_by_href.contains_key(name.as_str())
            || (name == book.id.0
                && (options.target_language.is_some()
                    || options.creator.is_some()
                    || stylesheet.is_some()))
            || (options.target_language.is_some()
                && matches!(options.mode, BilingualMode::Replace)
                && is_xhtml_resource_name(name.as_str()));
        if !requires_rebuild {
            let bytes = read_archive_bytes(&mut archive, &mut read_budget, &name)?;
            writer.start_file(name.clone(), normalized_entry_options(compression_method))?;
            writer.write_all(&bytes)?;
            continue;
        }

        let mut file = archive.by_index(index)?;
        let compressed_size = file.compressed_size();
        let bytes = read_budget.read_entry(&mut file, &name, compressed_size)?;
        let mut output_bytes = if let Some(file_patches) = patches_by_href.get(name.as_str()) {
            let xhtml = String::from_utf8(bytes).map_err(|err| {
                BookforgeError::InvalidInput(format!("XHTML resource '{name}' is not UTF-8: {err}"))
            })?;
            let outcome = patch_xhtml_blocks_with_options(&xhtml, file_patches, options)?;
            for (block_id, reason) in outcome.skipped_block_reasons {
                skipped_by_block.insert(block_id, reason);
            }
            let xhtml = if name == book.id.0 {
                patch_opf_for_rebuild(
                    &outcome.xhtml,
                    options,
                    stylesheet.as_ref().map(|plan| plan.opf_href.as_str()),
                )?
            } else if let Some(plan) = stylesheet
                .as_ref()
                .filter(|_| is_xhtml_resource_name(name.as_str()))
            {
                inject_stylesheet_link(
                    &outcome.xhtml,
                    &relative_href(name.as_str(), plan.archive_path.as_str()),
                )?
            } else {
                outcome.xhtml
            };
            validate_xml(&xhtml).map_err(|err| {
                BookforgeError::InvalidInput(format!(
                    "patched XHTML '{name}' failed validation: {err}"
                ))
            })?;
            xhtml.into_bytes()
        } else if name == book.id.0 {
            if options.target_language.is_some()
                || options.creator.is_some()
                || stylesheet.is_some()
            {
                let opf = String::from_utf8(bytes).map_err(|err| {
                    BookforgeError::InvalidInput(format!(
                        "OPF resource '{name}' is not UTF-8: {err}"
                    ))
                })?;
                let opf = patch_opf_for_rebuild(
                    &opf,
                    options,
                    stylesheet.as_ref().map(|plan| plan.opf_href.as_str()),
                )?;
                validate_xml(&opf).map_err(|err| {
                    BookforgeError::InvalidInput(format!(
                        "patched OPF '{name}' failed validation: {err}"
                    ))
                })?;
                opf.into_bytes()
            } else {
                bytes
            }
        } else {
            bytes
        };

        if options.target_language.is_some()
            && matches!(options.mode, BilingualMode::Replace)
            && is_xhtml_resource_name(name.as_str())
        {
            let xhtml = String::from_utf8(output_bytes).map_err(|err| {
                BookforgeError::InvalidInput(format!("XHTML resource '{name}' is not UTF-8: {err}"))
            })?;
            let xhtml = patch_xhtml_language(
                &xhtml,
                options.target_language.as_deref().unwrap_or_default(),
            )?;
            validate_xml(&xhtml).map_err(|err| {
                BookforgeError::InvalidInput(format!(
                    "language-patched XHTML '{name}' failed validation: {err}"
                ))
            })?;
            output_bytes = xhtml.into_bytes();
        }

        writer.start_file(name, normalized_entry_options(compression_method))?;
        writer.write_all(&output_bytes)?;
    }

    if let Some(plan) = stylesheet {
        writer.start_file(
            plan.archive_path,
            normalized_entry_options(CompressionMethod::Deflated),
        )?;
        writer.write_all(plan.content.as_bytes())?;
    }

    writer.finish()?;

    let href_by_section: HashMap<&str, &str> = book
        .sections
        .iter()
        .map(|section| (section.id.0.as_str(), section.href.as_str()))
        .collect();
    let mut section_order: Vec<String> = Vec::new();
    let mut section_map: HashMap<String, SectionRebuildCoverage> = HashMap::new();
    let mut skipped_details: Vec<RebuildBlockOutcome> = Vec::new();
    let mut applied_blocks = 0usize;
    let mut skipped_blocks = 0usize;
    let mut excluded_blocks = 0usize;
    let mut untranslated_blocks = 0usize;

    for block in &book.blocks {
        let sec_id = block.section_id.0.as_str();
        let href = href_by_section.get(sec_id).copied().unwrap_or("");
        let entry = section_map.entry(sec_id.to_string()).or_insert_with(|| {
            section_order.push(sec_id.to_string());
            SectionRebuildCoverage {
                section_id: sec_id.to_string(),
                href: href.to_string(),
                ..SectionRebuildCoverage::default()
            }
        });
        if matches!(block.kind, bookforge_core::ir::BlockKind::PageFurniture) {
            excluded_blocks += 1;
            entry.excluded_blocks += 1;
        } else if !translations_by_block.contains_key(&block.id) {
            untranslated_blocks += 1;
            entry.untranslated_blocks += 1;
        } else if let Some(reason) = skipped_by_block.get(&block.id.0) {
            skipped_blocks += 1;
            entry.skipped_blocks += 1;
            skipped_details.push(RebuildBlockOutcome {
                block_id: block.id.0.clone(),
                section_id: sec_id.to_string(),
                href: href.to_string(),
                reason: reason.clone(),
            });
        } else {
            applied_blocks += 1;
            entry.applied_blocks += 1;
        }
    }

    let sections = section_order
        .into_iter()
        .filter_map(|id| section_map.remove(&id))
        .collect();

    Ok(RebuildCoverageReport {
        total_blocks: book.blocks.len(),
        applied_blocks,
        skipped_blocks,
        excluded_blocks,
        untranslated_blocks,
        sections,
        skipped_details,
    })
}

/// Bounded decompression of one entry to bytes (UTF-8 not required:
/// resources may be fonts or images).
fn read_archive_bytes(
    archive: &mut ZipArchive<File>,
    read_budget: &mut ArchiveReadBudget,
    name: &str,
) -> Result<Vec<u8>> {
    let mut file = archive.by_name(name)?;
    let compressed_size = file.compressed_size();
    read_budget.read_entry(&mut file, name, compressed_size)
}

fn write_mimetype_first(
    source: &mut ZipArchive<File>,
    writer: &mut ZipWriter<File>,
    read_budget: &mut ArchiveReadBudget,
) -> Result<()> {
    let mimetype = read_archive_text(source, read_budget, "mimetype")?;
    if mimetype.trim() != "application/epub+zip" {
        return Err(BookforgeError::InvalidInput(
            "EPUB mimetype must be application/epub+zip".to_string(),
        ));
    }

    let stored = normalized_entry_options(CompressionMethod::Stored);
    writer.start_file("mimetype", stored)?;
    writer.write_all(b"application/epub+zip")?;
    Ok(())
}

/// Per-entry output options: timestamps are always the fixed DOS epoch so
/// rebuilt archives stay deterministic regardless of source metadata.
fn normalized_entry_options(compression_method: CompressionMethod) -> SimpleFileOptions {
    SimpleFileOptions::default()
        .compression_method(compression_method)
        .last_modified_time(deterministic_zip_time())
}

fn archive_entry_names(archive: &mut ZipArchive<File>) -> Result<HashSet<String>> {
    let mut names = HashSet::new();
    for index in 0..archive.len() {
        names.insert(archive.by_index_raw(index)?.name()?.into_owned());
    }
    Ok(names)
}

#[derive(Debug, Clone)]
struct StylesheetPlan {
    archive_path: String,
    opf_href: String,
    content: String,
}

fn stylesheet_plan(
    package_path: &str,
    archive_names: &HashSet<String>,
    options: &RebuildOptions,
) -> Option<StylesheetPlan> {
    if !options.mode.is_append() {
        return None;
    }

    let package_dir = package_base_dir(package_path);
    let mut ordinal = 1usize;
    loop {
        let filename = if ordinal == 1 {
            format!("{BILINGUAL_STYLESHEET_BASENAME}.{BILINGUAL_STYLESHEET_EXTENSION}")
        } else {
            format!("{BILINGUAL_STYLESHEET_BASENAME}-{ordinal}.{BILINGUAL_STYLESHEET_EXTENSION}")
        };
        let archive_path = join_epub_path(&package_dir, &filename);
        if !archive_names.contains(&archive_path) {
            return Some(StylesheetPlan {
                archive_path,
                opf_href: filename,
                content: options
                    .bilingual_css
                    .clone()
                    .unwrap_or_else(|| builtin_bilingual_css(options.bilingual_style).to_string()),
            });
        }
        ordinal += 1;
    }
}

fn builtin_bilingual_css(style: BilingualStyle) -> &'static str {
    match style {
        BilingualStyle::Minimal => {
            r#".bookforge-translation {
  color: #555;
  font-style: italic;
  margin-top: 0.2em;
}

.bookforge-translation[lang="ja"],
.bookforge-translation[lang="zh"],
.bookforge-translation[lang="ko"] {
  font-style: normal;
}

p.bookforge-translation {
}

span.bookforge-translation {
}
"#
        }
        BilingualStyle::Prominent => {
            r#".bookforge-translation {
  color: #333;
  font-style: italic;
  margin-top: 0.35em;
  padding-left: 0.75em;
  border-left: 0.18em solid #777;
}

.bookforge-translation[lang="ja"],
.bookforge-translation[lang="zh"],
.bookforge-translation[lang="ko"] {
  font-style: normal;
}

span.bookforge-translation {
  padding-left: 0;
  border-left: 0;
}
"#
        }
        BilingualStyle::InlineOnly => {
            r#".bookforge-translation {
  color: inherit;
  font-style: normal;
  margin-top: 0;
}

span.bookforge-translation {
  color: #555;
  font-style: italic;
}

span.bookforge-translation[lang="ja"],
span.bookforge-translation[lang="zh"],
span.bookforge-translation[lang="ko"] {
  font-style: normal;
}
"#
        }
    }
}

fn relative_href(from_file: &str, target_file: &str) -> String {
    let from_parts = from_file.split('/').collect::<Vec<_>>();
    let target_parts = target_file.split('/').collect::<Vec<_>>();
    let from_dir_len = from_parts.len().saturating_sub(1);
    let from_dir = &from_parts[..from_dir_len];

    let mut common = 0usize;
    while common < from_dir.len()
        && common < target_parts.len()
        && from_dir[common] == target_parts[common]
    {
        common += 1;
    }

    let mut out = Vec::new();
    out.extend(std::iter::repeat_n(
        "..",
        from_dir.len().saturating_sub(common),
    ));
    out.extend(target_parts[common..].iter().copied());
    if out.is_empty() {
        target_parts
            .last()
            .copied()
            .unwrap_or(target_file)
            .to_string()
    } else {
        out.join("/")
    }
}

/// Index the requested translations by block, rejecting requests the
/// rebuild could only satisfy by guessing: a translation for a block the
/// book does not contain would silently vanish, and duplicate block ids in
/// the book or in the request leave it ambiguous which text lands where.
fn index_translations<'a>(
    book: &'a Book,
    translations: &'a [BlockTranslation],
) -> Result<HashMap<&'a BlockId, &'a str>> {
    let mut known_blocks = HashSet::with_capacity(book.blocks.len());
    for block in &book.blocks {
        if !known_blocks.insert(&block.id) {
            return Err(BookforgeError::InvalidInput(format!(
                "EPUB book contains duplicate block '{}'",
                block.id.0
            )));
        }
    }
    let mut by_block = HashMap::with_capacity(translations.len());
    for translation in translations {
        if !known_blocks.contains(&translation.block_id) {
            return Err(BookforgeError::InvalidInput(format!(
                "EPUB translation references unknown block '{}'",
                translation.block_id.0
            )));
        }
        if by_block
            .insert(&translation.block_id, translation.text.as_str())
            .is_some()
        {
            return Err(BookforgeError::InvalidInput(format!(
                "EPUB translation contains duplicate block '{}'",
                translation.block_id.0
            )));
        }
    }
    Ok(by_block)
}

fn patches_by_href<'a>(
    book: &'a Book,
    patches: &'a [(&'a Block, &'a str)],
) -> Result<HashMap<&'a str, Vec<BlockPatch<'a>>>> {
    let mut section_href = HashMap::with_capacity(book.sections.len());
    for section in &book.sections {
        if section_href
            .insert(&section.id, section.href.as_str())
            .is_some()
        {
            return Err(BookforgeError::InvalidInput(format!(
                "EPUB book contains duplicate section '{}'",
                section.id.0
            )));
        }
    }
    let mut by_href = HashMap::<&str, Vec<BlockPatch<'a>>>::new();

    for (block, translation) in patches {
        let href = section_href.get(&block.section_id).ok_or_else(|| {
            BookforgeError::InvalidInput(format!(
                "EPUB translation for block '{}' references missing section '{}'",
                block.id.0, block.section_id.0
            ))
        })?;
        by_href
            .entry(*href)
            .or_default()
            .push(BlockPatch { block, translation });
    }

    Ok(by_href)
}

/// Every patched resource must be a file in the source archive; otherwise
/// its translations would be dropped without a trace.
fn ensure_patch_targets_exist<'a>(
    archive: &mut ZipArchive<File>,
    hrefs: impl IntoIterator<Item = &'a str>,
) -> Result<()> {
    for href in hrefs {
        let Some(index) = archive.index_for_name(href) else {
            return Err(BookforgeError::InvalidInput(format!(
                "EPUB translation targets resource '{href}', which is not in the archive"
            )));
        };
        if archive.by_index_raw(index)?.is_dir() {
            return Err(BookforgeError::InvalidInput(format!(
                "EPUB translation targets directory '{href}' instead of a document"
            )));
        }
    }
    Ok(())
}

fn patch_opf_for_rebuild(
    opf: &str,
    options: &RebuildOptions,
    stylesheet_href: Option<&str>,
) -> Result<String> {
    let mut patched = match options.target_language.as_deref() {
        Some(target_language) if options.mode == BilingualMode::Replace => {
            patch_opf_language(opf, target_language)?
        }
        Some(target_language) if options.mode.is_append() => {
            patch_opf_bilingual_language(opf, target_language)?
        }
        _ => opf.to_string(),
    };

    if let Some(creator) = options.creator.as_deref() {
        patched = patch_opf_creator(&patched, creator)?;
    }

    if let Some(href) = stylesheet_href {
        patched = patch_opf_stylesheet_manifest(&patched, href)?;
    }

    Ok(patched)
}

/// Replace-mode language patch rewrites only the PRIMARY `dc:language`;
/// secondary language tags are metadata about the book's contents and must
/// survive translation into another language (audit EPUB-5). For RTL target
/// languages, it also updates `<spine page-progression-direction="rtl">` (and
/// switches an explicit `"rtl"` spine back to `"ltr"` for LTR targets).
fn patch_opf_language(opf: &str, target_language: &str) -> Result<String> {
    let language_tag = epub_language_tag(target_language);
    let target_rtl = is_rtl_language_tag(&language_tag);
    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Vec::new());
    let mut in_language = false;
    let mut wrote_language = false;
    let mut found_language = false;
    let mut touched_spine = false;

    loop {
        match reader.read_event()? {
            Event::Start(element)
                if !found_language
                    && local_name(element.name().as_ref().as_bytes()) == b"language" =>
            {
                found_language = true;
                in_language = true;
                wrote_language = false;
                writer.write_event(Event::Start(element))?;
            }
            Event::Empty(element)
                if !found_language
                    && local_name(element.name().as_ref().as_bytes()) == b"language" =>
            {
                found_language = true;
                writer.write_event(Event::Start(element.to_owned()))?;
                writer.write_event(Event::Text(BytesText::new(&language_tag)))?;
                writer.write_event(Event::End(element.to_end()))?;
            }
            Event::Start(element) if local_name(element.name().as_ref().as_bytes()) == b"spine" => {
                if let Some(updated) = rewrite_spine_progression_direction(&element, target_rtl)? {
                    touched_spine = true;
                    writer.write_event(Event::Start(updated))?;
                } else {
                    writer.write_event(Event::Start(element))?;
                }
            }
            Event::Empty(element) if local_name(element.name().as_ref().as_bytes()) == b"spine" => {
                if let Some(updated) = rewrite_spine_progression_direction(&element, target_rtl)? {
                    touched_spine = true;
                    writer.write_event(Event::Empty(updated))?;
                } else {
                    writer.write_event(Event::Empty(element))?;
                }
            }
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) if in_language => {
                if !wrote_language {
                    writer.write_event(Event::Text(BytesText::new(&language_tag)))?;
                    wrote_language = true;
                }
            }
            Event::End(element)
                if in_language && local_name(element.name().as_ref().as_bytes()) == b"language" =>
            {
                if !wrote_language {
                    writer.write_event(Event::Text(BytesText::new(&language_tag)))?;
                }
                in_language = false;
                writer.write_event(Event::End(element))?;
            }
            Event::Eof => break,
            event => writer.write_event(event)?,
        }
    }

    if !found_language && !touched_spine {
        return Ok(opf.to_string());
    }

    String::from_utf8(writer.into_inner()).map_err(|err| {
        BookforgeError::InvalidInput(format!("patched OPF language is not valid UTF-8: {err}"))
    })
}

fn rewrite_spine_progression_direction(
    source: &quick_xml::events::BytesStart<'_>,
    target_rtl: bool,
) -> Result<Option<quick_xml::events::BytesStart<'static>>> {
    let mut existing_ppd: Option<String> = None;
    let mut attrs = Vec::<(String, String)>::new();
    for attr in source.attributes() {
        let attr = attr.map_err(|err| BookforgeError::InvalidInput(err.to_string()))?;
        let key = String::from_utf8_lossy(attr.key.as_ref().as_bytes()).into_owned();
        let value = attr
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
            .into_owned();
        if key == "page-progression-direction" {
            existing_ppd = Some(value);
        } else {
            attrs.push((key, value));
        }
    }
    let desired = if target_rtl {
        Some("rtl")
    } else if existing_ppd
        .as_deref()
        .is_some_and(|v| v.eq_ignore_ascii_case("rtl"))
    {
        Some("ltr")
    } else {
        None
    };
    let Some(desired) = desired else {
        return Ok(None);
    };
    let name = source.name().as_ref().to_owned();
    let mut element = quick_xml::events::BytesStart::new(name);
    for (k, v) in &attrs {
        element.push_attribute((k.as_str(), v.as_str()));
    }
    element.push_attribute(("page-progression-direction", desired));
    Ok(Some(element))
}

fn patch_opf_bilingual_language(opf: &str, target_language: &str) -> Result<String> {
    let language_tag = epub_language_tag(target_language);
    if opf_language_tags(opf)?
        .iter()
        .any(|existing| existing.eq_ignore_ascii_case(&language_tag))
    {
        return Ok(opf.to_string());
    }

    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Vec::new());
    let mut in_language = false;
    let mut found_language = false;
    let mut inserted = false;
    let mut language_end_name: Option<Vec<u8>> = None;

    loop {
        match reader.read_event()? {
            Event::Start(element)
                if local_name(element.name().as_ref().as_bytes()) == b"language" =>
            {
                found_language = true;
                in_language = true;
                language_end_name = Some(element.name().as_ref().as_bytes().to_vec());
                writer.write_event(Event::Start(element))?;
            }
            Event::Empty(element)
                if local_name(element.name().as_ref().as_bytes()) == b"language" =>
            {
                found_language = true;
                let end = element.to_end();
                let end_name = end.name().as_ref().as_bytes().to_vec();
                writer.write_event(Event::Start(element.to_owned()))?;
                writer.write_event(Event::End(end))?;
                if !inserted {
                    write_language_element(&mut writer, &end_name, &language_tag)?;
                    inserted = true;
                }
            }
            Event::End(element)
                if in_language && local_name(element.name().as_ref().as_bytes()) == b"language" =>
            {
                in_language = false;
                let end_name = language_end_name
                    .take()
                    .unwrap_or_else(|| element.name().as_ref().as_bytes().to_vec());
                writer.write_event(Event::End(element))?;
                if !inserted {
                    write_language_element(&mut writer, &end_name, &language_tag)?;
                    inserted = true;
                }
            }
            Event::Eof => break,
            event => writer.write_event(event)?,
        }
    }

    if !found_language {
        return Ok(opf.to_string());
    }

    String::from_utf8(writer.into_inner()).map_err(|err| {
        BookforgeError::InvalidInput(format!(
            "patched bilingual OPF language is not valid UTF-8: {err}"
        ))
    })
}

fn opf_language_tags(opf: &str) -> Result<Vec<String>> {
    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(false);
    let mut in_language = false;
    let mut tags = Vec::new();

    loop {
        match reader.read_event()? {
            Event::Start(element)
                if local_name(element.name().as_ref().as_bytes()) == b"language" =>
            {
                in_language = true;
            }
            Event::Text(text) if in_language => {
                let value = text.html_content();
                let value = value.trim();
                if !value.is_empty() {
                    tags.push(value.to_string());
                }
            }
            Event::CData(text) if in_language => {
                let value = text.as_ref();
                let value = value.trim();
                if !value.is_empty() {
                    tags.push(value.to_string());
                }
            }
            Event::End(element)
                if local_name(element.name().as_ref().as_bytes()) == b"language" =>
            {
                in_language = false;
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(tags)
}

fn write_language_element(
    writer: &mut Writer<Vec<u8>>,
    name: &[u8],
    language_tag: &str,
) -> Result<()> {
    let name = String::from_utf8_lossy(name);
    writer.write_event(Event::Start(quick_xml::events::BytesStart::new(
        name.as_ref(),
    )))?;
    writer.write_event(Event::Text(BytesText::new(language_tag)))?;
    writer.write_event(Event::End(BytesEnd::new(name.as_ref())))?;
    Ok(())
}

fn patch_opf_stylesheet_manifest(opf: &str, href: &str) -> Result<String> {
    if opf_manifest_has_href(opf, href)? {
        return Ok(opf.to_string());
    }

    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Vec::new());
    let mut in_manifest = false;
    let mut inserted = false;
    let item_id = unique_manifest_id(opf, "bookforge-bilingual-css")?;

    loop {
        match reader.read_event()? {
            Event::Start(element)
                if local_name(element.name().as_ref().as_bytes()) == b"manifest" =>
            {
                in_manifest = true;
                writer.write_event(Event::Start(element))?;
            }
            Event::End(element)
                if in_manifest && local_name(element.name().as_ref().as_bytes()) == b"manifest" =>
            {
                write_stylesheet_manifest_item(&mut writer, &item_id, href)?;
                inserted = true;
                in_manifest = false;
                writer.write_event(Event::End(element))?;
            }
            Event::Eof => break,
            event => writer.write_event(event)?,
        }
    }

    if !inserted {
        return Ok(opf.to_string());
    }

    String::from_utf8(writer.into_inner()).map_err(|err| {
        BookforgeError::InvalidInput(format!("patched OPF manifest is not valid UTF-8: {err}"))
    })
}

fn opf_manifest_has_href(opf: &str, href: &str) -> Result<bool> {
    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(false);

    loop {
        match reader.read_event()? {
            Event::Start(element) | Event::Empty(element)
                if local_name(element.name().as_ref().as_bytes()) == b"item" =>
            {
                if attr_value_unescaped(&element, b"href")?.as_deref() == Some(href) {
                    return Ok(true);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(false)
}

fn unique_manifest_id(opf: &str, base: &str) -> Result<String> {
    let mut ids = HashSet::new();
    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(false);

    loop {
        match reader.read_event()? {
            Event::Start(element) | Event::Empty(element)
                if local_name(element.name().as_ref().as_bytes()) == b"item" =>
            {
                if let Some(id) = attr_value_unescaped(&element, b"id")? {
                    ids.insert(id);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    if !ids.contains(base) {
        return Ok(base.to_string());
    }
    for ordinal in 2usize.. {
        let candidate = format!("{base}-{ordinal}");
        if !ids.contains(&candidate) {
            return Ok(candidate);
        }
    }

    unreachable!("unbounded manifest id search should always return")
}

fn write_stylesheet_manifest_item(
    writer: &mut Writer<Vec<u8>>,
    item_id: &str,
    href: &str,
) -> Result<()> {
    let mut item = quick_xml::events::BytesStart::new("item");
    item.push_attribute(("id", item_id));
    item.push_attribute(("href", href));
    item.push_attribute(("media-type", "text/css"));
    writer.write_event(Event::Empty(item))?;
    Ok(())
}

pub fn epub_language_tag(language: &str) -> String {
    let trimmed = language.trim();
    if trimmed.is_empty() {
        return trimmed.to_string();
    }
    let lower = trimmed.to_ascii_lowercase();
    if lower
        .chars()
        .all(|ch| ch.is_ascii_alphanumeric() || ch == '-')
        && (lower.len() <= 3 || lower.contains('-'))
    {
        return lower;
    }
    match lower.as_str() {
        "english" => "en",
        "english (us)" | "american english" => "en-US",
        "english (uk)" | "british english" => "en-GB",
        "italian" => "it",
        "french" => "fr",
        "french (canada)" | "canadian french" => "fr-CA",
        "german" => "de",
        "spanish" => "es",
        "spanish (latin america)" | "latin american spanish" => "es-419",
        "portuguese" => "pt",
        "portuguese (portugal)" | "european portuguese" => "pt-PT",
        "brazilian portuguese" | "portuguese (brazil)" => "pt-BR",
        "japanese" => "ja",
        "chinese" => "zh",
        "chinese (simplified)" | "simplified chinese" => "zh-Hans",
        "chinese (traditional)" | "traditional chinese" => "zh-Hant",
        "korean" => "ko",
        "russian" => "ru",
        "ukrainian" => "uk",
        "arabic" => "ar",
        "hebrew" => "he",
        "persian" | "farsi" => "fa",
        "urdu" => "ur",
        "dutch" => "nl",
        "polish" => "pl",
        "romanian" => "ro",
        "czech" => "cs",
        "slovak" => "sk",
        "slovenian" => "sl",
        "hungarian" => "hu",
        "bulgarian" => "bg",
        "croatian" => "hr",
        "serbian" => "sr",
        "catalan" => "ca",
        "greek" => "el",
        "turkish" => "tr",
        "hindi" => "hi",
        "bengali" => "bn",
        "tamil" => "ta",
        "telugu" => "te",
        "indonesian" => "id",
        "malay" => "ms",
        "vietnamese" => "vi",
        "thai" => "th",
        "swahili" => "sw",
        "swedish" => "sv",
        "norwegian" => "no",
        "danish" => "da",
        "finnish" => "fi",
        "icelandic" => "is",
        "estonian" => "et",
        "latvian" => "lv",
        "lithuanian" => "lt",
        "latin" => "la",
        "esperanto" => "eo",
        "toki pona" => "tok",
        // Unknown language names (multi-word, non-ASCII, unmapped) cannot
        // be emitted verbatim: `lang="Haitian Creole"` is not a valid
        // BCP 47 tag and fails EPUBCheck. `und` is the BCP 47 code for
        // "undetermined", which keeps the attribute present (§9b.9) and
        // the document valid.
        _ => "und",
    }
    .to_string()
}

fn patch_opf_creator(opf: &str, creator: &str) -> Result<String> {
    let mut reader = Reader::from_str(opf);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Vec::new());
    let mut in_creator = false;
    let mut wrote_creator = false;
    let mut found_creator = false;
    let mut inserted_creator = false;

    loop {
        match reader.read_event()? {
            Event::Start(element)
                if !found_creator
                    && local_name(element.name().as_ref().as_bytes()) == b"creator" =>
            {
                found_creator = true;
                in_creator = true;
                wrote_creator = false;
                writer.write_event(Event::Start(element))?;
            }
            Event::Empty(element)
                if !found_creator
                    && local_name(element.name().as_ref().as_bytes()) == b"creator" =>
            {
                found_creator = true;
                writer.write_event(Event::Start(element.to_owned()))?;
                writer.write_event(Event::Text(BytesText::new(creator)))?;
                writer.write_event(Event::End(element.to_end()))?;
            }
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_) if in_creator => {
                if !wrote_creator {
                    writer.write_event(Event::Text(BytesText::new(creator)))?;
                    wrote_creator = true;
                }
            }
            Event::End(element)
                if in_creator && local_name(element.name().as_ref().as_bytes()) == b"creator" =>
            {
                if !wrote_creator {
                    writer.write_event(Event::Text(BytesText::new(creator)))?;
                }
                in_creator = false;
                writer.write_event(Event::End(element))?;
            }
            Event::End(element)
                if !found_creator
                    && !inserted_creator
                    && local_name(element.name().as_ref().as_bytes()) == b"metadata" =>
            {
                let mut creator_element = quick_xml::events::BytesStart::new("dc:creator");
                creator_element.push_attribute(("xmlns:dc", "http://purl.org/dc/elements/1.1/"));
                writer.write_event(Event::Start(creator_element))?;
                writer.write_event(Event::Text(BytesText::new(creator)))?;
                writer.write_event(Event::End(BytesEnd::new("dc:creator")))?;
                inserted_creator = true;
                writer.write_event(Event::End(element))?;
            }
            Event::Eof => break,
            event => writer.write_event(event)?,
        }
    }

    if !found_creator && !inserted_creator {
        return Ok(opf.to_string());
    }
    String::from_utf8(writer.into_inner()).map_err(|err| {
        BookforgeError::InvalidInput(format!("creator-patched OPF is not valid UTF-8: {err}"))
    })
}

fn patch_xhtml_language(xhtml: &str, target_language: &str) -> Result<String> {
    let language_tag = epub_language_tag(target_language);
    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Vec::new());
    let mut source_root_primary: Option<String> = None;
    let mut translate_no_stack: Vec<bool> = Vec::new();

    loop {
        match reader.read_event()? {
            Event::Start(element) => {
                let local = local_name(element.name().as_ref().as_bytes()).to_vec();
                let is_tno = element_has_translate_no(&element)?;
                let in_tno = translate_no_stack.last().copied().unwrap_or(false) || is_tno;
                translate_no_stack.push(in_tno);
                if local.as_slice() == b"html" {
                    source_root_primary = element_primary_language(&element)?;
                    write_xhtml_root_with_language(&mut writer, &element, &language_tag, false)?;
                } else if !in_tno
                    && is_language_container_tag(&local)
                    && !language_tag.is_empty()
                    && let Some(ref src_primary) = source_root_primary
                    && element_primary_language(&element)?.as_deref() == Some(src_primary.as_str())
                {
                    let updated = rewrite_element_language_and_dir(&element, &language_tag)?;
                    writer.write_event(Event::Start(updated))?;
                } else {
                    writer.write_event(Event::Start(element))?;
                }
            }
            Event::Empty(element) => {
                let local = local_name(element.name().as_ref().as_bytes()).to_vec();
                if local.as_slice() == b"html" {
                    write_xhtml_root_with_language(&mut writer, &element, &language_tag, true)?;
                } else {
                    writer.write_event(Event::Empty(element))?;
                }
            }
            Event::End(element) => {
                translate_no_stack.pop();
                writer.write_event(Event::End(element))?;
            }
            Event::Eof => break,
            event => writer.write_event(event)?,
        }
    }

    String::from_utf8(writer.into_inner()).map_err(|err| {
        BookforgeError::InvalidInput(format!("language-patched XHTML is not valid UTF-8: {err}"))
    })
}

fn is_language_container_tag(local: &[u8]) -> bool {
    matches!(
        local,
        b"body"
            | b"section"
            | b"article"
            | b"div"
            | b"main"
            | b"aside"
            | b"header"
            | b"footer"
            | b"nav"
    )
}

fn primary_language_subtag(tag: &str) -> Option<String> {
    let primary = tag.trim().split('-').next()?.trim();
    if primary.is_empty() {
        None
    } else {
        Some(primary.to_ascii_lowercase())
    }
}

fn element_primary_language(source: &quick_xml::events::BytesStart<'_>) -> Result<Option<String>> {
    for attr in source.attributes() {
        let attr = attr.map_err(|err| BookforgeError::InvalidInput(err.to_string()))?;
        let key = String::from_utf8_lossy(attr.key.as_ref().as_bytes());
        if key == "lang" || key == "xml:lang" {
            let value = attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                .into_owned();
            if let Some(primary) = primary_language_subtag(&value) {
                return Ok(Some(primary));
            }
        }
    }
    Ok(None)
}

fn element_has_translate_no(source: &quick_xml::events::BytesStart<'_>) -> Result<bool> {
    for attr in source.attributes() {
        let attr = attr.map_err(|err| BookforgeError::InvalidInput(err.to_string()))?;
        let key = String::from_utf8_lossy(attr.key.as_ref().as_bytes());
        if key == "translate" {
            let value = attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                .into_owned();
            if value.trim().eq_ignore_ascii_case("no") {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

/// Update explicit `lang`, `xml:lang`, and (when present) `dir` attributes on
/// an element whose prose was replaced into `language_tag`. Elements without
/// explicit language or direction attributes are returned unchanged so they
/// inherit cleanly from `<html>`.
fn rewrite_element_language_and_dir(
    source: &quick_xml::events::BytesStart<'_>,
    language_tag: &str,
) -> Result<quick_xml::events::BytesStart<'static>> {
    if language_tag.is_empty() {
        return Ok(source.to_owned());
    }
    let target_rtl = is_rtl_language_tag(language_tag);
    let mut changed = false;
    let mut attrs = Vec::<(String, String)>::new();
    for attr in source.attributes() {
        let attr = attr.map_err(|err| BookforgeError::InvalidInput(err.to_string()))?;
        let key = String::from_utf8_lossy(attr.key.as_ref().as_bytes()).into_owned();
        let value = attr
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
            .into_owned();
        if key == "lang" || key == "xml:lang" {
            if value != language_tag {
                changed = true;
            }
            attrs.push((key, language_tag.to_string()));
        } else if key == "dir" {
            let desired = if target_rtl { "rtl" } else { "ltr" };
            if !value.eq_ignore_ascii_case(desired) {
                changed = true;
                attrs.push((key, desired.to_string()));
            } else {
                attrs.push((key, value));
            }
        } else {
            attrs.push((key, value));
        }
    }
    if !changed {
        return Ok(source.to_owned());
    }
    let name = source.name().as_ref().to_owned();
    let mut element = quick_xml::events::BytesStart::new(name);
    for (key, value) in &attrs {
        element.push_attribute((key.as_str(), value.as_str()));
    }
    Ok(element)
}

fn write_xhtml_root_with_language(
    writer: &mut Writer<Vec<u8>>,
    source: &quick_xml::events::BytesStart<'_>,
    language_tag: &str,
    empty: bool,
) -> Result<()> {
    let target_rtl = is_rtl_language_tag(language_tag);
    let source_name = source.name();
    let name = source_name.as_ref().to_owned();
    let mut element = quick_xml::events::BytesStart::new(name.as_str());
    let mut attributes = Vec::<(String, String)>::new();
    let mut had_rtl_dir = false;
    for attr in source.attributes() {
        let attr = attr.map_err(|err| BookforgeError::InvalidInput(err.to_string()))?;
        let key = String::from_utf8_lossy(attr.key.as_ref().as_bytes()).into_owned();
        if key == "lang" || key == "xml:lang" {
            continue;
        }
        let value = attr
            .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
            .into_owned();
        if key == "dir" {
            if target_rtl {
                continue;
            }
            if value.trim().eq_ignore_ascii_case("rtl") {
                had_rtl_dir = true;
                continue;
            }
        }
        attributes.push((key, value));
    }
    for (key, value) in &attributes {
        element.push_attribute((key.as_str(), value.as_str()));
    }
    if !language_tag.is_empty() {
        element.push_attribute(("lang", language_tag));
        element.push_attribute(("xml:lang", language_tag));
        if target_rtl {
            element.push_attribute(("dir", "rtl"));
        } else if had_rtl_dir {
            element.push_attribute(("dir", "ltr"));
        }
    }
    if empty {
        writer.write_event(Event::Empty(element))?;
    } else {
        writer.write_event(Event::Start(element))?;
    }
    Ok(())
}

fn inject_stylesheet_link(xhtml: &str, href: &str) -> Result<String> {
    if xhtml_has_stylesheet_href(xhtml, href)? {
        return Ok(xhtml.to_string());
    }

    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Vec::new());
    let mut inserted = false;

    loop {
        match reader.read_event()? {
            Event::End(element) if local_name(element.name().as_ref().as_bytes()) == b"head" => {
                write_stylesheet_link(&mut writer, href)?;
                inserted = true;
                writer.write_event(Event::End(element))?;
            }
            Event::Eof => break,
            event => writer.write_event(event)?,
        }
    }

    if !inserted {
        return Ok(xhtml.to_string());
    }

    String::from_utf8(writer.into_inner()).map_err(|err| {
        BookforgeError::InvalidInput(format!("stylesheet-linked XHTML is not valid UTF-8: {err}"))
    })
}

fn xhtml_has_stylesheet_href(xhtml: &str, href: &str) -> Result<bool> {
    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().trim_text(false);

    loop {
        match reader.read_event()? {
            Event::Start(element) | Event::Empty(element)
                if local_name(element.name().as_ref().as_bytes()) == b"link" =>
            {
                if attr_value_unescaped(&element, b"href")?.as_deref() == Some(href) {
                    return Ok(true);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(false)
}

fn write_stylesheet_link(writer: &mut Writer<Vec<u8>>, href: &str) -> Result<()> {
    let mut link = quick_xml::events::BytesStart::new("link");
    link.push_attribute(("rel", "stylesheet"));
    link.push_attribute(("type", "text/css"));
    link.push_attribute(("href", href));
    writer.write_event(Event::Empty(link))?;
    Ok(())
}

#[derive(Debug, Clone, Copy)]
struct BlockPatch<'a> {
    block: &'a Block,
    translation: &'a str,
}

#[derive(Debug, Clone, Copy)]
struct PatchSpec<'a> {
    dom_path: &'a DomPath,
    block: Option<&'a Block>,
    translation: &'a str,
}

#[derive(Debug)]
struct ElementFrame {
    name: Vec<u8>,
    path: Vec<usize>,
    child_count: usize,
    text_count: usize,
}

#[derive(Debug)]
pub(crate) struct PatchOutcome {
    pub xhtml: String,
    #[cfg_attr(not(test), allow(dead_code))]
    pub skipped_blocks: usize,
    pub skipped_block_reasons: Vec<(String, String)>,
}

#[cfg(test)]
pub(crate) fn patch_xhtml(xhtml: &str, patches: &[(&DomPath, &str)]) -> Result<PatchOutcome> {
    let specs = patches
        .iter()
        .map(|(dom_path, translation)| PatchSpec {
            dom_path,
            block: None,
            translation,
        })
        .collect::<Vec<_>>();
    patch_xhtml_with_specs(xhtml, &specs, &RebuildOptions::default())
}

#[cfg(test)]
fn patch_xhtml_blocks(xhtml: &str, patches: &[BlockPatch<'_>]) -> Result<PatchOutcome> {
    patch_xhtml_blocks_with_options(xhtml, patches, &RebuildOptions::default())
}

fn patch_xhtml_blocks_with_options(
    xhtml: &str,
    patches: &[BlockPatch<'_>],
    options: &RebuildOptions,
) -> Result<PatchOutcome> {
    let specs = patches
        .iter()
        .map(|patch| PatchSpec {
            dom_path: &patch.block.dom_path,
            block: Some(patch.block),
            translation: patch.translation,
        })
        .collect::<Vec<_>>();
    patch_xhtml_with_specs(xhtml, &specs, options)
}

fn patch_xhtml_with_specs(
    xhtml: &str,
    patches: &[PatchSpec<'_>],
    options: &RebuildOptions,
) -> Result<PatchOutcome> {
    let normalized = crate::packed_notes::normalize_packed_notes(xhtml)?;
    let xhtml = normalized.as_ref();
    let mut patch_map = HashMap::with_capacity(patches.len());
    for patch in patches {
        if patch_map
            .insert(patch.dom_path.0.as_slice(), *patch)
            .is_some()
        {
            return Err(BookforgeError::InvalidInput(format!(
                "multiple EPUB translations target the same DOM path {:?}",
                patch.dom_path.0
            )));
        }
    }
    // Every requested patch must find its target. One that does not means
    // the IR and the document disagree, and its translation would vanish.
    let mut matched_paths = HashSet::with_capacity(patches.len());
    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().trim_text(false);
    let mut writer = Writer::new(Vec::new());
    let mut stack = Vec::<ElementFrame>::new();
    let mut skipped_blocks = 0usize;
    let mut skipped_block_reasons: Vec<(String, String)> = Vec::new();
    let mut pending_event = None;

    let target_lang_tag = options
        .target_language
        .as_deref()
        .map(epub_language_tag)
        .filter(|tag| !tag.is_empty());

    loop {
        let event = match pending_event.take() {
            Some(event) => event,
            None => reader.read_event()?,
        };
        match event {
            Event::Start(element) => {
                let name = local_name(element.name().as_ref().as_bytes()).to_vec();
                let path = enter_element(&mut stack, &name);

                if let Some(patch) = patch_map.get(path.as_slice()).copied() {
                    matched_paths.insert(patch.dom_path.0.as_slice());
                    let buffered = buffer_until_matching_end(&mut reader)?;
                    // Headings in hgroup and navigation labels cannot be
                    // followed by arbitrary siblings. Keep their translation
                    // inside the existing heading or link.
                    let inline_only = stack
                        .iter()
                        .any(|frame| matches!(frame.name.as_slice(), b"hgroup" | b"nav"));
                    match options.mode {
                        BilingualMode::Replace => {
                            let skipped_before = skipped_blocks;
                            let mut body_writer = Writer::new(Vec::new());
                            write_replace_block(
                                &mut body_writer,
                                patch,
                                &buffered,
                                &path,
                                &mut skipped_blocks,
                                &mut skipped_block_reasons,
                            )?;
                            let was_skipped = skipped_blocks > skipped_before;
                            if !was_skipped
                                && !element_has_translate_no(&element)?
                                && let Some(ref lang_tag) = target_lang_tag
                            {
                                let updated = rewrite_element_language_and_dir(&element, lang_tag)?;
                                writer.write_event(Event::Start(updated))?;
                            } else {
                                writer.write_event(Event::Start(element.borrow()))?;
                            }
                            writer
                                .get_mut()
                                .extend_from_slice(&body_writer.into_inner());
                            writer.write_event(Event::End(buffered.end.borrow()))?;
                        }
                        BilingualMode::AppendBlock | BilingualMode::AppendText => {
                            writer.write_event(Event::Start(element.borrow()))?;
                            write_append_block(
                                &mut writer,
                                element.borrow(),
                                patch,
                                &buffered,
                                options,
                                &path,
                                &mut skipped_blocks,
                                &mut skipped_block_reasons,
                                inline_only,
                            )?;
                        }
                    }
                    stack.pop();
                } else {
                    writer.write_event(Event::Start(element.borrow()))?;
                }
            }
            Event::Empty(element) => {
                let path = next_child_path(&mut stack);
                if let Some(patch) = patch_map.get(path.as_slice()).copied() {
                    matched_paths.insert(patch.dom_path.0.as_slice());
                    match options.mode {
                        BilingualMode::Replace => {
                            let name = element.name();
                            let name_str = name.as_ref().to_owned();
                            if !element_has_translate_no(&element)?
                                && let Some(ref lang_tag) = target_lang_tag
                            {
                                let updated = rewrite_element_language_and_dir(&element, lang_tag)?;
                                writer.write_event(Event::Start(updated))?;
                            } else {
                                writer.write_event(Event::Start(element.borrow()))?;
                            }
                            writer.write_event(translation_text_event(patch.translation))?;
                            writer.write_event(Event::End(BytesEnd::new(name_str)))?;
                        }
                        BilingualMode::AppendBlock | BilingualMode::AppendText => {
                            writer.write_event(Event::Empty(element.borrow()))?;
                        }
                    }
                } else {
                    writer.write_event(Event::Empty(element.borrow()))?;
                }
            }
            Event::End(element) => {
                writer.write_event(Event::End(element.borrow()))?;
                stack.pop();
            }
            // Text nodes are addressable patch targets: the reader emits
            // standalone blocks for non-whitespace text the block
            // whitelist missed, addressed as parent path plus
            // TEXT_NODE_PATH_BASE + n. Counting must mirror the reader:
            // contiguous text, entity references and CDATA form one node,
            // which consumes one index in its parent frame when its
            // decoded text is not whitespace-only.
            event @ (Event::Text(_) | Event::CData(_) | Event::GeneralRef(_)) => {
                let chunk = read_text_chunk(event, &mut reader)?;
                pending_event = Some(chunk.next);
                let non_whitespace = !chunk.text.trim().is_empty();
                match text_node_patch(&patch_map, &mut stack, non_whitespace) {
                    Some(patch) => {
                        matched_paths.insert(patch.dom_path.0.as_slice());
                        // Extraction trims loose text, but its surrounding
                        // whitespace still separates it from neighbouring
                        // inline elements and must survive the patch.
                        let leading =
                            &chunk.text[..chunk.text.len() - chunk.text.trim_start().len()];
                        let trailing = &chunk.text[chunk.text.trim_end().len()..];
                        let trimmed = PatchSpec {
                            translation: patch.translation.trim(),
                            ..patch
                        };
                        match options.mode {
                            BilingualMode::Replace => {
                                write_plain_text(&mut writer, leading)?;
                                writer.write_event(translation_text_event(trimmed.translation))?;
                                write_plain_text(&mut writer, trailing)?;
                            }
                            BilingualMode::AppendBlock
                                if stack.iter().any(|frame| {
                                    matches!(
                                        frame.name.as_slice(),
                                        b"nav" | b"a" | b"span" | b"hgroup"
                                    )
                                }) =>
                            {
                                write_events(&mut writer, &chunk.events)?;
                                write_inline_translation_span(&mut writer, trimmed, &[], options)?;
                                write_plain_text(&mut writer, trailing)?;
                            }
                            BilingualMode::AppendText => {
                                write_events(&mut writer, &chunk.events)?;
                                write_inline_translation_span(&mut writer, trimmed, &[], options)?;
                                write_plain_text(&mut writer, trailing)?;
                            }
                            BilingualMode::AppendBlock => {
                                write_events(&mut writer, &chunk.events)?;
                                write_translation_element_for_patch(
                                    &mut writer,
                                    "p",
                                    &[TRANSLATION_CLASS],
                                    trimmed,
                                    &[],
                                    options,
                                )?;
                            }
                        }
                    }
                    None => write_events(&mut writer, &chunk.events)?,
                }
            }
            Event::Eof => break,
            event => {
                writer.write_event(event.borrow())?;
            }
        }
    }

    if matched_paths.len() < patch_map.len() {
        let mut unmatched = patch_map
            .keys()
            .filter(|path| !matched_paths.contains(*path))
            .collect::<Vec<_>>();
        unmatched.sort();
        let described = unmatched
            .iter()
            .map(
                |path| match patch_map.get(*path).and_then(|patch| patch.block) {
                    Some(block) => format!("block '{}' at {path:?}", block.id.0),
                    None => format!("{path:?}"),
                },
            )
            .collect::<Vec<_>>();
        return Err(BookforgeError::InvalidInput(format!(
            "EPUB translation target(s) not found in the document: {}",
            described.join(", ")
        )));
    }

    let xhtml = String::from_utf8(writer.into_inner()).map_err(|err| {
        BookforgeError::InvalidInput(format!("patched XHTML is not valid UTF-8: {err}"))
    })?;

    Ok(PatchOutcome {
        xhtml,
        skipped_blocks,
        skipped_block_reasons,
    })
}

struct BufferedBlock {
    events: Vec<Event<'static>>,
    end: BytesEnd<'static>,
    has_inline_children: bool,
}

fn buffer_until_matching_end(reader: &mut Reader<&[u8]>) -> Result<BufferedBlock> {
    let mut events = Vec::new();
    let mut depth = 0usize;
    let mut has_inline_children = false;

    loop {
        match reader.read_event()? {
            Event::Start(element) => {
                depth += 1;
                has_inline_children = true;
                events.push(Event::Start(element).into_owned());
            }
            Event::Empty(element) => {
                has_inline_children = true;
                events.push(Event::Empty(element).into_owned());
            }
            Event::End(element) => {
                if depth == 0 {
                    return Ok(BufferedBlock {
                        events,
                        end: element.into_owned(),
                        has_inline_children,
                    });
                }
                depth -= 1;
                events.push(Event::End(element).into_owned());
            }
            Event::Eof => {
                return Err(BookforgeError::InvalidInput(
                    "unexpected end of XHTML while buffering block contents".to_string(),
                ));
            }
            event => events.push(event.into_owned()),
        }
    }
}

fn record_skipped_patch(
    patch: PatchSpec<'_>,
    skipped_blocks: &mut usize,
    skipped_block_reasons: &mut Vec<(String, String)>,
    reason: String,
) {
    *skipped_blocks += 1;
    if let Some(block) = patch.block {
        skipped_block_reasons.push((block.id.0.clone(), reason));
    }
}

fn write_replace_block(
    writer: &mut Writer<Vec<u8>>,
    patch: PatchSpec<'_>,
    buffered: &BufferedBlock,
    path: &[usize],
    skipped_blocks: &mut usize,
    skipped_block_reasons: &mut Vec<(String, String)>,
) -> Result<()> {
    if patch.translation.trim().is_empty() {
        write_events_without_visible_text(writer, &buffered.events)?;
        return Ok(());
    }
    if buffered.has_inline_children {
        match patch
            .block
            .map(|_| render_marked_translation(patch.translation, &buffered.events))
        {
            Some(Ok(events)) => {
                for event in &events {
                    writer.write_event(event.borrow())?;
                }
            }
            Some(Err(error)) => {
                record_skipped_patch(
                    patch,
                    skipped_blocks,
                    skipped_block_reasons,
                    format!("inline markers could not be applied: {error}"),
                );
                tracing::warn!(
                    block_path = ?path,
                    error = %error,
                    "preserving original block contents: translated inline markers could not be applied",
                );
                write_events(writer, &buffered.events)?;
            }
            None => {
                record_skipped_patch(
                    patch,
                    skipped_blocks,
                    skipped_block_reasons,
                    "inline patch did not include block marker metadata".to_string(),
                );
                tracing::warn!(
                    block_path = ?path,
                    "preserving original block contents: inline patch did not include block marker metadata",
                );
                write_events(writer, &buffered.events)?;
            }
        }
    } else {
        writer.write_event(translation_text_event(patch.translation))?;
    }
    Ok(())
}

fn write_events_without_visible_text(
    writer: &mut Writer<Vec<u8>>,
    events: &[Event<'static>],
) -> Result<()> {
    for event in events {
        if !matches!(
            event,
            Event::Text(_) | Event::CData(_) | Event::GeneralRef(_)
        ) {
            writer.write_event(event.borrow())?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn write_append_block(
    writer: &mut Writer<Vec<u8>>,
    original_start: quick_xml::events::BytesStart<'_>,
    patch: PatchSpec<'_>,
    buffered: &BufferedBlock,
    options: &RebuildOptions,
    path: &[usize],
    skipped_blocks: &mut usize,
    skipped_block_reasons: &mut Vec<(String, String)>,
    inline_only: bool,
) -> Result<()> {
    if !source_has_visible_text(&buffered.events) || patch.translation.trim().is_empty() {
        write_events(writer, &buffered.events)?;
        writer.write_event(Event::End(buffered.end.borrow()))?;
        return Ok(());
    }

    let mut action = append_action(&original_start, patch, options.mode);
    if inline_only
        && (matches!(action, AppendAction::SiblingParagraph { .. })
            || matches!(
                local_name(original_start.name().as_ref().as_bytes()),
                b"a" | b"span"
            ))
    {
        action = AppendAction::InlineAtEnd;
    }
    match action {
        AppendAction::Skip => {
            write_events(writer, &buffered.events)?;
            writer.write_event(Event::End(buffered.end.borrow()))?;
        }
        AppendAction::SiblingParagraph { classes } => {
            write_events(writer, &buffered.events)?;
            writer.write_event(Event::End(buffered.end.borrow()))?;
            let _ = write_translation_element_for_patch(
                writer,
                "p",
                &classes,
                patch,
                &buffered.events,
                options,
            )
            .inspect_err(|error| {
                record_skipped_patch(
                    patch,
                    skipped_blocks,
                    skipped_block_reasons,
                    format!("appended translation could not be rendered: {error}"),
                );
                tracing::warn!(
                    block_path = ?path,
                    error = %error,
                    "preserving source-only block: appended translation could not be rendered",
                );
            });
        }
        AppendAction::NestedParagraph => {
            write_events(writer, &buffered.events)?;
            let _ = write_translation_element_for_patch(
                writer,
                "p",
                &[TRANSLATION_CLASS],
                patch,
                &buffered.events,
                options,
            )
            .inspect_err(|error| {
                record_skipped_patch(
                    patch,
                    skipped_blocks,
                    skipped_block_reasons,
                    format!("nested translation could not be rendered: {error}"),
                );
                tracing::warn!(
                    block_path = ?path,
                    error = %error,
                    "preserving source-only block: nested translation could not be rendered",
                );
            });
            writer.write_event(Event::End(buffered.end.borrow()))?;
        }
        AppendAction::InlineAtEnd => {
            write_events(writer, &buffered.events)?;
            let _ = write_inline_translation_span(writer, patch, &buffered.events, options)
                .inspect_err(|error| {
                    record_skipped_patch(
                        patch,
                        skipped_blocks,
                        skipped_block_reasons,
                        format!("inline translation could not be rendered: {error}"),
                    );
                    tracing::warn!(
                        block_path = ?path,
                        error = %error,
                        "preserving source-only block: inline translation could not be rendered",
                    );
                });
            writer.write_event(Event::End(buffered.end.borrow()))?;
        }
        AppendAction::InlineInLastParagraph => {
            write_events_with_inline_in_last_paragraph(
                writer,
                patch,
                &buffered.events,
                options,
                skipped_blocks,
                skipped_block_reasons,
                path,
            )?;
            writer.write_event(Event::End(buffered.end.borrow()))?;
        }
    }

    Ok(())
}

#[derive(Debug, Clone)]
enum AppendAction {
    Skip,
    SiblingParagraph { classes: Vec<String> },
    NestedParagraph,
    InlineAtEnd,
    InlineInLastParagraph,
}

fn append_action(
    original_start: &quick_xml::events::BytesStart<'_>,
    patch: PatchSpec<'_>,
    mode: BilingualMode,
) -> AppendAction {
    if patch
        .block
        .is_some_and(|block| matches!(block.kind, bookforge_core::ir::BlockKind::Code))
    {
        return AppendAction::Skip;
    }

    let element_name = original_start.name();
    let name = local_name(element_name.as_ref().as_bytes());
    match mode {
        BilingualMode::Replace => AppendAction::Skip,
        BilingualMode::AppendBlock => match name {
            b"p" | b"blockquote" | b"figcaption" | b"aside" => AppendAction::SiblingParagraph {
                classes: vec![TRANSLATION_CLASS.to_string()],
            },
            b"h1" | b"h2" | b"h3" | b"h4" | b"h5" | b"h6" => AppendAction::SiblingParagraph {
                classes: heading_translation_classes(original_start),
            },
            // A sibling of <caption> sits directly inside <table>, where
            // <p> is invalid; captions allow flow content, so nest instead.
            b"li" | b"td" | b"th" | b"caption" => AppendAction::NestedParagraph,
            _ => AppendAction::Skip,
        },
        BilingualMode::AppendText => match name {
            b"p" | b"li" | b"h1" | b"h2" | b"h3" | b"h4" | b"h5" | b"h6" | b"figcaption"
            | b"caption" | b"td" | b"th" => AppendAction::InlineAtEnd,
            b"blockquote" | b"aside" => AppendAction::InlineInLastParagraph,
            _ => AppendAction::Skip,
        },
    }
}

fn heading_translation_classes(original_start: &quick_xml::events::BytesStart<'_>) -> Vec<String> {
    let mut classes = attr_value_unescaped(original_start, b"class")
        .ok()
        .flatten()
        .map(|value| {
            value
                .split_whitespace()
                .map(ToOwned::to_owned)
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    classes.push(TRANSLATION_CLASS.to_string());
    classes.push(HEADING_TRANSLATION_CLASS.to_string());
    dedupe_classes(classes)
}

fn dedupe_classes(classes: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    classes
        .into_iter()
        .filter(|class| !class.is_empty() && seen.insert(class.clone()))
        .collect()
}

fn write_events(writer: &mut Writer<Vec<u8>>, events: &[Event<'_>]) -> Result<()> {
    for event in events {
        writer.write_event(event.borrow())?;
    }
    Ok(())
}

fn write_plain_text(writer: &mut Writer<Vec<u8>>, text: &str) -> Result<()> {
    if !text.is_empty() {
        writer.write_event(Event::Text(BytesText::new(text)))?;
    }
    Ok(())
}

fn source_has_visible_text(events: &[Event<'static>]) -> bool {
    events.iter().any(|event| match event {
        Event::Text(text) => !text.html_content().trim().is_empty(),
        Event::CData(text) => !text.trim().is_empty(),
        // Entity-only text (`&#1043;&#1044;`) is visible text too.
        Event::GeneralRef(reference) => {
            resolve_general_ref(reference).is_ok_and(|value| !value.trim().is_empty())
        }
        _ => false,
    })
}

fn write_events_with_inline_in_last_paragraph(
    writer: &mut Writer<Vec<u8>>,
    patch: PatchSpec<'_>,
    events: &[Event<'static>],
    options: &RebuildOptions,
    skipped_blocks: &mut usize,
    skipped_block_reasons: &mut Vec<(String, String)>,
    path: &[usize],
) -> Result<()> {
    let insert_at = events.iter().rposition(
        |event| matches!(event, Event::End(end) if local_name(end.name().as_ref().as_bytes()) == b"p"),
    );

    if let Some(insert_at) = insert_at {
        for (index, event) in events.iter().enumerate() {
            if index == insert_at {
                let _ = write_inline_translation_span(writer, patch, events, options)
                    .inspect_err(|error| {
                        record_skipped_patch(
                            patch,
                            skipped_blocks,
                            skipped_block_reasons,
                            format!("inline translation could not be rendered: {error}"),
                        );
                        tracing::warn!(
                            block_path = ?path,
                            error = %error,
                            "preserving source-only block: inline translation could not be rendered",
                        );
                    });
            }
            writer.write_event(event.borrow())?;
        }
    } else {
        write_events(writer, events)?;
        let _ =
            write_inline_translation_span(writer, patch, events, options).inspect_err(|error| {
                record_skipped_patch(
                    patch,
                    skipped_blocks,
                    skipped_block_reasons,
                    format!("inline translation could not be rendered: {error}"),
                );
                tracing::warn!(
                    block_path = ?path,
                    error = %error,
                    "preserving source-only block: inline translation could not be rendered",
                );
            });
    }

    Ok(())
}

fn write_inline_translation_span(
    writer: &mut Writer<Vec<u8>>,
    patch: PatchSpec<'_>,
    original_events: &[Event<'static>],
    options: &RebuildOptions,
) -> Result<()> {
    let rendered = render_translation_for_append(patch, original_events)?;
    writer.write_event(translation_text_event(&options.bilingual_separator))?;
    write_translation_element(writer, "span", &[TRANSLATION_CLASS], options, &rendered)
}

fn write_translation_element_for_patch(
    writer: &mut Writer<Vec<u8>>,
    element_name: &str,
    classes: &[impl AsRef<str>],
    patch: PatchSpec<'_>,
    original_events: &[Event<'static>],
    options: &RebuildOptions,
) -> Result<()> {
    let rendered = render_translation_for_append(patch, original_events)?;
    write_translation_element(writer, element_name, classes, options, &rendered)
}

fn render_translation_for_append(
    patch: PatchSpec<'_>,
    original_events: &[Event<'static>],
) -> Result<Vec<Event<'static>>> {
    if let Some(_block) = patch.block {
        let rendered = marked_translation_rendered(patch.translation, original_events)?;
        let mut events = flatten_block_level_events(rendered);
        // Keep the original fragment targets and their backlinks unique.
        // Cloned links still point at the original targets, even across files.
        for event in &mut events {
            if let Event::Start(element) | Event::Empty(element) = event {
                let mut copy = element.clone();
                copy.clear_attributes();
                let anchor = local_name(element.name().as_ref().as_bytes()) == b"a";
                for attr in element.attributes() {
                    let attr = attr.map_err(|err| BookforgeError::InvalidInput(err.to_string()))?;
                    let key = attr.key.as_ref().as_bytes();
                    if !matches!(key, b"id" | b"xml:id") && !(anchor && key == b"name") {
                        copy.push_attribute(attr);
                    }
                }
                *element = copy;
            }
        }
        return Ok(events);
    }
    Ok(vec![translation_text_event(patch.translation)])
}

/// Appended translations are wrapped in a single `<p>` or `<span>`.
/// When the source block owns child block markup (a `<blockquote>` with
/// child `<p>`s, an `<li>` with a nested paragraph), the inline-marker
/// template reproduces those block elements inside the wrapper, emitting
/// invalid nestings like `<p><p>…</p></p>` or `<span><p>…</p></span>`.
/// Drop block-level tags from the rendered translation, keep their
/// content, and separate former siblings with a single space. Verbatim
/// (suppressed-subtree) events are never flattened: raw script/SVG/MathML
/// bytes must survive untouched.
fn flatten_block_level_events(events: Vec<RenderedEvent>) -> Vec<Event<'static>> {
    let mut output: Vec<RenderedEvent> = Vec::with_capacity(events.len());
    let mut dropped_any = false;
    for rendered in events {
        // Verbatim suppressed-subtree bytes are never flattened and never
        // trimmed away afterwards.
        if rendered.verbatim {
            output.push(rendered);
            continue;
        }
        let block_level = match &rendered.event {
            Event::Start(element) | Event::Empty(element) => {
                is_block_level_name(local_name(element.name().as_ref().as_bytes()))
            }
            Event::End(element) => {
                is_block_level_name(local_name(element.name().as_ref().as_bytes()))
            }
            _ => false,
        };
        if block_level {
            dropped_any = true;
            if matches!(rendered.event, Event::End(_) | Event::Empty(_)) {
                push_flatten_separator(&mut output);
            }
            continue;
        }
        output.push(rendered);
    }

    if dropped_any {
        while let Some(last) = output.last() {
            let trims = !last.verbatim
                && match &last.event {
                    Event::Text(text) => text.html_content().trim().is_empty(),
                    _ => false,
                };
            if !trims {
                break;
            }
            output.pop();
        }
    }

    output.into_iter().map(|rendered| rendered.event).collect()
}

fn push_flatten_separator(output: &mut Vec<RenderedEvent>) {
    if !output.is_empty() && !last_event_ends_with_whitespace(output) {
        output.push(RenderedEvent::plain(Event::Text(
            BytesText::new(" ").into_owned(),
        )));
    }
}

fn last_event_ends_with_whitespace(events: &[RenderedEvent]) -> bool {
    matches!(
        events.last(),
        Some(RenderedEvent { event: Event::Text(text), .. }) if text_ends_with_whitespace(text)
    )
}

fn text_ends_with_whitespace(text: &BytesText<'_>) -> bool {
    text.html_content()
        .chars()
        .next_back()
        .is_some_and(char::is_whitespace)
}

fn write_translation_element(
    writer: &mut Writer<Vec<u8>>,
    element_name: &str,
    classes: &[impl AsRef<str>],
    options: &RebuildOptions,
    content: &[Event<'static>],
) -> Result<()> {
    let class_attr = classes
        .iter()
        .map(|class| class.as_ref())
        .collect::<Vec<_>>()
        .join(" ");
    let mut element = quick_xml::events::BytesStart::new(element_name);
    element.push_attribute(("class", class_attr.as_str()));
    let lang_attr = options
        .target_language
        .as_deref()
        .map(epub_language_tag)
        .unwrap_or_default();
    if !lang_attr.is_empty() {
        element.push_attribute(("lang", lang_attr.as_str()));
        if is_rtl_language_tag(&lang_attr) {
            element.push_attribute(("dir", "rtl"));
        }
    }
    writer.write_event(Event::Start(element))?;
    write_events(writer, content)?;
    writer.write_event(Event::End(BytesEnd::new(element_name)))?;
    Ok(())
}

pub fn is_rtl_language_tag(language_tag: &str) -> bool {
    let primary = language_tag
        .split('-')
        .next()
        .unwrap_or(language_tag)
        .to_ascii_lowercase();
    matches!(
        primary.as_str(),
        "ar" | "he" | "fa" | "ur" | "yi" | "ps" | "sd" | "ug"
    )
}

#[derive(Debug, Clone)]
enum InlineTemplate {
    Paired {
        start: Event<'static>,
        end: BytesEnd<'static>,
    },
    Empty(Event<'static>),
}

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
struct InlineWhitespaceBoundary {
    left: String,
    right: String,
}

#[derive(Debug, Clone)]
struct RenderedEvent {
    event: Event<'static>,
    edge: Option<MarkerEdge>,
    verbatim: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum MarkerEdge {
    Start(String),
    End(String),
}

#[derive(Debug, Clone)]
struct RawCapture {
    id: String,
    root_name: Vec<u8>,
    /// Number of unmatched nested Start events below the root element.
    child_depth: usize,
    events: Vec<Event<'static>>,
}

/// Result of one pass over a buffered block: translations templates for
/// ordinary inline markup, verbatim byte-preserving captures for suppressed
/// subtrees (script/style/svg/math), and the inter-marker whitespace
/// boundaries the source layout depends on.
#[derive(Debug, Default)]
struct BlockScan {
    templates: HashMap<String, InlineTemplate>,
    raw_events: HashMap<String, Vec<Event<'static>>>,
    boundaries: HashSet<InlineWhitespaceBoundary>,
}

impl RenderedEvent {
    fn plain(event: Event<'static>) -> Self {
        Self {
            event,
            edge: None,
            verbatim: false,
        }
    }

    fn marker(event: Event<'static>, edge: MarkerEdge) -> Self {
        Self {
            event,
            edge: Some(edge),
            verbatim: false,
        }
    }

    /// Raw suppressed content is written back byte-for-byte: neither
    /// whitespace restoration nor append-mode flattening may touch it.
    fn verbatim(event: Event<'static>, edge: Option<MarkerEdge>) -> Self {
        Self {
            event,
            edge,
            verbatim: true,
        }
    }
}

/// Splice an opaque subtree back verbatim. Its first and last events carry
/// the marker's edges so a source space between it and a neighbouring
/// marker is restored like a space between two ordinary inline elements.
fn push_raw_subtree(id: &str, events: &[Event<'static>], output: &mut Vec<RenderedEvent>) {
    let last = events.len().saturating_sub(1);
    for (index, event) in events.iter().enumerate() {
        let edge = if index == 0 {
            Some(MarkerEdge::Start(id.to_string()))
        } else if index == last {
            Some(MarkerEdge::End(id.to_string()))
        } else {
            None
        };
        output.push(RenderedEvent::verbatim(event.clone(), edge));
    }
}

fn normalize_marker_whitespace(text: &str) -> String {
    text.replace("</ m>", "</m>")
        .replace("</m >", "</m>")
        .replace("</ m >", "</m>")
        .replace("</ keep>", "</keep>")
        .replace("</keep >", "</keep>")
        .replace("</ keep >", "</keep>")
}

fn render_marked_translation(
    translation: &str,
    original_events: &[Event<'static>],
) -> Result<Vec<Event<'static>>> {
    Ok(marked_translation_rendered(translation, original_events)?
        .into_iter()
        .map(|rendered| rendered.event)
        .collect())
}

/// Marker-aware rendering kept in `RenderedEvent` form so append modes can
/// distinguish ordinary content from verbatim suppressed bytes.
fn marked_translation_rendered(
    translation: &str,
    original_events: &[Event<'static>],
) -> Result<Vec<RenderedEvent>> {
    let normalized = normalize_marker_whitespace(translation);
    let translation = normalized.as_str();
    let scan = scan_block_events(original_events)?;
    if scan.templates.is_empty() && scan.raw_events.is_empty() {
        return Ok(vec![RenderedEvent::plain(translation_text_event(
            translation,
        ))]);
    }

    let mut rendered = Vec::new();
    let mut used = HashSet::new();
    push_marked_fragment(
        translation,
        &scan.templates,
        &scan.raw_events,
        &mut rendered,
        &mut used,
        0,
    )?;

    // Membership is unordered, but diagnostics and emitted raw subtrees stay sorted.
    let mut missing = scan
        .templates
        .keys()
        .filter(|id| !used.contains(*id))
        .cloned()
        .collect::<Vec<_>>();
    missing.sort();
    if !missing.is_empty() {
        return Err(BookforgeError::InvalidInput(format!(
            "translation is missing required inline marker(s): {}",
            missing.join(", ")
        )));
    }

    // Suppressed subtrees whose markers the translation omitted are still
    // emitted, at tail position: script/style/svg/math content must never
    // disappear merely because a model dropped its atomic marker.
    let mut untouched = scan
        .raw_events
        .keys()
        .filter(|id| !used.contains(*id))
        .cloned()
        .collect::<Vec<_>>();
    untouched.sort();
    for id in untouched {
        if let Some(events) = scan.raw_events.get(&id) {
            push_raw_subtree(&id, events, &mut rendered);
        }
    }

    restore_inline_boundary_spaces(&mut rendered, &scan.boundaries);
    Ok(rendered)
}

/// Single pass assigning template ids exactly like the reader does:
/// every Start/Empty inside an active block consumes one SHARED ordinal,
/// prefixed `m` or `r` respectively. The root of a suppressed subtree is
/// atomic and takes an `r` id; elements nested inside it consume none on
/// either side of the protocol.
/// The reader draws paired and empty marker ids from one counter
/// (`BlockBuilder::next_marker`), so splitting into two independent
/// sequences here desynchronizes any block mixing paired children with
/// self-closing siblings: a valid marked translation would reference an
/// unknown id and silently degrade to untranslated source bytes.
/// That symmetry keeps reader- and writer-side marker ids aligned for
/// patching (audit EPUB-3), while script/style/svg/math subtrees are
/// captured verbatim instead of becoming translatable templates.
fn scan_block_events(events: &[Event<'static>]) -> Result<BlockScan> {
    const STACK_UNDERFLOW: &str = "inline template stack underflow while scanning block contents";

    let mut scan = BlockScan::default();
    // Each open element's id plus the Start event needed later to build the
    // paired template. Opaque subtrees never enter the stack: their bytes
    // live in `raw_events` rather than a template.
    let mut stack = Vec::<(String, Event<'static>)>::new();
    let mut marker_ordinal = 0usize;
    let mut pending_left = None::<String>;
    let mut saw_whitespace = false;
    let mut raw_capture: Option<RawCapture> = None;

    for event in events {
        // While capturing raw suppressed bytes nothing else is interpreted.
        if let Some(capture) = raw_capture.as_mut() {
            match event {
                Event::Start(_) => capture.child_depth += 1,
                Event::End(end) => {
                    capture.events.push(event.clone());
                    if capture.child_depth == 0
                        && local_name(end.name().as_ref().as_bytes())
                            == capture.root_name.as_slice()
                    {
                        let capture = raw_capture.take().expect("checked above");
                        pending_left = Some(capture.id.clone());
                        saw_whitespace = false;
                        scan.raw_events.insert(capture.id, capture.events);
                    } else {
                        capture.child_depth = capture.child_depth.saturating_sub(1);
                    }
                    continue;
                }
                _ => {}
            }
            capture.events.push(event.clone());
            continue;
        }

        match event {
            Event::Start(element) => {
                let name = local_name(element.name().as_ref().as_bytes()).to_vec();
                // Opaque subtrees are atomic reference markers (`rN`), like
                // empty elements; ordinary children are paired (`mN`).
                let opaque = opaque_subtree(element, true)?;
                let id = marker_id(if opaque { "r" } else { "m" }, marker_ordinal);
                marker_ordinal += 1;
                insert_pending_boundary(
                    &mut scan.boundaries,
                    pending_left.take(),
                    saw_whitespace,
                    &id,
                );
                saw_whitespace = false;
                if opaque {
                    raw_capture = Some(RawCapture {
                        id,
                        root_name: name,
                        child_depth: 0,
                        events: vec![event.clone()],
                    });
                } else {
                    stack.push((id, event.clone()));
                }
            }
            Event::Empty(element) => {
                let id = marker_id("r", marker_ordinal);
                marker_ordinal += 1;
                insert_pending_boundary(
                    &mut scan.boundaries,
                    pending_left.take(),
                    saw_whitespace,
                    &id,
                );
                pending_left = Some(id.clone());
                saw_whitespace = false;
                scan.templates
                    .insert(id, InlineTemplate::Empty(Event::Empty(element.clone())));
            }
            Event::End(end) => {
                let Some((id, start)) = stack.pop() else {
                    return Err(BookforgeError::InvalidInput(STACK_UNDERFLOW.to_string()));
                };
                pending_left = Some(id.clone());
                saw_whitespace = false;
                scan.templates.insert(
                    id,
                    InlineTemplate::Paired {
                        start,
                        end: end.clone(),
                    },
                );
            }
            Event::Text(_)
            | Event::CData(_)
            | Event::GeneralRef(_)
            | Event::Comment(_)
            | Event::PI(_)
            | Event::Decl(_) => {
                if let Some(is_whitespace) = event_text_is_whitespace(event)?
                    && pending_left.is_some()
                {
                    if is_whitespace {
                        saw_whitespace = true;
                    } else {
                        pending_left = None;
                        saw_whitespace = false;
                    }
                }
            }
            _ => {}
        }
    }

    if raw_capture.is_some() {
        return Err(BookforgeError::InvalidInput(
            "suppressed element inside block was not closed".to_string(),
        ));
    }
    if !stack.is_empty() {
        return Err(BookforgeError::InvalidInput(
            "inline template stack was not empty after collecting original events".to_string(),
        ));
    }

    Ok(scan)
}

fn insert_pending_boundary(
    boundaries: &mut HashSet<InlineWhitespaceBoundary>,
    left: Option<String>,
    saw_whitespace: bool,
    right: &str,
) {
    if let Some(left) = left
        && saw_whitespace
    {
        boundaries.insert(InlineWhitespaceBoundary {
            left,
            right: right.to_string(),
        });
    }
}

fn event_text_is_whitespace(event: &Event<'static>) -> Result<Option<bool>> {
    let value = match event {
        Event::Text(text) => text.html_content().into_owned(),
        Event::CData(text) => text.to_string(),
        Event::GeneralRef(reference) => {
            if let Some(ch) = reference
                .resolve_char_ref()
                .map_err(|err| BookforgeError::InvalidInput(err.to_string()))?
            {
                ch.to_string()
            } else {
                let name = reference.as_ref();
                quick_xml::escape::resolve_html5_entity(name)
                    .unwrap_or(name)
                    .to_string()
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(value.chars().all(char::is_whitespace)))
}

fn restore_inline_boundary_spaces(
    rendered: &mut Vec<RenderedEvent>,
    boundaries: &HashSet<InlineWhitespaceBoundary>,
) {
    if boundaries.is_empty() {
        return;
    }

    // Cache the next visible character once. Empty/nested markers must not
    // cause repeated scans over the same suffix.
    let mut following = vec![None; rendered.len() + 1];
    for index in (0..rendered.len()).rev() {
        following[index] = event_text(&rendered[index].event)
            .and_then(|text| text.chars().next())
            .or(following[index + 1]);
    }

    let original = std::mem::take(rendered);
    rendered.reserve(original.len());
    let mut events = original.into_iter().enumerate().peekable();
    let mut previous = None;
    while let Some((index, event)) = events.next() {
        previous = event_text(&event.event)
            .and_then(|text| text.chars().next_back())
            .or(previous);
        let needs_space = match (
            &event.edge,
            events.peek().and_then(|(_, next)| next.edge.as_ref()),
        ) {
            (Some(MarkerEdge::End(left)), Some(MarkerEdge::Start(right))) => {
                previous.is_some_and(is_word_char)
                    && following[index + 1].is_some_and(is_word_char)
                    && boundaries.contains(&InlineWhitespaceBoundary {
                        left: left.clone(),
                        right: right.clone(),
                    })
            }
            _ => false,
        };
        rendered.push(event);
        if needs_space {
            rendered.push(RenderedEvent::plain(Event::Text(
                BytesText::new(" ").into_owned(),
            )));
            // Inserted spaces affect later boundaries across empty markers.
            previous = Some(' ');
        }
    }
}

fn event_text<'a>(event: &'a Event<'static>) -> Option<std::borrow::Cow<'a, str>> {
    match event {
        Event::Text(text) => Some(std::borrow::Cow::Borrowed(text.as_ref())),
        Event::CData(text) => Some(std::borrow::Cow::Borrowed(text.as_ref())),
        _ => None,
    }
}

fn is_word_char(ch: char) -> bool {
    ch.is_alphanumeric()
}

#[allow(clippy::too_many_arguments)]
fn push_marked_fragment(
    mut text: &str,
    templates: &HashMap<String, InlineTemplate>,
    raw_events: &HashMap<String, Vec<Event<'static>>>,
    output: &mut Vec<RenderedEvent>,
    used: &mut HashSet<String>,
    depth: usize,
) -> Result<()> {
    if depth >= MAX_MARKER_DEPTH {
        return Err(BookforgeError::InvalidInput(format!(
            "translation nests formatting markers deeper than {MAX_MARKER_DEPTH} levels; refusing to recurse"
        )));
    }

    while let Some(index) = text.find('<') {
        push_text_event(&text[..index], output);
        let tag = &text[index..];

        if let Some(open) = parse_paired_marker_open(tag) {
            let tag_name = open.tag_name;
            let id = open.id;
            if used.contains(&id) {
                return Err(BookforgeError::InvalidInput(format!(
                    "translation contains a duplicate formatting marker '{id}'. The LLM copied the marker twice."
                )));
            }

            let after_open = &tag[open.len..];
            let close_start = find_matching_marker_close(after_open, &tag_name)?;
            let close_len = format!("</{tag_name}>").len();
            let inner = &after_open[..close_start];
            let after_close = &after_open[close_start + close_len..];

            match templates.get(&id) {
                Some(InlineTemplate::Paired { start, end }) => {
                    output.push(RenderedEvent::marker(
                        start.clone(),
                        MarkerEdge::Start(id.clone()),
                    ));
                    used.insert(id.clone());
                    push_marked_fragment(inner, templates, raw_events, output, used, depth + 1)?;
                    output.push(RenderedEvent::marker(
                        Event::End(end.clone()),
                        MarkerEdge::End(id),
                    ));
                }
                Some(InlineTemplate::Empty(_)) => {
                    return Err(BookforgeError::InvalidInput(format!(
                        "inline marker '{id}' was returned as paired markup but was empty in the source"
                    )));
                }
                None => {
                    return Err(BookforgeError::InvalidInput(format!(
                        "translation contains unknown inline marker '{id}'"
                    )));
                }
            }

            text = after_close;
        } else if let Some(empty) = parse_empty_marker(tag) {
            let id = empty.id;
            if used.contains(&id) {
                return Err(BookforgeError::InvalidInput(format!(
                    "translation contains a duplicate formatting marker '{id}'. The LLM copied the marker twice."
                )));
            }

            match templates.get(&id) {
                Some(InlineTemplate::Empty(event)) => {
                    used.insert(id.clone());
                    output.push(RenderedEvent::plain(event.clone()));
                }
                Some(InlineTemplate::Paired { .. }) => {
                    return Err(BookforgeError::InvalidInput(format!(
                        "inline marker '{id}' was returned as empty markup but was paired in the source"
                    )));
                }
                None => {
                    // An opaque subtree (script/style/svg/math) is one atomic
                    // marker; its original bytes are spliced back verbatim.
                    let Some(events) = raw_events.get(&id) else {
                        return Err(BookforgeError::InvalidInput(format!(
                            "translation contains unknown inline marker '{id}'"
                        )));
                    };
                    push_raw_subtree(&id, events, output);
                    used.insert(id);
                }
            }

            text = &tag[empty.len..];
        } else {
            push_text_event("<", output);
            text = &tag[1..];
        }
    }

    push_text_event(text, output);
    Ok(())
}

fn push_text_event(text: &str, output: &mut Vec<RenderedEvent>) {
    if !text.is_empty() {
        output.push(RenderedEvent::plain(translation_text_event(text)));
    }
}

/// Model text escapes exactly once: entity-like sequences (`&amp;`,
/// numeric references) are normalized to their characters and the
/// serializer re-escapes them, so pre-escaped LLM output no longer
/// double-escapes (audit EPUB-13). Unknown references pass through
/// literally and are escaped like any other ampersand text.
fn translation_text_event(text: &str) -> Event<'static> {
    Event::Text(BytesText::new(&normalize_translation_entities(text)).into_owned())
}

fn find_matching_marker_close(text: &str, tag_name: &str) -> Result<usize> {
    // Needle construction is hoisted so pathological long translations do
    // not rebuild it per iteration (audit EPUB-10 quadratic behaviour).
    let close = format!("</{tag_name}>");
    let open_needle = find_marker_open_needle(tag_name);
    let mut depth = 0usize;
    let mut offset = 0usize;

    loop {
        let remaining = &text[offset..];
        let next_close = remaining.find(&close);
        // Only openings before this close can affect its nesting depth.
        // Searching the entire suffix rescans all later siblings for every
        // marker, even when this marker closes immediately.
        let next_open = remaining[..next_close.unwrap_or(remaining.len())].find(&open_needle);

        match (next_open, next_close) {
            (_, Some(close_index))
                if next_open.is_none_or(|open_index| close_index < open_index) =>
            {
                if depth == 0 {
                    return Ok(offset + close_index);
                }
                depth -= 1;
                offset += close_index + close.len();
            }
            (None, Some(close_index)) => {
                if depth == 0 {
                    return Ok(offset + close_index);
                }
                depth -= 1;
                offset += close_index + close.len();
            }
            (Some(open_index), _) => {
                let absolute = offset + open_index;
                let after_open = &text[absolute..];
                let Some(end) = after_open.find('>') else {
                    return Err(BookforgeError::InvalidInput(format!(
                        "inline marker '<{tag_name}>' is missing a closing '>'"
                    )));
                };
                depth += 1;
                offset = absolute + end + 1;
            }
            (None, None) => {
                return Err(BookforgeError::InvalidInput(format!(
                    "inline marker '<{tag_name}>' is missing closing tag '{close}'"
                )));
            }
        }
    }
}

fn find_marker_open_needle(tag_name: &str) -> String {
    if matches!(tag_name, "m" | "keep") {
        format!("<{tag_name} ")
    } else {
        format!("<{tag_name}>")
    }
}

/// Consume one text-node index in the enclosing frame and return the
/// matching patch translation, if any. Whitespace-only nodes consume no
/// index, mirroring the reader's counting rule.
fn text_node_patch<'a>(
    patch_map: &HashMap<&[usize], PatchSpec<'a>>,
    stack: &mut [ElementFrame],
    non_whitespace: bool,
) -> Option<PatchSpec<'a>> {
    if !non_whitespace {
        return None;
    }
    let frame = stack.last_mut()?;
    let mut path = frame.path.clone();
    path.push(TEXT_NODE_PATH_BASE + frame.text_count);
    frame.text_count += 1;
    patch_map.get(path.as_slice()).copied()
}

fn enter_element(stack: &mut Vec<ElementFrame>, name: &[u8]) -> Vec<usize> {
    let path = next_child_path(stack);
    stack.push(ElementFrame {
        name: name.to_vec(),
        path: path.clone(),
        child_count: 0,
        text_count: 0,
    });
    path
}

fn next_child_path(stack: &mut [ElementFrame]) -> Vec<usize> {
    let Some(parent) = stack.last_mut() else {
        return vec![0];
    };
    let child_index = parent.child_count;
    parent.child_count += 1;
    let mut path = parent.path.clone();
    path.push(child_index);
    path
}

#[cfg(test)]
mod tests {
    use super::*;
    use bookforge_core::ir::{BlockId, BlockKind, InlineMark, ProtectedSpan, SectionId, TextRun};

    fn marker_stress_fixture(count: usize) -> (Vec<Event<'static>>, String) {
        let mut events = Vec::new();
        let mut translation = String::new();
        for id in 1..=count {
            if id > 1 {
                events.push(Event::Text(BytesText::new(" ")));
            }
            events.push(Event::Start(quick_xml::events::BytesStart::new("span")));
            events.push(Event::Text(BytesText::new("source")));
            events.push(Event::End(BytesEnd::new("span")));
            translation.push_str(&format!("<m{id}>word</m{id}>"));
        }
        (events, translation)
    }

    #[test]
    fn matching_marker_close_respects_nesting_and_malformed_openings() {
        for (text, tag) in [
            ("<m1>inner</m1>outer</m1>", "m1"),
            ("<m id=\"m2\">inner</m>outer</m>", "m"),
            ("<keep id=\"m2\">inner</keep>outer</keep>", "keep"),
        ] {
            assert_eq!(
                find_matching_marker_close(text, tag).unwrap(),
                text.rfind(&format!("</{tag}>")).unwrap()
            );
        }
        assert_eq!(
            find_matching_marker_close("é</m1><m1>later", "m1").unwrap(),
            2
        );
        assert!(
            find_matching_marker_close("<m id=\"broken\"", "m")
                .unwrap_err()
                .to_string()
                .contains("missing a closing '>'")
        );
        assert!(
            find_matching_marker_close("<m1>inner</m1>", "m1")
                .unwrap_err()
                .to_string()
                .contains("missing closing tag")
        );
    }

    #[test]
    fn inline_spacing_across_empty_and_nonword_spans_is_preserved() {
        let (events, _) = marker_stress_fixture(3);
        for (words, expected) in [
            (
                ["one", "", "two"],
                "<span>one</span> <span></span><span>two</span>",
            ),
            (
                ["", "one", "two"],
                "<span></span><span>one</span> <span>two</span>",
            ),
            (
                ["one", "!", "two"],
                "<span>one</span><span>!</span><span>two</span>",
            ),
            (
                ["é", "中", "two"],
                "<span>é</span> <span>中</span> <span>two</span>",
            ),
            (
                ["one ", "two", ""],
                "<span>one </span><span>two</span><span></span>",
            ),
        ] {
            let translation = words
                .iter()
                .enumerate()
                .map(|(i, word)| format!("<m{}>{word}</m{}>", i + 1, i + 1))
                .collect::<String>();
            let rendered = marked_translation_rendered(&translation, &events).unwrap();
            let mut writer = Writer::new(Vec::new());
            for item in rendered {
                writer.write_event(item.event).unwrap();
            }
            assert_eq!(String::from_utf8(writer.into_inner()).unwrap(), expected);
        }
    }

    #[test]
    fn dense_inline_markers_preserve_order_and_spacing() {
        let (events, translation) = marker_stress_fixture(512);
        let rendered = marked_translation_rendered(&translation, &events).unwrap();
        let mut writer = Writer::new(Vec::new());
        for item in rendered {
            writer.write_event(item.event).unwrap();
        }
        assert_eq!(
            String::from_utf8(writer.into_inner()).unwrap(),
            vec!["<span>word</span>"; 512].join(" ")
        );
        let duplicate = format!("{translation}<m512>again</m512>");
        assert!(
            marked_translation_rendered(&duplicate, &events)
                .unwrap_err()
                .to_string()
                .contains("duplicate formatting marker 'm512'")
        );
    }

    #[test]
    #[ignore = "manual timing probe; no machine-speed assertion"]
    fn benchmark_dense_inline_markers() {
        for count in [32, 256, 2048] {
            let (events, translation) = marker_stress_fixture(count);
            let start = std::time::Instant::now();
            for _ in 0..20 {
                let rendered = marked_translation_rendered(
                    std::hint::black_box(&translation),
                    std::hint::black_box(&events),
                )
                .unwrap();
                assert_eq!(rendered.len(), count * 4 - 1);
                std::hint::black_box(rendered);
            }
            eprintln!(
                "markers={count} iterations=20 elapsed_us={}",
                start.elapsed().as_micros()
            );
        }
    }

    #[test]
    fn patch_opf_language_sets_target_language_tag() {
        let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:language>en</dc:language>
  </metadata>
</package>"#;

        let patched = patch_opf_language(opf, "Italian").expect("language should patch");

        assert!(patched.contains("<dc:language>it</dc:language>"));
        validate_xml(&patched).expect("patched OPF should remain XML");
    }

    #[test]
    fn patch_opf_bilingual_language_adds_secondary_target_language() {
        let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:language>en</dc:language>
  </metadata>
</package>"#;

        let patched = patch_opf_bilingual_language(opf, "Italian").expect("language should patch");

        assert!(patched.contains("<dc:language>en</dc:language>"));
        assert!(patched.contains("<dc:language>it</dc:language>"));
        validate_xml(&patched).expect("patched OPF should remain XML");
    }

    #[test]
    fn xhtml_resource_name_matches_html_extensions_case_insensitively() {
        assert!(is_xhtml_resource_name("chapter.xhtml"));
        assert!(is_xhtml_resource_name("OPS/Text/CHAPTER.HTML"));
        assert!(is_xhtml_resource_name("Text/chapter.HtM"));
        assert!(!is_xhtml_resource_name("toc.ncx"));
        assert!(!is_xhtml_resource_name("styles/bookforge-bilingual.css"));
        assert!(!is_xhtml_resource_name("chapter"));
    }

    #[test]
    fn append_block_adds_paragraph_sibling_with_lang() {
        let xhtml = "<root><p>Original</p></root>";
        let block = plain_block(
            "b_000000",
            DomPath(vec![0, 0]),
            BlockKind::Paragraph,
            "Original",
        );
        let outcome = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Tradotto",
            }],
            &append_options(BilingualMode::AppendBlock),
        )
        .expect("patch should succeed");

        assert!(
            outcome.xhtml.contains(
                r#"<p>Original</p><p class="bookforge-translation" lang="it">Tradotto</p>"#
            )
        );
        validate_xml(&outcome.xhtml).expect("append-block output should re-parse");
    }

    #[test]
    fn append_text_adds_inline_span_with_configured_separator() {
        let xhtml = "<root><p>Original</p></root>";
        let block = plain_block(
            "b_000000",
            DomPath(vec![0, 0]),
            BlockKind::Paragraph,
            "Original",
        );
        let mut options = append_options(BilingualMode::AppendText);
        options.bilingual_separator = " -- ".to_string();
        let outcome = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Tradotto",
            }],
            &options,
        )
        .expect("patch should succeed");

        assert!(outcome.xhtml.contains(
            r#"<p>Original -- <span class="bookforge-translation" lang="it">Tradotto</span></p>"#
        ));
        validate_xml(&outcome.xhtml).expect("append-text output should re-parse");
    }

    #[test]
    fn dashboard_language_choices_have_epub_tags() {
        for (label, tag) in [
            ("Italian", "it"),
            ("Spanish", "es"),
            ("French", "fr"),
            ("German", "de"),
            ("Japanese", "ja"),
            ("Korean", "ko"),
            ("Portuguese", "pt"),
            ("Chinese (Simplified)", "zh-Hans"),
            ("Chinese (Traditional)", "zh-Hant"),
        ] {
            assert_eq!(epub_language_tag(label), tag);
        }
    }

    #[test]
    fn epub_language_tag_maps_known_names_and_falls_back_to_und() {
        assert_eq!(epub_language_tag("Italian"), "it");
        assert_eq!(epub_language_tag("Toki Pona"), "tok");
        assert_eq!(epub_language_tag("Brazilian Portuguese"), "pt-BR");
        assert_eq!(epub_language_tag("it"), "it");
        assert_eq!(epub_language_tag("pt-BR"), "pt-br");
        assert_eq!(epub_language_tag(""), "");
        // Unmapped multi-word names must not leak into lang attributes.
        assert_eq!(epub_language_tag("Haitian Creole"), "und");
        assert_eq!(epub_language_tag("Neapolitan"), "und");
    }

    #[test]
    fn patch_opf_creator_replaces_damaged_unknown_metadata() {
        let opf = r#"<package xmlns:dc="http://purl.org/dc/elements/1.1/"><metadata><dc:creator role="aut">Unknown</dc:creator></metadata></package>"#;
        let patched = patch_opf_creator(opf, "Roberto Vannacci").expect("creator should patch");

        assert!(patched.contains(">Roberto Vannacci</dc:creator>"));
        assert!(!patched.contains(">Unknown</dc:creator>"));
    }

    #[test]
    fn patch_opf_creator_inserts_creator_when_metadata_has_none() {
        let opf = r#"<package xmlns="http://www.idpf.org/2007/opf"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:language>it</dc:language></metadata></package>"#;
        let patched = patch_opf_creator(opf, "Roberto Vannacci").expect("creator should insert");

        assert!(patched.contains(">Roberto Vannacci</dc:creator>"));
        validate_xml(&patched).expect("creator-patched OPF should remain XML");
    }

    #[test]
    fn patch_xhtml_language_replaces_empty_and_source_language_attributes() {
        let source = r#"<?xml version="1.0"?><html xmlns="http://www.w3.org/1999/xhtml" lang="" xml:lang="en"><body><p>toki</p></body></html>"#;
        let patched = patch_xhtml_language(source, "Toki Pona").expect("language should patch");

        assert!(patched.contains("lang=\"tok\""));
        assert!(patched.contains("xml:lang=\"tok\""));
        assert!(!patched.contains("xml:lang=\"en\""));
        validate_xml(&patched).expect("patched XHTML should stay valid");
    }

    #[test]
    fn append_translation_for_rtl_target_sets_dir_attribute() {
        let xhtml = "<root><p>Original</p></root>";
        let block = plain_block(
            "b_000000",
            DomPath(vec![0, 0]),
            BlockKind::Paragraph,
            "Original",
        );
        let mut options = append_options(BilingualMode::AppendBlock);
        options.target_language = Some("Arabic".to_string());
        let outcome = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Target",
            }],
            &options,
        )
        .expect("patch should succeed");

        assert!(
            outcome
                .xhtml
                .contains(r#"<p class="bookforge-translation" lang="ar" dir="rtl">Target</p>"#)
        );
        validate_xml(&outcome.xhtml).expect("rtl append output should re-parse");
    }

    #[test]
    fn append_block_heading_uses_paragraph_with_original_and_heading_classes() {
        let xhtml = r#"<root><h2 class="title">Chapter</h2></root>"#;
        let block = plain_block(
            "b_000000",
            DomPath(vec![0, 0]),
            BlockKind::Heading(2),
            "Chapter",
        );
        let outcome = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Capitolo",
            }],
            &append_options(BilingualMode::AppendBlock),
        )
        .expect("patch should succeed");

        assert!(outcome.xhtml.contains(
            r#"<p class="title bookforge-translation bookforge-heading-translation" lang="it">Capitolo</p>"#
        ));
        validate_xml(&outcome.xhtml).expect("heading append output should re-parse");
    }

    #[test]
    fn append_block_list_item_and_table_cell_use_nested_paragraphs() {
        let options = append_options(BilingualMode::AppendBlock);
        let list = "<root><ul><li>Item</li></ul></root>";
        let list_block = plain_block(
            "b_000000",
            DomPath(vec![0, 0, 0]),
            BlockKind::ListItem,
            "Item",
        );
        let list_outcome = patch_xhtml_blocks_with_options(
            list,
            &[BlockPatch {
                block: &list_block,
                translation: "Elemento",
            }],
            &options,
        )
        .expect("list patch should succeed");
        assert!(
            list_outcome.xhtml.contains(
                r#"<li>Item<p class="bookforge-translation" lang="it">Elemento</p></li>"#
            )
        );

        let table = "<root><table><tr><td>Cell</td></tr></table></root>";
        let cell_block = plain_block(
            "b_000001",
            DomPath(vec![0, 0, 0, 0]),
            BlockKind::TableCell,
            "Cell",
        );
        let table_outcome = patch_xhtml_blocks_with_options(
            table,
            &[BlockPatch {
                block: &cell_block,
                translation: "Cella",
            }],
            &options,
        )
        .expect("table patch should succeed");
        assert!(
            table_outcome
                .xhtml
                .contains(r#"<td>Cell<p class="bookforge-translation" lang="it">Cella</p></td>"#)
        );
        validate_xml(&list_outcome.xhtml).expect("list append output should re-parse");
        validate_xml(&table_outcome.xhtml).expect("table append output should re-parse");
    }

    #[test]
    fn append_block_table_caption_uses_nested_translation_paragraph() {
        let xhtml = "<root><table><caption>Caption</caption><tr><td>Cell</td></tr></table></root>";
        let block = plain_block(
            "b_000000",
            DomPath(vec![0, 0, 0]),
            BlockKind::Caption,
            "Caption",
        );
        let outcome = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Didascalia",
            }],
            &append_options(BilingualMode::AppendBlock),
        )
        .expect("caption patch should succeed");

        assert!(
            outcome.xhtml.contains(
                r#"<caption>Caption<p class="bookforge-translation" lang="it">Didascalia</p></caption>"#
            ),
            "caption translation should be nested inside caption, got: {}",
            outcome.xhtml
        );
        assert!(
            !outcome
                .xhtml
                .contains(r#"</caption><p class="bookforge-translation""#),
            "caption translation must not become a table-child sibling, got: {}",
            outcome.xhtml
        );
        validate_xml(&outcome.xhtml).expect("caption append output should re-parse");
    }

    #[test]
    fn append_text_blockquote_inserts_span_inside_last_paragraph() {
        let xhtml = "<root><blockquote><p>Quote</p></blockquote></root>";
        let block = marked_block(
            "b_000000",
            DomPath(vec![0, 0]),
            BlockKind::Quote,
            "<m1>Quote</m1>",
            vec![InlineMark {
                id: "m1".to_string(),
                kind: "p".to_string(),
            }],
        );
        let outcome = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "<m1>Citazione</m1>",
            }],
            &append_options(BilingualMode::AppendText),
        )
        .expect("patch should succeed");

        assert!(
            outcome.xhtml.contains(
                r#"<blockquote><p>Quote / <span class="bookforge-translation" lang="it">Citazione</span></p></blockquote>"#
            ),
            "got: {}",
            outcome.xhtml
        );
        validate_xml(&outcome.xhtml).expect("blockquote append output should re-parse");
    }

    #[test]
    fn append_modes_flatten_child_paragraphs_inside_translation_wrappers() {
        let xhtml = "<root><blockquote><p>Quote one</p><p>Quote two</p></blockquote><ul><li><p>List one</p><p>List two</p></li></ul></root>";
        let quote = marked_block(
            "b_000000",
            DomPath(vec![0, 0]),
            BlockKind::Quote,
            "<m1>Quote one</m1><m2>Quote two</m2>",
            paragraph_marks(),
        );
        let list_item = marked_block(
            "b_000001",
            DomPath(vec![0, 1, 0]),
            BlockKind::ListItem,
            "<m1>List one</m1><m2>List two</m2>",
            paragraph_marks(),
        );

        for mode in [BilingualMode::AppendBlock, BilingualMode::AppendText] {
            let outcome = patch_xhtml_blocks_with_options(
                xhtml,
                &[
                    BlockPatch {
                        block: &quote,
                        translation: "<m1>Quote uno</m1><m2>Quote due</m2>",
                    },
                    BlockPatch {
                        block: &list_item,
                        translation: "<m1>Lista uno</m1><m2>Lista due</m2>",
                    },
                ],
                &append_options(mode),
            )
            .expect("nested child paragraph patch should succeed");

            assert!(
                !outcome
                    .xhtml
                    .contains(r#"<p class="bookforge-translation" lang="it"><p>"#),
                "{mode:?} must not nest child paragraphs inside translation paragraphs: {}",
                outcome.xhtml
            );
            assert!(
                !outcome
                    .xhtml
                    .contains(r#"<span class="bookforge-translation" lang="it"><p>"#),
                "{mode:?} must not nest child paragraphs inside translation spans: {}",
                outcome.xhtml
            );
            assert!(
                outcome.xhtml.contains("Quote uno Quote due"),
                "{mode:?} should join flattened blockquote paragraphs with a space: {}",
                outcome.xhtml
            );
            assert!(
                outcome.xhtml.contains("Lista uno Lista due"),
                "{mode:?} should join flattened list-item paragraphs with a space: {}",
                outcome.xhtml
            );
            validate_xml(&outcome.xhtml).expect("nested append output should re-parse");
        }
    }

    #[test]
    fn flatten_block_level_events_separates_empty_block_markers() {
        let flattened = flatten_block_level_events(vec![
            RenderedEvent::plain(Event::Text(BytesText::new("Before").into_owned())),
            RenderedEvent::plain(Event::Empty(
                quick_xml::events::BytesStart::new("hr").into_owned(),
            )),
            RenderedEvent::plain(Event::Text(BytesText::new("After").into_owned())),
        ]);
        let mut writer = Writer::new(Vec::new());
        write_events(&mut writer, &flattened).expect("flattened events should write");
        let output = String::from_utf8(writer.into_inner()).expect("output should be UTF-8");

        assert_eq!(output, "Before After");
    }

    #[test]
    fn append_modes_skip_code_pre_and_empty_blocks() {
        let options = append_options(BilingualMode::AppendBlock);
        let code = "<root><pre>literal</pre></root>";
        let code_block = plain_block("b_000000", DomPath(vec![0, 0]), BlockKind::Code, "literal");
        let code_outcome = patch_xhtml_blocks_with_options(
            code,
            &[BlockPatch {
                block: &code_block,
                translation: "tradotto",
            }],
            &options,
        )
        .expect("code patch should succeed");
        assert_eq!(code_outcome.xhtml, code);

        let empty = "<root><p></p></root>";
        let empty_block = plain_block("b_000001", DomPath(vec![0, 0]), BlockKind::Paragraph, "");
        let empty_outcome = patch_xhtml_blocks_with_options(
            empty,
            &[BlockPatch {
                block: &empty_block,
                translation: "tradotto",
            }],
            &options,
        )
        .expect("empty patch should succeed");
        assert_eq!(empty_outcome.xhtml, empty);
    }

    #[test]
    fn replace_mode_options_match_default_patch_output() {
        let xhtml = "<root><p>Original</p></root>";
        let block = plain_block(
            "b_000000",
            DomPath(vec![0, 0]),
            BlockKind::Paragraph,
            "Original",
        );
        let patches = [BlockPatch {
            block: &block,
            translation: "Tradotto",
        }];

        let default = patch_xhtml_blocks(xhtml, &patches).expect("default patch should succeed");
        let replace = patch_xhtml_blocks_with_options(xhtml, &patches, &RebuildOptions::default())
            .expect("replace patch should succeed");

        assert_eq!(replace.xhtml, default.xhtml);
        assert_eq!(replace.skipped_blocks, default.skipped_blocks);
    }

    #[test]
    fn escapes_xml_special_characters_in_translation() {
        let xhtml = "<root><p>Original</p></root>";
        let path = DomPath(vec![0, 0]);
        let outcome =
            patch_xhtml(xhtml, &[(&path, "Tom & Jerry <think>")]).expect("patch should succeed");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome.xhtml.contains("Tom &amp; Jerry &lt;think&gt;"),
            "expected escaped translation, got: {}",
            outcome.xhtml,
        );
        validate_xml(&outcome.xhtml).expect("escaped output should re-parse");
    }

    #[test]
    fn preserves_inline_children_and_skips_block() {
        let xhtml = "<root><p>Hello <em>world</em>!</p></root>";
        let path = DomPath(vec![0, 0]);
        let outcome = patch_xhtml(xhtml, &[(&path, "Ciao mondo!")]).expect("patch should succeed");

        assert_eq!(outcome.skipped_blocks, 1);
        assert!(
            outcome.xhtml.contains("<em>world</em>"),
            "inline child must survive, got: {}",
            outcome.xhtml,
        );
        assert!(
            outcome.xhtml.contains("Hello "),
            "original text must survive when block is skipped, got: {}",
            outcome.xhtml,
        );
        assert!(
            !outcome.xhtml.contains("Ciao mondo!"),
            "translation must not be applied when inline children are present, got: {}",
            outcome.xhtml,
        );
        validate_xml(&outcome.xhtml).expect("preserved output should re-parse");
    }

    #[test]
    fn applies_marker_translation_to_inline_children() {
        let xhtml = "<root><p>Hello <em>world</em>!</p></root>";
        let block = block(
            "b_000000",
            DomPath(vec![0, 0]),
            vec![InlineMark {
                id: "m1".to_string(),
                kind: "em".to_string(),
            }],
        );
        let outcome = patch_xhtml_blocks(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Ciao <m1>mondo</m1>!",
            }],
        )
        .expect("patch should succeed");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome.xhtml.contains("<em>mondo</em>"),
            "inline child should be translated through marker, got: {}",
            outcome.xhtml,
        );
        assert!(
            !outcome.xhtml.contains("world"),
            "original inline text should be replaced, got: {}",
            outcome.xhtml,
        );
        validate_xml(&outcome.xhtml).expect("marked output should re-parse");
    }

    #[test]
    fn restores_space_between_adjacent_span_markers() {
        let xhtml = "<root><p><span>a</span> <span>b</span></p></root>";
        let block = block(
            "b_000000",
            DomPath(vec![0, 0]),
            vec![
                InlineMark {
                    id: "m1".to_string(),
                    kind: "span".to_string(),
                },
                InlineMark {
                    id: "m2".to_string(),
                    kind: "span".to_string(),
                },
            ],
        );
        let outcome = patch_xhtml_blocks(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "<m1>verso</m1><m2>Thanatos</m2>",
            }],
        )
        .expect("patch should succeed");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome
                .xhtml
                .contains("<span>verso</span> <span>Thanatos</span>"),
            "writer should restore the source inter-span space, got: {}",
            outcome.xhtml,
        );
        validate_xml(&outcome.xhtml).expect("marked output should re-parse");
    }

    /// The reader hands out paired (`mN`) and empty (`rN`) marker ids from
    /// ONE shared counter; the writer scanner must consume ordinals from a
    /// single stream too, or any block mixing a child element with a
    /// self-closing sibling (reader ids `m1`/`r2`, writer rescan `m1`/`r1`)
    /// would reject its legitimate translation as an unknown marker and
    /// ship untranslated. Regression for the empty-element adjacency bug.
    #[test]
    fn scan_block_events_draws_paired_and_empty_ids_from_one_ordinal_stream() {
        let events = vec![
            Event::Start(quick_xml::events::BytesStart::new("td").into_owned()),
            Event::End(BytesEnd::new("td")),
            Event::Empty(quick_xml::events::BytesStart::new("td").into_owned()),
        ];

        let scan = scan_block_events(&events).expect("scan should succeed");

        let template_ids = scan.templates.keys().cloned().collect::<Vec<_>>();
        assert!(
            scan.templates.contains_key("m1") && template_ids.contains(&"r2".to_string()),
            "writer rescan must reproduce reader ids m1/r2 for paired+empty content, got: {template_ids:?}"
        );
        assert!(!template_ids.contains(&"r1".to_string()));
    }

    #[test]
    fn restores_space_between_adjacent_italic_markers() {
        let xhtml = "<root><p><i>a</i> <i>b</i></p></root>";
        let block = block(
            "b_000000",
            DomPath(vec![0, 0]),
            vec![
                InlineMark {
                    id: "m1".to_string(),
                    kind: "i".to_string(),
                },
                InlineMark {
                    id: "m2".to_string(),
                    kind: "i".to_string(),
                },
            ],
        );
        let outcome = patch_xhtml_blocks(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "<m1>a</m1><m2>b</m2>",
            }],
        )
        .expect("patch should succeed");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome.xhtml.contains("<i>a</i> <i>b</i>"),
            "writer should restore the source inter-italic space, got: {}",
            outcome.xhtml,
        );
        validate_xml(&outcome.xhtml).expect("marked output should re-parse");
    }

    #[test]
    fn restores_space_for_nbsp_only_inline_boundary() {
        let xhtml = "<root><p><span>a</span>&nbsp;<span>b</span></p></root>";
        let block = block(
            "b_000000",
            DomPath(vec![0, 0]),
            vec![
                InlineMark {
                    id: "m1".to_string(),
                    kind: "span".to_string(),
                },
                InlineMark {
                    id: "m2".to_string(),
                    kind: "span".to_string(),
                },
            ],
        );
        let outcome = patch_xhtml_blocks(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "<m1>a</m1><m2>b</m2>",
            }],
        )
        .expect("patch should succeed");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome.xhtml.contains("<span>a</span> <span>b</span>"),
            "writer should restore the source non-breaking inter-span boundary, got: {}",
            outcome.xhtml,
        );
        validate_xml(&outcome.xhtml).expect("marked output should re-parse");
    }

    #[test]
    fn replaces_text_only_block_with_translation() {
        let xhtml = "<root><p>Original</p><p>Other</p></root>";
        let first = DomPath(vec![0, 0]);
        let outcome = patch_xhtml(xhtml, &[(&first, "Tradotto")]).expect("patch should succeed");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(outcome.xhtml.contains("<p>Tradotto</p>"));
        assert!(
            outcome.xhtml.contains("<p>Other</p>"),
            "untargeted block must be untouched"
        );
        validate_xml(&outcome.xhtml).expect("output should re-parse");
    }

    #[test]
    fn patches_stray_text_node() {
        let xhtml = "<root><p>Para</p>tail text<p>Other</p></root>";
        let path = DomPath(vec![0, TEXT_NODE_PATH_BASE]);
        let outcome =
            patch_xhtml(xhtml, &[(&path, "coda tradotta")]).expect("patch should succeed");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome.xhtml.contains("coda tradotta"),
            "stray text node should be replaced, got: {}",
            outcome.xhtml,
        );
        assert!(!outcome.xhtml.contains("tail text"));
        assert!(
            outcome.xhtml.contains("<p>Para</p>") && outcome.xhtml.contains("<p>Other</p>"),
            "sibling elements must be untouched, got: {}",
            outcome.xhtml,
        );
        validate_xml(&outcome.xhtml).expect("output should re-parse");
    }

    #[test]
    fn patches_whole_stray_text_across_entities_and_cdata() {
        let xhtml =
            "<root><p>Head</p>North &amp; South&#8217;s <![CDATA[entire line]]>.<p>Foot</p></root>";
        let path = DomPath(vec![0, TEXT_NODE_PATH_BASE]);
        let outcome = patch_xhtml(xhtml, &[(&path, "La riga intera.")]).unwrap();

        assert_eq!(
            outcome.xhtml,
            "<root><p>Head</p>La riga intera.<p>Foot</p></root>"
        );
    }

    #[test]
    fn replaced_stray_text_keeps_its_surrounding_whitespace() {
        let xhtml = "<root><p>Head</p> loose words <em>tail</em></root>";
        let path = DomPath(vec![0, TEXT_NODE_PATH_BASE]);
        let outcome = patch_xhtml(xhtml, &[(&path, "parole sciolte")]).unwrap();

        assert_eq!(
            outcome.xhtml,
            "<root><p>Head</p> parole sciolte <em>tail</em></root>"
        );
    }

    #[test]
    fn appended_stray_text_keeps_the_space_before_an_inline_sibling() {
        let block = plain_block(
            "b_000000",
            DomPath(vec![0, TEXT_NODE_PATH_BASE]),
            BlockKind::Paragraph,
            "Before",
        );
        let outcome = patch_xhtml_blocks_with_options(
            "<root>Before <em>word</em></root>",
            &[BlockPatch {
                block: &block,
                translation: "Prima",
            }],
            &append_options(BilingualMode::AppendText),
        )
        .unwrap();

        assert!(
            outcome.xhtml.contains("Prima</span> <em>word</em>"),
            "appended text lost its sibling separator: {}",
            outcome.xhtml
        );
        validate_xml(&outcome.xhtml).expect("append output should re-parse");
    }

    #[test]
    fn patch_targets_that_match_nothing_are_rejected() {
        let xhtml = "<root><p>Present</p></root>";
        let present = DomPath(vec![0, 0]);
        let absent = DomPath(vec![0, 7]);
        let error = patch_xhtml(xhtml, &[(&present, "Presente"), (&absent, "Assente")])
            .expect_err("a translation without a target must not vanish");
        assert!(error.to_string().contains("[0, 7]"), "{error}");
    }

    #[test]
    fn two_translations_for_one_dom_path_are_rejected() {
        let xhtml = "<root><p>Only</p></root>";
        let path = DomPath(vec![0, 0]);
        let error = patch_xhtml(xhtml, &[(&path, "Uno"), (&path, "Due")])
            .expect_err("colliding patches must not silently pick one");
        assert!(error.to_string().contains("same DOM path"), "{error}");
    }

    #[test]
    fn validate_xml_rejects_malformed_input() {
        assert!(validate_xml("<root><p>oops</root>").is_err());
    }

    fn append_options(mode: BilingualMode) -> RebuildOptions {
        RebuildOptions {
            target_language: Some("Italian".to_string()),
            creator: None,
            mode,
            bilingual_separator: DEFAULT_APPEND_TEXT_SEPARATOR.to_string(),
            bilingual_style: BilingualStyle::Minimal,
            bilingual_css: None,
        }
    }

    fn plain_block(id: &str, dom_path: DomPath, kind: BlockKind, text: &str) -> Block {
        Block {
            id: BlockId(id.to_string()),
            section_id: SectionId("sec_000000".to_string()),
            kind,
            dom_path,
            text_runs: if text.is_empty() {
                Vec::new()
            } else {
                vec![TextRun {
                    id: "r000000_000".to_string(),
                    text: text.to_string(),
                }]
            },
            inline_marks: Vec::new(),
            protected_spans: Vec::<ProtectedSpan>::new(),
            token_estimate: 4,
        }
    }

    fn block(id: &str, dom_path: DomPath, inline_marks: Vec<InlineMark>) -> Block {
        Block {
            id: BlockId(id.to_string()),
            section_id: SectionId("sec_000000".to_string()),
            kind: BlockKind::Paragraph,
            dom_path,
            text_runs: vec![TextRun {
                id: "r000000_000".to_string(),
                text: "Hello <m1>world</m1>!".to_string(),
            }],
            inline_marks,
            protected_spans: Vec::<ProtectedSpan>::new(),
            token_estimate: 4,
        }
    }

    fn marked_block(
        id: &str,
        dom_path: DomPath,
        kind: BlockKind,
        text: &str,
        inline_marks: Vec<InlineMark>,
    ) -> Block {
        Block {
            id: BlockId(id.to_string()),
            section_id: SectionId("sec_000000".to_string()),
            kind,
            dom_path,
            text_runs: vec![TextRun {
                id: "r000000_000".to_string(),
                text: text.to_string(),
            }],
            inline_marks,
            protected_spans: Vec::<ProtectedSpan>::new(),
            token_estimate: 4,
        }
    }

    fn paragraph_marks() -> Vec<InlineMark> {
        vec![
            InlineMark {
                id: "m1".to_string(),
                kind: "p".to_string(),
            },
            InlineMark {
                id: "m2".to_string(),
                kind: "p".to_string(),
            },
        ]
    }

    fn raw_subtree_block(inline_marks: Vec<InlineMark>) -> Block {
        Block {
            id: BlockId("b_000000".to_string()),
            section_id: SectionId("sec_000000".to_string()),
            kind: BlockKind::Paragraph,
            dom_path: DomPath(vec![0, 0]),
            text_runs: vec![TextRun {
                id: "r000000_000".to_string(),
                text: "Prima <r1/> dopo".to_string(),
            }],
            inline_marks,
            protected_spans: Vec::new(),
            token_estimate: 4,
        }
    }

    #[test]
    fn replace_mode_splices_suppressed_script_bytes_verbatim() {
        let xhtml = r#"<root><p>Before <script type="text/javascript">var x = 1; // keep</script> tail</p></root>"#;
        let block = raw_subtree_block(vec![InlineMark {
            id: "r1".to_string(),
            kind: "script".to_string(),
        }]);
        let outcome = patch_xhtml_blocks(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Prima <r1/> dopo",
            }],
        )
        .expect("scripted paragraph should patch");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome
                .xhtml
                .contains(r#"<script type="text/javascript">var x = 1; // keep</script>"#),
            "raw script bytes must survive verbatim, got: {}",
            outcome.xhtml
        );
        assert!(outcome.xhtml.contains("Prima"), "got: {}", outcome.xhtml);
        assert!(outcome.xhtml.contains("dopo"), "got: {}", outcome.xhtml);
        assert!(
            !outcome.xhtml.contains("Before") && !outcome.xhtml.contains("tail"),
            "source prose must be replaced, got: {}",
            outcome.xhtml
        );
        validate_xml(&outcome.xhtml).expect("output should re-parse");
    }

    #[test]
    fn replace_mode_splices_svg_and_mathml_verbatim() {
        for (inner, kind) in [
            (
                "<svg xmlns=\"http://www.w3.org/2000/svg\"><rect width=\"2\" height=\"2\"/></svg>",
                "svg",
            ),
            ("<math><mi>x</mi><mo>+</mo><mn>1</mn></math>", "math"),
        ] {
            let xhtml = format!("<root><p>B {inner} A</p></root>");
            let block = raw_subtree_block(vec![InlineMark {
                id: "r1".to_string(),
                kind: kind.to_string(),
            }]);
            let outcome = patch_xhtml_blocks(
                &xhtml,
                &[BlockPatch {
                    block: &block,
                    translation: "Prima <r1/> dopo",
                }],
            )
            .unwrap_or_else(|error| panic!("{kind} paragraph should patch: {error}"));

            assert_eq!(outcome.skipped_blocks, 0, "{kind}");
            let expected_start = inner.to_string();
            assert!(
                outcome.xhtml.contains(&expected_start),
                "{kind} bytes must survive: {}",
                outcome.xhtml
            );
            validate_xml(&outcome.xhtml).expect("output should re-parse");
        }
    }

    #[test]
    fn opaque_marker_restores_the_source_space_after_a_paired_marker() {
        let xhtml = "<root><p><em>a</em> <math><mi>x</mi></math></p></root>";
        let block = marked_block(
            "b_000000",
            DomPath(vec![0, 0]),
            BlockKind::Paragraph,
            "<m1>a</m1> <r2/>",
            vec![
                InlineMark {
                    id: "m1".to_string(),
                    kind: "em".to_string(),
                },
                InlineMark {
                    id: "r2".to_string(),
                    kind: "math".to_string(),
                },
            ],
        );
        let outcome = patch_xhtml_blocks(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "<m1>b</m1><r2/>",
            }],
        )
        .unwrap();

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome.xhtml.contains("<em>b</em> <math><mi>x</mi></math>"),
            "got: {}",
            outcome.xhtml
        );
    }

    #[test]
    fn opaque_subtree_returned_as_paired_markup_is_not_a_template() {
        let events = vec![
            Event::Start(quick_xml::events::BytesStart::new("svg").into_owned()),
            Event::Text(BytesText::new("label").into_owned()),
            Event::End(BytesEnd::new("svg")),
        ];
        let error = marked_translation_rendered("<m1>label</m1>", &events)
            .expect_err("an opaque subtree has no paired template");
        assert!(
            error.to_string().contains("unknown inline marker 'm1'"),
            "{error}"
        );
    }

    #[test]
    fn omitted_raw_marker_still_splices_suppressed_content_at_tail() {
        let xhtml = r#"<root><p>Before <style>p { color: red; }</style> tail</p></root>"#;
        let block = raw_subtree_block(vec![InlineMark {
            id: "r1".to_string(),
            kind: "style".to_string(),
        }]);
        let outcome = patch_xhtml_blocks(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Solo traduzione",
            }],
        )
        .expect("missing raw marker must degrade gracefully, not fail");

        assert_eq!(outcome.skipped_blocks, 0);
        assert!(
            outcome.xhtml.contains("<style>p { color: red; }</style>"),
            "style bytes survive even without the marker, got: {}",
            outcome.xhtml
        );
        assert!(outcome.xhtml.contains("Solo traduzione"));
        validate_xml(&outcome.xhtml).expect("output should re-parse");
    }

    #[test]
    fn translation_entity_like_output_is_escaped_exactly_once() {
        let xhtml = "<root><p>Original</p></root>";
        let path = DomPath(vec![0, 0]);
        let outcome = patch_xhtml(xhtml, &[(&path, "A &amp; B &#65; C &#x43; &notanentity;")])
            .expect("patch should succeed");

        assert!(
            !outcome.xhtml.contains("&amp;amp;"),
            "double escaping is gone, got: {}",
            outcome.xhtml
        );
        assert!(
            !outcome.xhtml.contains("&#65;") && !outcome.xhtml.contains("&#x43;"),
            "numeric references are decoded before serialization, got: {}",
            outcome.xhtml
        );
        assert!(
            outcome
                .xhtml
                .contains(">A &amp; B A C C &amp;notanentity;<"),
            "unknown entity stays literal (once-escaped), got: {}",
            outcome.xhtml
        );
        validate_xml(&outcome.xhtml).expect("output should re-parse");
    }

    #[test]
    fn patch_opf_language_replaces_primary_and_keeps_secondary_tags() {
        let opf = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:language>en</dc:language>
    <dc:language>fr</dc:language>
  </metadata>
</package>"#;

        let patched = patch_opf_language(opf, "Italian").expect("language should patch");

        assert_eq!(
            patched.matches(">it<").count(),
            1,
            "primary tag replaced once"
        );
        assert!(
            patched.contains("<dc:language>it</dc:language>"),
            "got: {patched}"
        );
        assert!(
            patched.contains("<dc:language>fr</dc:language>"),
            "secondary dc:language must survive, got: {patched}"
        );
        assert!(!patched.contains("<dc:language>en</dc:language>"));
        validate_xml(&patched).expect("patched OPF should remain XML");
    }

    #[test]
    fn bilingual_navigation_keeps_one_heading_and_translates_the_label_in_its_link() {
        let heading = plain_block("h", DomPath(vec![0, 0]), BlockKind::Heading(2), "Contents");
        let label = plain_block(
            "a",
            DomPath(vec![0, 1, 0, 0]),
            BlockKind::Paragraph,
            "Entry",
        );
        for mode in [BilingualMode::AppendBlock, BilingualMode::AppendText] {
            let result = patch_xhtml_blocks_with_options(
                r##"<nav><h2>Contents</h2><ol><li><a href="#target">Entry</a></li></ol></nav>"##,
                &[
                    BlockPatch {
                        block: &heading,
                        translation: "Indice",
                    },
                    BlockPatch {
                        block: &label,
                        translation: "Voce",
                    },
                ],
                &append_options(mode),
            )
            .unwrap();
            assert!(result.xhtml.contains("Indice</span></h2><ol>"));
            assert!(result.xhtml.contains("Voce</span></a></li>"));
            assert_eq!(result.xhtml.matches("href=").count(), 1);
            assert!(!result.xhtml.contains("<p"));
        }
    }

    #[test]
    fn appended_copy_leaves_note_targets_on_the_original_and_flattens_footers() {
        let block = plain_block("b", DomPath(vec![0, 0]), BlockKind::ListItem, "Source");
        for mode in [BilingualMode::AppendBlock, BilingualMode::AppendText] {
            let result = patch_xhtml_blocks_with_options(
                r##"<ol><li><footer><a id="ref" xml:id="ref" href="#note">Back</a><br id="break"/></footer></li></ol>"##,
                &[BlockPatch { block: &block, translation: "<m1><m2>Indietro</m2><r3/></m1>" }], &append_options(mode)).unwrap();
            assert_eq!(result.xhtml.matches("id=\"ref\"").count(), 2);
            assert_eq!(result.xhtml.matches("id=\"break\"").count(), 1);
            assert_eq!(result.xhtml.matches("href=\"#note\"").count(), 2);
            assert_eq!(result.xhtml.matches("<footer>").count(), 1);
            assert!(result.xhtml.contains("Indietro"));
        }
    }

    #[test]
    fn replace_preserves_nested_protected_markup_and_code() {
        let block = plain_block("b", DomPath(vec![0]), BlockKind::Paragraph, "Before");
        let result = patch_xhtml_blocks(
            r#"<p>Before <code>x + y</code> <span translate="no"><em>Exact</em> text</span> <i>tail</i></p>"#,
            &[BlockPatch { block: &block, translation: "Prima <r1/> <r2/> <m3>dopo</m3>" }]).unwrap();
        assert_eq!(
            result.xhtml,
            r#"<p>Prima <code>x + y</code> <span translate="no"><em>Exact</em> text</span> <i>dopo</i></p>"#
        );
    }

    #[test]
    fn append_block_inside_hgroup_degrades_to_inline_span() {
        let xhtml = r#"<root><hgroup><h1>Title</h1></hgroup></root>"#;
        let block = plain_block(
            "b_000000",
            DomPath(vec![0, 0, 0]),
            BlockKind::Heading(1),
            "Title",
        );
        let outcome = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Titolo",
            }],
            &append_options(BilingualMode::AppendBlock),
        )
        .expect("hgroup patch should succeed");

        assert!(
            outcome.xhtml.contains(
                r#"<h1>Title / <span class="bookforge-translation" lang="it">Titolo</span></h1>"#
            ),
            "translation must degrade to legal inline content inside hgroup, got: {}",
            outcome.xhtml
        );
        assert!(
            !outcome
                .xhtml
                .contains("</h1><p class=\"bookforge-translation\""),
            "sibling <p> inside <hgroup> would trip EPUBCheck RSC-005, got: {}",
            outcome.xhtml
        );
        validate_xml(&outcome.xhtml).expect("hgroup append output should re-parse");
    }

    #[test]
    fn marker_nesting_beyond_cap_is_rejected_gracefully() {
        const DEPTH: usize = MAX_MARKER_DEPTH + 1;
        let mut events = Vec::new();
        let mut text = String::new();
        text.push_str("base ");
        for index in (1..=DEPTH).rev() {
            let id = format!("m{index}");
            text.push_str(&format!("<{id}>"));
            events.push(Event::Start(
                quick_xml::events::BytesStart::new(format!("span{index}")).into_owned(),
            ));
        }
        text.push_str("core");
        for index in 1..=DEPTH {
            text.push_str(&format!("</m{index}>"));
            events.push(Event::End(quick_xml::events::BytesEnd::new(format!(
                "span{index}"
            ))));
        }

        let error = marked_translation_rendered(&text, &events)
            .expect_err("over-deep nesting must be rejected without recursing abortively");

        assert!(error.to_string().contains("deeper than"), "got: {error}");
    }

    #[test]
    fn replace_mode_rewrites_nested_source_lang_while_preserving_foreign_quotes_and_translate_no() {
        let xhtml = concat!(
            r#"<html xmlns="http://www.w3.org/1999/xhtml" lang="en" xml:lang="en">"#,
            r#"<body lang="en" xml:lang="en">"#,
            r#"<p lang="en" xml:lang="en">He said <span lang="fr">c'est la vie</span> today.</p>"#,
            r#"<p translate="no" lang="en">Do not change me.</p>"#,
            r#"<section lang="de"><p>Foreign container quote.</p></section>"#,
            r#"</body></html>"#
        );
        let block = Block {
            id: BlockId("b_000000".to_string()),
            section_id: SectionId("sec_000000".to_string()),
            kind: BlockKind::Paragraph,
            dom_path: DomPath(vec![0, 0, 0]),
            text_runs: vec![TextRun {
                id: "r0".to_string(),
                text: "He said <m1>c'est la vie</m1> today.".to_string(),
            }],
            inline_marks: vec![InlineMark {
                id: "m1".to_string(),
                kind: "span".to_string(),
            }],
            protected_spans: Vec::new(),
            token_estimate: 6,
        };
        let options = RebuildOptions {
            mode: BilingualMode::Replace,
            target_language: Some("Italian".to_string()),
            ..RebuildOptions::default()
        };
        let patched = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Ha detto <m1>c'est la vie</m1> oggi.",
            }],
            &options,
        )
        .expect("block patch should succeed");
        let patched_xhtml = patch_xhtml_language(&patched.xhtml, "Italian")
            .expect("document language patch should succeed");

        assert!(
            patched_xhtml
                .contains(r#"<html xmlns="http://www.w3.org/1999/xhtml" lang="it" xml:lang="it">"#),
            "root html must be updated to it: {patched_xhtml}"
        );
        assert!(
            patched_xhtml.contains(r#"<body lang="it" xml:lang="it">"#),
            "body matching source lang must be updated to it: {patched_xhtml}"
        );
        assert!(
            patched_xhtml.contains(r#"<p lang="it" xml:lang="it">Ha detto <span lang="fr">c&apos;est la vie</span> oggi.</p>"#),
            "replaced paragraph must carry lang=it while preserving inline foreign span lang=fr: {patched_xhtml}"
        );
        assert!(
            patched_xhtml.contains(r#"<p translate="no" lang="en">Do not change me.</p>"#),
            "translate=no block must keep its original lang=en: {patched_xhtml}"
        );
        assert!(
            patched_xhtml.contains(r#"<section lang="de">"#),
            "foreign-language container must not be overwritten by root language rewrite: {patched_xhtml}"
        );
        validate_xml(&patched_xhtml).expect("nested-language XHTML must stay valid XML");
    }

    #[test]
    fn skipped_inline_patch_preserves_original_block_language() {
        let xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml" lang="en"><body><p lang="en">Keep <em>emphasis</em> here.</p></body></html>"#;
        let block = Block {
            id: BlockId("b_000000".to_string()),
            section_id: SectionId("sec_000000".to_string()),
            kind: BlockKind::Paragraph,
            dom_path: DomPath(vec![0, 0, 0]),
            text_runs: vec![TextRun {
                id: "r0".to_string(),
                text: "Keep <m1>emphasis</m1> here.".to_string(),
            }],
            inline_marks: vec![InlineMark {
                id: "m1".to_string(),
                kind: "em".to_string(),
            }],
            protected_spans: Vec::new(),
            token_estimate: 5,
        };
        let options = RebuildOptions {
            mode: BilingualMode::Replace,
            target_language: Some("Italian".to_string()),
            ..RebuildOptions::default()
        };
        // Broken marker tag triggers fallback preserving source prose.
        let outcome = patch_xhtml_blocks_with_options(
            xhtml,
            &[BlockPatch {
                block: &block,
                translation: "Testo <m99>rotto</m99>.",
            }],
            &options,
        )
        .expect("fallback should not error");
        assert_eq!(outcome.skipped_blocks, 1);
        assert!(
            outcome
                .xhtml
                .contains(r#"<p lang="en">Keep <em>emphasis</em> here.</p>"#),
            "untranslated fallback block must keep original lang=en: {}",
            outcome.xhtml
        );
    }

    #[test]
    fn rtl_target_sets_html_dir_and_opf_spine_progression_and_reverses_back_to_ltr() {
        let xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml" lang="en" xml:lang="en"><body dir="ltr"><p>Hello</p></body></html>"#;
        let rtl_xhtml = patch_xhtml_language(xhtml, "Arabic").expect("rtl xhtml");
        assert!(
            rtl_xhtml.contains(r#"lang="ar" xml:lang="ar" dir="rtl""#),
            "Arabic target must set dir=rtl on html: {rtl_xhtml}"
        );
        let back_ltr = patch_xhtml_language(&rtl_xhtml, "Italian").expect("ltr xhtml");
        assert!(
            back_ltr.contains(r#"lang="it" xml:lang="it" dir="ltr""#),
            "translating RTL source to LTR target must flip html dir to ltr: {back_ltr}"
        );

        let opf = r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:language>en</dc:language></metadata><spine><itemref idref="ch1"/></spine></package>"#;
        let rtl_opf = patch_opf_language(opf, "Hebrew").expect("rtl opf");
        assert!(
            rtl_opf.contains("<dc:language>he</dc:language>"),
            "{rtl_opf}"
        );
        assert!(
            rtl_opf.contains(r#"page-progression-direction="rtl""#),
            "Hebrew target must set RTL spine progression: {rtl_opf}"
        );
        let ltr_opf = patch_opf_language(&rtl_opf, "Italian").expect("ltr opf");
        assert!(
            ltr_opf.contains("<dc:language>it</dc:language>"),
            "{ltr_opf}"
        );
        assert!(
            ltr_opf.contains(r#"page-progression-direction="ltr""#),
            "LTR target from RTL source must switch spine progression back to ltr: {ltr_opf}"
        );
        validate_xml(&rtl_opf).expect("rtl opf valid");
        validate_xml(&ltr_opf).expect("ltr opf valid");
    }

    #[test]
    fn extended_language_names_resolve_to_canonical_bcp47_tags() {
        for (name, expected) in [
            ("Romanian", "ro"),
            ("Ukrainian", "uk"),
            ("Turkish", "tr"),
            ("Hindi", "hi"),
            ("Greek", "el"),
            ("Czech", "cs"),
            ("Hungarian", "hu"),
            ("Indonesian", "id"),
            ("Vietnamese", "vi"),
            ("Thai", "th"),
            ("Hebrew", "he"),
            ("Persian", "fa"),
            ("Urdu", "ur"),
        ] {
            assert_eq!(epub_language_tag(name), expected, "for {name}");
        }
        assert!(is_rtl_language_tag("ar"));
        assert!(is_rtl_language_tag("he"));
        assert!(is_rtl_language_tag("fa"));
        assert!(is_rtl_language_tag("ur"));
        assert!(!is_rtl_language_tag("it"));
    }

    #[test]
    fn rebuild_epub_with_report_accounts_for_applied_skipped_and_untranslated_blocks_by_location() {
        let dir =
            std::env::temp_dir().join(format!("bookforge-rebuild-coverage-{}", std::process::id()));
        let _ = fs::create_dir_all(&dir);
        let input = dir.join("in.epub");
        let output = dir.join("out.epub");
        let mut zip = ZipWriter::new(File::create(&input).unwrap());
        let opts = SimpleFileOptions::default();
        for (name, body) in [
            ("mimetype", "application/epub+zip"),
            (
                "META-INF/container.xml",
                r#"<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
            ),
            (
                "content.opf",
                r#"<package xmlns="http://www.idpf.org/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">cov-test</dc:identifier><dc:title>Cov</dc:title><dc:language>en</dc:language></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/></spine></package>"#,
            ),
            (
                "ch1.xhtml",
                r#"<html xmlns="http://www.w3.org/1999/xhtml" lang="en"><body><p>First plain paragraph.</p><p>Second <em>emphasized</em> paragraph.</p><p>Third untranslated paragraph.</p></body></html>"#,
            ),
        ] {
            zip.start_file(name, opts).unwrap();
            zip.write_all(body.as_bytes()).unwrap();
        }
        zip.finish().unwrap();

        let book = crate::read_epub(&input).expect("read fixture epub");
        let ch1_blocks: Vec<&Block> = book
            .blocks
            .iter()
            .filter(|b| {
                book.sections
                    .iter()
                    .find(|s| s.id == b.section_id)
                    .is_some_and(|s| s.href == "ch1.xhtml")
            })
            .collect();
        assert_eq!(ch1_blocks.len(), 3);

        // Apply block 0 cleanly, corrupt marker on block 1 so writer skips it, omit block 2.
        let translations = vec![
            BlockTranslation {
                block_id: ch1_blocks[0].id.clone(),
                text: "Primo paragrafo semplice.".to_string(),
            },
            BlockTranslation {
                block_id: ch1_blocks[1].id.clone(),
                text: "Secondo <m99>rotto</m99> paragrafo.".to_string(),
            },
        ];
        let report = rebuild_epub_with_report(
            &book,
            &translations,
            &output,
            &RebuildOptions::replace_with_target_language(Some("Italian")),
        )
        .expect("rebuild with report should succeed");

        assert_eq!(report.applied_blocks, 1);
        assert_eq!(report.skipped_blocks, 1);
        assert_eq!(report.excluded_blocks, 0);
        // Block 2 in ch1 + the synthesized OPF title block were omitted.
        assert_eq!(
            report.applied_blocks
                + report.skipped_blocks
                + report.excluded_blocks
                + report.untranslated_blocks,
            report.total_blocks
        );
        assert_eq!(report.skipped_details.len(), 1);
        assert_eq!(report.skipped_details[0].block_id, ch1_blocks[1].id.0);
        assert_eq!(report.skipped_details[0].href, "ch1.xhtml");
        let ch1_cov = report
            .sections
            .iter()
            .find(|s| s.href == "ch1.xhtml")
            .expect("ch1 section coverage");
        assert_eq!(ch1_cov.applied_blocks, 1);
        assert_eq!(ch1_cov.skipped_blocks, 1);
        assert_eq!(ch1_cov.untranslated_blocks, 1);

        let _ = fs::remove_dir_all(&dir);
    }
}

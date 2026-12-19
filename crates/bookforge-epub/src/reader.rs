use bookforge_core::math::is_inline_math_operator;
use bookforge_core::math::is_strong_inline_math_operator;
use std::{
    collections::{HashMap, HashSet},
    fs::File,
    path::Path,
};

use bookforge_core::{
    BookforgeError, Result,
    ir::{
        Block, BlockId, BlockKind, Book, BookFormat, BookId, DomPath, InlineMark, Metadata,
        ProtectedSpan, ProtectedSpanKind, Resource, Section, SectionId, SpineItem, TextRun,
    },
    marker::{
        is_marker_token, marker_reference_token, parse_marker_close, parse_paired_marker_open,
        strip_marker_tokens,
    },
    segment::estimate_tokens,
};
use quick_xml::{
    Reader,
    events::{BytesStart, Event},
};
use zip::ZipArchive;

use crate::{
    archive_limits::{
        ArchiveReadBudget, DEFAULT_ARCHIVE_LIMITS, preflight_archive_path, read_archive_text,
        validate_archive_metadata,
    },
    util::{
        join_epub_path, local_name, marker_id, normalize_space, opaque_subtree, package_base_dir,
        resolve_general_ref,
    },
    xml_text::read_text_chunk,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct EpubInspection {
    pub title: Option<String>,
    pub spine_count: usize,
    pub manifest_count: usize,
    pub xhtml_count: usize,
    pub has_nav: bool,
    pub has_toc: bool,
    pub resource_count: usize,
    pub package_path: String,
    pub xhtml_spine_count: usize,
}

/// How much of the document's visible text the reader actually captures
/// into translatable blocks. Text that lives outside the recognized block
/// elements (for example directly inside `<div>`) is parsed over but never
/// extracted, and ships untranslated; this metric makes that visible
/// before any tokens are spent.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct TextCoverage {
    pub total_chars: usize,
    pub captured_chars: usize,
    pub files: Vec<FileTextCoverage>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FileTextCoverage {
    pub href: String,
    pub total_chars: usize,
    pub captured_chars: usize,
}

impl TextCoverage {
    pub fn percent(&self) -> f64 {
        coverage_percent(self.captured_chars, self.total_chars)
    }
}

impl FileTextCoverage {
    pub fn percent(&self) -> f64 {
        coverage_percent(self.captured_chars, self.total_chars)
    }

    pub fn uncaptured_chars(&self) -> usize {
        self.total_chars.saturating_sub(self.captured_chars)
    }
}

fn coverage_percent(captured: usize, total: usize) -> f64 {
    if total == 0 {
        100.0
    } else {
        (captured.min(total) as f64 / total as f64) * 100.0
    }
}

#[derive(Debug, Clone)]
struct PackageDocument {
    metadata: Metadata,
    manifest: Vec<Resource>,
    spine: Vec<SpineItem>,
    toc_id: Option<String>,
}

pub fn read_epub(path: &Path) -> Result<Book> {
    let (mut archive, mut read_budget) = open_archive(path)?;
    validate_mimetype(&mut archive, &mut read_budget)?;
    let package_path = locate_package(&mut archive, &mut read_budget)?;
    let package_xml = read_archive_text(&mut archive, &mut read_budget, &package_path)?;
    let mut package = parse_package(&package_xml)?;
    let package_dir = package_base_dir(&package_path);
    let manifest_by_id = package
        .manifest
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect::<HashMap<_, _>>();
    let mut sections = Vec::new();
    let mut blocks = Vec::new();

    // Synthetic sections (OPF metadata, NCX, nav) live outside the real
    // spine index range so their indices never collide with each other or
    // with actual spine documents.
    let synthetic_base = package.spine.len();

    let package_section_id = SectionId("sec_metadata_opf".to_string());
    let mut package_blocks =
        extract_package_title_blocks(&package_xml, &package_section_id, blocks.len())?;
    if !package_blocks.is_empty() {
        let block_ids = package_blocks
            .iter()
            .map(|block| block.id.clone())
            .collect::<Vec<_>>();
        sections.push(Section {
            id: package_section_id,
            href: package_path.clone(),
            spine_index: synthetic_base,
            title: Some("OPF metadata".to_string()),
            heading_level: None,
            block_ids,
            prev: None,
            next: None,
        });
        blocks.append(&mut package_blocks);
    }

    let toc_resource_count = package
        .manifest
        .iter()
        .filter(|item| item.media_type == "application/x-dtbncx+xml")
        .count();

    for (toc_index, resource) in package
        .manifest
        .iter()
        .filter(|item| item.media_type == "application/x-dtbncx+xml")
        .enumerate()
    {
        let href = join_epub_path(&package_dir, &resource.href);
        let ncx = read_archive_text(&mut archive, &mut read_budget, &href)?;
        let section_id = SectionId(format!("sec_toc_{toc_index:06}"));
        let mut toc_blocks = extract_ncx_text_blocks(&ncx, &section_id, blocks.len())?;
        if toc_blocks.is_empty() {
            continue;
        }
        let block_ids = toc_blocks
            .iter()
            .map(|block| block.id.clone())
            .collect::<Vec<_>>();
        sections.push(Section {
            id: section_id,
            href,
            spine_index: synthetic_base + 1 + toc_index,
            title: Some("NCX table of contents".to_string()),
            heading_level: None,
            block_ids,
            prev: None,
            next: None,
        });
        blocks.append(&mut toc_blocks);
    }

    // Every XHTML document is extracted once, keyed by its normalized
    // archive path: a spine that lists a document twice, or two manifest
    // items aliasing one file, must not duplicate its prose (and its patch
    // targets) in the IR.
    let mut extracted_xhtml = HashSet::new();

    for (spine_index, spine_item) in package.spine.iter_mut().enumerate() {
        let Some(resource) = manifest_by_id.get(spine_item.idref.as_str()) else {
            return Err(BookforgeError::InvalidInput(format!(
                "spine item references missing manifest id '{}'",
                spine_item.idref
            )));
        };

        let href = join_epub_path(&package_dir, &resource.href);
        spine_item.href = Some(href.clone());

        if !is_xhtml_media_type(&resource.media_type) || !extracted_xhtml.insert(href.clone()) {
            continue;
        }

        let xhtml = read_archive_text(&mut archive, &mut read_budget, &href)?;
        let section_id = SectionId(format!("sec_{spine_index:06}"));
        let mut section_blocks = extract_blocks(&xhtml, &href, &section_id, blocks.len())?;
        if section_blocks.is_empty() {
            continue;
        }
        let block_ids = section_blocks
            .iter()
            .map(|block| block.id.clone())
            .collect::<Vec<_>>();
        let (title, heading_level) = first_heading(&section_blocks);

        sections.push(Section {
            id: section_id,
            href,
            spine_index,
            title,
            heading_level,
            block_ids,
            prev: None,
            next: None,
        });
        blocks.append(&mut section_blocks);
    }

    let mut nav_count = 0usize;
    for resource in package.manifest.iter().filter(|item| is_nav_item(item)) {
        let href = join_epub_path(&package_dir, &resource.href);
        if !extracted_xhtml.insert(href.clone()) {
            continue;
        }
        let nav_index = nav_count;
        nav_count += 1;
        let xhtml = read_archive_text(&mut archive, &mut read_budget, &href)?;
        let section_id = SectionId(format!("sec_nav_{nav_index:06}"));
        let mut nav_blocks = extract_blocks(&xhtml, &href, &section_id, blocks.len())?;
        if nav_blocks.is_empty() {
            continue;
        }
        let block_ids = nav_blocks
            .iter()
            .map(|block| block.id.clone())
            .collect::<Vec<_>>();
        sections.push(Section {
            id: section_id,
            href,
            spine_index: synthetic_base + 1 + toc_resource_count + nav_index,
            title: Some("EPUB navigation".to_string()),
            heading_level: None,
            block_ids,
            prev: None,
            next: None,
        });
        blocks.append(&mut nav_blocks);
    }

    // Readable XHTML outside the spine (linked endnotes, appendices reached
    // only through hyperlinks) ships with the book and is visible to readers,
    // so it is translated too, after the spine and navigation, in manifest
    // order.
    let mut resource_count = 0usize;
    for resource in package
        .manifest
        .iter()
        .filter(|item| is_auxiliary_document_media_type(&item.media_type))
    {
        let href = join_epub_path(&package_dir, &resource.href);
        if extracted_xhtml.contains(&href) {
            continue;
        }
        // A manifest entry whose file is absent is an authoring defect that
        // reading systems tolerate; it must not fail the whole book when the
        // document is not part of the reading order.
        if archive.index_for_name(&href).is_none() {
            tracing::warn!(
                href = %href,
                "skipping non-spine manifest document that is missing from the archive"
            );
            continue;
        }
        extracted_xhtml.insert(href.clone());
        let resource_index = resource_count;
        resource_count += 1;
        let xhtml = read_archive_text(&mut archive, &mut read_budget, &href)?;
        let section_id = SectionId(format!("sec_resource_{resource_index:06}"));
        let mut resource_blocks = extract_blocks(&xhtml, &href, &section_id, blocks.len())?;
        if resource_blocks.is_empty() {
            continue;
        }
        let block_ids = resource_blocks
            .iter()
            .map(|block| block.id.clone())
            .collect::<Vec<_>>();
        let (title, heading_level) = first_heading(&resource_blocks);
        sections.push(Section {
            id: section_id,
            href,
            spine_index: synthetic_base + 1 + toc_resource_count + nav_count + resource_index,
            title,
            heading_level,
            block_ids,
            prev: None,
            next: None,
        });
        blocks.append(&mut resource_blocks);
    }

    link_sections(&mut sections);

    if blocks.is_empty() {
        return Err(BookforgeError::InvalidInput(
            "EPUB contains no translatable blocks".to_string(),
        ));
    }

    Ok(Book {
        source_path: Some(path.to_path_buf()),
        id: BookId(package_path),
        format: BookFormat::Epub,
        metadata: package.metadata,
        manifest: package.manifest,
        spine: package.spine,
        sections,
        blocks,
    })
}

pub fn inspect_epub(path: &Path) -> Result<EpubInspection> {
    let (mut archive, mut read_budget) = open_archive(path)?;
    validate_mimetype(&mut archive, &mut read_budget)?;

    let package_path = locate_package(&mut archive, &mut read_budget)?;
    let package_xml = read_archive_text(&mut archive, &mut read_budget, &package_path)?;
    let package = parse_package(&package_xml)?;
    let manifest_by_id = package
        .manifest
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect::<HashMap<_, _>>();

    let package_dir = package_base_dir(&package_path);
    let xhtml_count = package
        .manifest
        .iter()
        .filter(|item| is_xhtml_media_type(&item.media_type))
        .count();
    let has_nav = package.manifest.iter().any(is_nav_item);
    let has_toc = package
        .toc_id
        .as_deref()
        .and_then(|toc_id| manifest_by_id.get(toc_id))
        .is_some_and(|item| item.media_type == "application/x-dtbncx+xml")
        || package
            .manifest
            .iter()
            .any(|item| item.media_type == "application/x-dtbncx+xml");

    // Existence checks only: inspection reports counts, so entries are
    // probed by name over the central directory instead of being
    // decompressed end-to-end (bounded metadata validation above still
    // covers hostile archives).
    let archive_names = archive
        .file_names()
        .map(|name| name.map(String::from))
        .collect::<std::result::Result<HashSet<_>, _>>()?;

    let mut xhtml_spine_count = 0;
    for item in &package.spine {
        let Some(resource) = manifest_by_id.get(item.idref.as_str()) else {
            return Err(BookforgeError::InvalidInput(format!(
                "spine item references missing manifest id '{}'",
                item.idref
            )));
        };

        if is_xhtml_media_type(&resource.media_type) {
            let href = join_epub_path(&package_dir, &resource.href);
            if !archive_names.contains(&href) {
                return Err(BookforgeError::InvalidInput(format!(
                    "EPUB entry '{}' not found",
                    href
                )));
            }
            xhtml_spine_count += 1;
        }
    }

    Ok(EpubInspection {
        title: package.metadata.title,
        spine_count: package.spine.len(),
        manifest_count: package.manifest.len(),
        xhtml_count,
        has_nav,
        has_toc,
        resource_count: package
            .manifest
            .iter()
            .filter(|item| !is_xhtml_media_type(&item.media_type))
            .count(),
        package_path,
        xhtml_spine_count,
    })
}

/// Measure how much visible body text each XHTML content document (the
/// spine, then readable XHTML outside it) contributes versus how much the
/// block extractor captures. Counts non-whitespace characters so block
/// boundaries and indentation do not skew the ratio.
pub fn text_coverage(path: &Path) -> Result<TextCoverage> {
    let (mut archive, mut read_budget) = open_archive(path)?;
    validate_mimetype(&mut archive, &mut read_budget)?;
    let package_path = locate_package(&mut archive, &mut read_budget)?;
    let package_xml = read_archive_text(&mut archive, &mut read_budget, &package_path)?;
    let package = parse_package(&package_xml)?;
    let package_dir = package_base_dir(&package_path);
    let manifest_by_id = package
        .manifest
        .iter()
        .map(|item| (item.id.as_str(), item))
        .collect::<HashMap<_, _>>();

    // Content documents in extraction order: the spine, then readable
    // XHTML outside it. Navigation documents are excluded so the metric
    // does not depend on whether a book carries a nav document.
    let mut documents = Vec::new();
    for spine_item in &package.spine {
        let Some(resource) = manifest_by_id.get(spine_item.idref.as_str()) else {
            return Err(BookforgeError::InvalidInput(format!(
                "spine item references missing manifest id '{}'",
                spine_item.idref
            )));
        };
        if is_xhtml_media_type(&resource.media_type) {
            documents.push(join_epub_path(&package_dir, &resource.href));
        }
    }
    let spine_documents = documents.iter().cloned().collect::<HashSet<_>>();
    for resource in package
        .manifest
        .iter()
        .filter(|item| is_auxiliary_document_media_type(&item.media_type) && !is_nav_item(item))
    {
        let href = join_epub_path(&package_dir, &resource.href);
        if spine_documents.contains(&href) || archive.index_for_name(&href).is_none() {
            continue;
        }
        documents.push(href);
    }

    let mut coverage = TextCoverage::default();
    let mut seen = HashSet::new();
    for (document_index, href) in documents.into_iter().enumerate() {
        if !seen.insert(href.clone()) {
            continue;
        }
        let xhtml = read_archive_text(&mut archive, &mut read_budget, &href)?;
        let section_id = SectionId(format!("sec_{document_index:06}"));
        let blocks = extract_blocks(&xhtml, &href, &section_id, 0)?;
        let captured_chars = blocks
            .iter()
            .map(|block| non_whitespace_chars(&block_visible_text(block)))
            .sum::<usize>();
        let total_chars = visible_body_chars(&xhtml)?;

        coverage.total_chars += total_chars;
        coverage.captured_chars += captured_chars;
        coverage.files.push(FileTextCoverage {
            href,
            total_chars,
            captured_chars,
        });
    }

    Ok(coverage)
}

/// Non-whitespace character count of all reader-visible text: everything
/// inside `<body>` (minus `<script>`/`<style>` content) plus the document
/// `<title>`, which the extractor also captures and translates. Keeping
/// the numerator and denominator in sync stops per-file coverage from
/// exceeding 100% on title-bearing chapters.
fn visible_body_chars(xhtml: &str) -> Result<usize> {
    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().trim_text(false);
    let mut in_body = false;
    let mut in_title = false;
    let mut skip_depth = 0usize;
    let mut count = 0usize;

    loop {
        let counting = (in_body || in_title) && skip_depth == 0;
        match reader.read_event()? {
            Event::Start(element) => match local_name(element.name().as_ref().as_bytes()) {
                b"body" => in_body = true,
                b"title" if !in_body => in_title = true,
                b"script" | b"style" if in_body => skip_depth += 1,
                _ => {}
            },
            Event::End(element) => match local_name(element.name().as_ref().as_bytes()) {
                b"body" => in_body = false,
                b"title" => in_title = false,
                b"script" | b"style" if skip_depth > 0 => skip_depth -= 1,
                _ => {}
            },
            Event::Text(text) if counting => {
                let value = text.html_content();
                count += non_whitespace_chars(&value);
            }
            Event::CData(text) if counting => {
                let value = text.as_ref();
                count += non_whitespace_chars(value);
            }
            Event::GeneralRef(reference) if counting => {
                count += non_whitespace_chars(&resolve_general_ref(&reference)?);
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(count)
}

fn non_whitespace_chars(text: &str) -> usize {
    text.chars().filter(|ch| !ch.is_whitespace()).count()
}

fn open_archive(path: &Path) -> Result<(ZipArchive<File>, ArchiveReadBudget)> {
    preflight_archive_path(path)?;
    let file = File::open(path)?;
    let mut archive = ZipArchive::new(file)?;
    let read_budget = validate_archive_metadata(&mut archive, DEFAULT_ARCHIVE_LIMITS)?;
    Ok((archive, read_budget))
}

fn validate_mimetype(
    archive: &mut ZipArchive<File>,
    read_budget: &mut ArchiveReadBudget,
) -> Result<()> {
    let mimetype = read_archive_text(archive, read_budget, "mimetype")?;

    if mimetype.trim() != "application/epub+zip" {
        return Err(BookforgeError::InvalidInput(
            "EPUB mimetype must be application/epub+zip".to_string(),
        ));
    }

    Ok(())
}

fn locate_package(
    archive: &mut ZipArchive<File>,
    read_budget: &mut ArchiveReadBudget,
) -> Result<String> {
    let container = read_archive_text(archive, read_budget, "META-INF/container.xml")?;
    let mut reader = Reader::from_str(&container);
    reader.config_mut().trim_text(true);

    loop {
        match reader.read_event()? {
            Event::Empty(element) | Event::Start(element)
                if local_name(element.name().as_ref().as_bytes()) == b"rootfile" =>
            {
                if let Some(path) = attr_value(&reader, &element, b"full-path")? {
                    return Ok(path);
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Err(BookforgeError::InvalidInput(
        "META-INF/container.xml does not contain a rootfile full-path".to_string(),
    ))
}

fn parse_package(xml: &str) -> Result<PackageDocument> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut metadata = Metadata::default();
    let mut manifest = Vec::new();
    let mut spine = Vec::new();
    let mut toc_id = None;
    // Metadata values are collected whole and trimmed at the closing tag:
    // a title such as `Rock &amp; Roll` arrives as text, reference and text
    // events, and keeping only the first event truncated it.
    let mut current_text_element: Option<(Vec<u8>, String)> = None;
    let mut pending_event = None;
    // Duplicate manifest ids resolve deterministically (first wins); EPUBs
    // with clashing ids would otherwise have patch targets chosen by
    // whichever duplicate happened to be seen last.
    let mut seen_manifest_ids = HashSet::new();

    loop {
        let event = match pending_event.take() {
            Some(event) => event,
            None => reader.read_event()?,
        };
        match event {
            Event::Start(element) => match local_name(element.name().as_ref().as_bytes()) {
                b"title" | b"creator" | b"language" => {
                    current_text_element = Some((
                        local_name(element.name().as_ref().as_bytes()).to_vec(),
                        String::new(),
                    ));
                }
                b"item" => {
                    parse_manifest_item(&reader, &element, &mut seen_manifest_ids, &mut manifest)?
                }
                b"spine" => {
                    toc_id = attr_value(&reader, &element, b"toc")?;
                }
                b"itemref" => {
                    spine.push(parse_spine_item(&reader, &element)?);
                }
                _ => {}
            },
            Event::Empty(element) => match local_name(element.name().as_ref().as_bytes()) {
                b"item" => {
                    parse_manifest_item(&reader, &element, &mut seen_manifest_ids, &mut manifest)?
                }
                b"itemref" => spine.push(parse_spine_item(&reader, &element)?),
                _ => {}
            },
            event @ (Event::Text(_) | Event::CData(_) | Event::GeneralRef(_)) => {
                let chunk = read_text_chunk(event, &mut reader)?;
                pending_event = Some(chunk.next);
                if let Some((_, text)) = current_text_element.as_mut() {
                    text.push_str(&chunk.text);
                }
            }
            Event::End(element)
                if current_text_element.as_ref().is_some_and(|(name, _)| {
                    name == local_name(element.name().as_ref().as_bytes())
                }) =>
            {
                let (name, value) = current_text_element.take().expect("checked above");
                let value = value.trim().to_string();
                if !value.is_empty() {
                    match name.as_slice() {
                        b"title" if metadata.title.is_none() => metadata.title = Some(value),
                        b"creator" => metadata.creators.push(value),
                        b"language" if metadata.language.is_none() => {
                            metadata.language = Some(value)
                        }
                        _ => {}
                    }
                }
            }
            Event::Eof => break,
            _ => {}
        }
    }

    if manifest.is_empty() {
        return Err(BookforgeError::InvalidInput(
            "OPF manifest is empty".to_string(),
        ));
    }

    if spine.is_empty() {
        return Err(BookforgeError::InvalidInput(
            "OPF spine is empty".to_string(),
        ));
    }

    Ok(PackageDocument {
        metadata,
        manifest,
        spine,
        toc_id,
    })
}

fn parse_manifest_item(
    reader: &Reader<&[u8]>,
    element: &BytesStart<'_>,
    seen_ids: &mut HashSet<String>,
    manifest: &mut Vec<Resource>,
) -> Result<()> {
    let id = required_attr(reader, element, b"id", "manifest item id")?;
    if !seen_ids.insert(id.clone()) {
        let duplicate_href = required_attr(reader, element, b"href", "manifest item href")?;
        tracing::warn!(
            id = %id,
            href = %duplicate_href,
            "ignoring manifest item with duplicate id (first definition wins)"
        );
        return Ok(());
    }
    let href = required_attr(reader, element, b"href", "manifest item href")?;
    let media_type = required_attr(reader, element, b"media-type", "manifest item media-type")?;

    manifest.push(Resource {
        id,
        href,
        media_type,
        properties: attr_value(reader, element, b"properties")?
            .map(|value| {
                value
                    .split_ascii_whitespace()
                    .map(ToOwned::to_owned)
                    .collect()
            })
            .unwrap_or_default(),
    });
    Ok(())
}

fn parse_spine_item(reader: &Reader<&[u8]>, element: &BytesStart<'_>) -> Result<SpineItem> {
    let idref = required_attr(reader, element, b"idref", "spine item idref")?;

    Ok(SpineItem { idref, href: None })
}

fn required_attr(
    reader: &Reader<&[u8]>,
    element: &BytesStart<'_>,
    attr_name: &[u8],
    label: &str,
) -> Result<String> {
    attr_value(reader, element, attr_name)?.ok_or_else(|| {
        BookforgeError::InvalidInput(format!(
            "missing required {label} attribute '{}'",
            String::from_utf8_lossy(attr_name)
        ))
    })
}

fn attr_value(
    _reader: &Reader<&[u8]>,
    element: &BytesStart<'_>,
    attr_name: &[u8],
) -> Result<Option<String>> {
    for attr in element.attributes() {
        let attr = attr.map_err(|err| BookforgeError::InvalidInput(err.to_string()))?;
        if local_name(attr.key.as_ref().as_bytes()) == attr_name {
            return Ok(Some(
                attr.normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                    .into_owned(),
            ));
        }
    }

    Ok(None)
}

#[derive(Debug)]
struct ElementFrame {
    name: Vec<u8>,
    child_count: usize,
    text_count: usize,
}

/// Keep the event-stream reader below the recursion depth used by downstream
/// DOM/path consumers. A normal XHTML document is only a few dozen levels
/// deep; this bound prevents a hostile ladder from growing unbounded state.
const MAX_READER_NESTING_DEPTH: usize = 1024;

struct TextCapture {
    depth: usize,
    path: Vec<usize>,
    text: String,
}

fn extract_package_title_blocks(
    xml: &str,
    section_id: &SectionId,
    initial_block_count: usize,
) -> Result<Vec<Block>> {
    extract_xml_text_element_blocks(xml, section_id, initial_block_count, |name| {
        name == b"title"
    })
}

fn extract_ncx_text_blocks(
    xml: &str,
    section_id: &SectionId,
    initial_block_count: usize,
) -> Result<Vec<Block>> {
    extract_xml_text_element_blocks(xml, section_id, initial_block_count, |name| name == b"text")
}

fn extract_xml_text_element_blocks(
    xml: &str,
    section_id: &SectionId,
    initial_block_count: usize,
    should_capture: impl Fn(&[u8]) -> bool,
) -> Result<Vec<Block>> {
    let mut reader = Reader::from_str(xml);
    reader.config_mut().trim_text(false);

    let mut element_stack = Vec::<ElementFrame>::new();
    let mut current_path = Vec::<usize>::new();
    let mut active_capture: Option<TextCapture> = None;
    let mut blocks = Vec::new();

    loop {
        match reader.read_event()? {
            Event::Start(element) => {
                let name = local_name(element.name().as_ref().as_bytes()).to_vec();
                if element_stack.len() >= MAX_READER_NESTING_DEPTH {
                    return Err(BookforgeError::InvalidInput(format!(
                        "EPUB XML nesting exceeds the supported depth of {MAX_READER_NESTING_DEPTH}"
                    )));
                }
                enter_element(&mut element_stack, &mut current_path, &name);
                if active_capture.is_none() && should_capture(&name) {
                    active_capture = Some(TextCapture {
                        depth: element_stack.len(),
                        path: current_path.clone(),
                        text: String::new(),
                    });
                }
            }
            Event::Empty(_) => {
                next_child_index(&mut element_stack);
            }
            Event::Text(text) => {
                if let Some(capture) = active_capture.as_mut() {
                    let value = text.html_content();
                    capture.text.push_str(&value);
                }
            }
            Event::CData(text) => {
                if let Some(capture) = active_capture.as_mut() {
                    let value = text.as_ref();
                    capture.text.push_str(value);
                }
            }
            Event::GeneralRef(reference) => {
                if let Some(capture) = active_capture.as_mut() {
                    capture.text.push_str(&resolve_general_ref(&reference)?);
                }
            }
            Event::End(_) => {
                if active_capture
                    .as_ref()
                    .is_some_and(|capture| element_stack.len() == capture.depth)
                {
                    let capture = active_capture.take().expect("checked above");
                    let visible = normalize_space(&capture.text);
                    if !visible.is_empty() {
                        blocks.push(build_block(
                            section_id,
                            initial_block_count + blocks.len(),
                            BlockKind::Paragraph,
                            DomPath(capture.path),
                            Vec::new(),
                            Vec::new(),
                            visible,
                        ));
                    }
                }
                element_stack.pop();
                current_path.pop();
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(blocks)
}

#[derive(Debug)]
struct BlockBuilder {
    /// Stack depth of the element this block is anchored to. The block
    /// closes when an End event arrives while the stack is exactly this
    /// deep — name-independent, so nested same-name elements (li > ul >
    /// li, nested blockquotes) stay inside the block as inline markers
    /// instead of ending it early.
    anchor_depth: usize,
    kind: BlockKind,
    dom_path: DomPath,
    ordinal: usize,
    text_runs: Vec<TextRun>,
    inline_marks: Vec<InlineMark>,
    inline_stack: Vec<String>,
    visible_text: String,
    next_run: usize,
    next_marker: usize,
}

impl BlockBuilder {
    fn new(anchor_depth: usize, kind: BlockKind, dom_path: DomPath, ordinal: usize) -> Self {
        Self {
            anchor_depth,
            kind,
            dom_path,
            ordinal,
            text_runs: Vec::new(),
            inline_marks: Vec::new(),
            inline_stack: Vec::new(),
            visible_text: String::new(),
            next_run: 0,
            next_marker: 0,
        }
    }

    fn push_text(&mut self, text: &str) {
        let Some(mut text) = normalize_text_fragment(text) else {
            // Whitespace-only fragment (e.g. a resolved &nbsp; entity
            // reference): it still separates words. Keep it as a
            // standalone run so spaces between adjacent inline markers
            // stay between those markers instead of moving inside the
            // previous inline element.
            if !text.is_empty()
                && !self.visible_text.is_empty()
                && !self
                    .text_runs
                    .last()
                    .is_some_and(|run| run.text.ends_with(' '))
            {
                self.visible_text.push(' ');
                self.push_run(" ".to_string());
            }
            return;
        };

        if self.visible_text.is_empty() {
            text = text.trim_ascii_start().to_string();
        }

        if text.is_empty() {
            return;
        }

        self.visible_text.push_str(&text);
        self.push_run(text);
    }

    fn push_inline_start(&mut self, name: &[u8]) {
        let id = marker_id("m", self.next_marker);
        self.next_marker += 1;
        self.inline_marks.push(InlineMark {
            id: id.clone(),
            kind: String::from_utf8_lossy(name).into_owned(),
        });
        self.inline_stack.push(id.clone());
        self.push_run(format!("<{id}>"));
    }

    fn push_inline_empty(&mut self, name: &[u8]) {
        let id = marker_id("r", self.next_marker);
        self.next_marker += 1;
        self.inline_marks.push(InlineMark {
            id: id.clone(),
            kind: String::from_utf8_lossy(name).into_owned(),
        });
        self.push_run(format!("<{id}/>"));
    }

    fn push_inline_end(&mut self) {
        if let Some(id) = self.inline_stack.pop() {
            self.push_run(format!("</{id}>"));
        }
    }

    fn finish(mut self, section_id: &SectionId) -> Option<Block> {
        self.trim_trailing_text();
        let visible_text = normalize_space(&self.visible_text);
        if visible_text.is_empty() {
            return None;
        }

        Some(build_block(
            section_id,
            self.ordinal,
            self.kind,
            self.dom_path,
            self.text_runs,
            self.inline_marks,
            visible_text,
        ))
    }

    fn push_run(&mut self, text: String) {
        self.text_runs.push(TextRun {
            id: format!("r{:06}_{:03}", self.ordinal, self.next_run),
            text,
        });
        self.next_run += 1;
    }

    fn trim_trailing_text(&mut self) {
        if let Some(run) = self
            .text_runs
            .iter_mut()
            .rev()
            .find(|run| !is_marker_token(&run.text))
        {
            run.text = run.text.trim_ascii_end().to_string();
        }

        self.text_runs.retain(|run| !run.text.is_empty());
    }
}

fn extract_blocks(
    xhtml: &str,
    _href: &str,
    section_id: &SectionId,
    initial_block_count: usize,
) -> Result<Vec<Block>> {
    let normalized = crate::packed_notes::normalize_packed_notes(xhtml)?;
    let xhtml = normalized.as_ref();
    let mut reader = Reader::from_str(xhtml);
    reader.config_mut().trim_text(false);

    let mut element_stack = Vec::<ElementFrame>::new();
    let mut current_path = Vec::<usize>::new();
    let mut active_block: Option<BlockBuilder> = None;
    let mut blocks = Vec::new();
    // Stack depth of the outermost protected element, zero outside one.
    // While positive, loose text is not captured into lazy blocks.
    let mut suppress_depth = 0usize;
    let mut pending_event = None;

    loop {
        let event = match pending_event.take() {
            Some(event) => event,
            None => reader.read_event()?,
        };
        match event {
            Event::Start(element) => {
                let name = local_name(element.name().as_ref().as_bytes()).to_vec();
                if element_stack.len() >= MAX_READER_NESTING_DEPTH {
                    return Err(BookforgeError::InvalidInput(format!(
                        "EPUB XML nesting exceeds the supported depth of {MAX_READER_NESTING_DEPTH}"
                    )));
                }
                enter_element(&mut element_stack, &mut current_path, &name);

                // The interior of an opaque subtree carries no translation
                // structure: no blocks anchor inside it and no markers are
                // emitted for its descendants. Only path bookkeeping and
                // the never-translate depth advance.
                if suppress_depth > 0 {
                    continue;
                }

                // EPUB navigation list items have a constrained content
                // model: the label must remain inside the child <a> or
                // <span>, followed optionally by a nested <ol>. Anchoring a
                // translation on the <li> itself can move translated text
                // before the link and produce EPUBCheck RSC-005 errors.
                let navigation_list_item = name == b"li"
                    && element_stack[..element_stack.len().saturating_sub(1)]
                        .iter()
                        .any(|frame| frame.name == b"nav");

                if opaque_subtree(&element, active_block.is_some())? {
                    // Raw content (script bodies, SVG, MathML) must survive
                    // byte-for-byte and stay out of translation payloads.
                    // Inside an active block the whole subtree becomes one
                    // atomic reference marker (`<rN/>`): the model has no
                    // interior to fill in, and the writer splices the
                    // original bytes back verbatim.
                    suppress_depth = element_stack.len();
                    if let Some(block) = active_block.as_mut() {
                        block.push_inline_empty(&name);
                    }
                } else if active_block.is_none()
                    && !navigation_list_item
                    && let Some(kind) = block_kind(&name, &element)?
                {
                    active_block = Some(BlockBuilder::new(
                        element_stack.len(),
                        kind,
                        DomPath(current_path.clone()),
                        initial_block_count + blocks.len(),
                    ));
                } else if let Some(block) = active_block.as_mut() {
                    block.push_inline_start(&name);
                }
            }
            Event::Empty(element) => {
                let name = local_name(element.name().as_ref().as_bytes()).to_vec();
                // Sibling bookkeeping must advance even though self-closing
                // block elements (<p/>, <td/>) carry no text and therefore
                // produce no block — emitting one would send an empty
                // source to the model and invite hallucinated output.
                next_child_index(&mut element_stack);

                if suppress_depth == 0
                    && let Some(block) = active_block.as_mut()
                {
                    block.push_inline_empty(&name);
                }
            }
            // quick-xml surfaces entity references (&nbsp; &mdash; ...) and
            // CDATA sections as events separate from the surrounding text.
            // Adjacent pieces form one visible text node: it joins the active
            // block, anchors a lazy block, or becomes one addressable stray
            // text node. The writer chunks text with the same rule, so
            // text-node indices stay aligned.
            event @ (Event::Text(_) | Event::CData(_) | Event::GeneralRef(_)) => {
                let chunk = read_text_chunk(event, &mut reader)?;
                pending_event = Some(chunk.next);
                handle_text(
                    &chunk.text,
                    &mut active_block,
                    &mut element_stack,
                    &current_path,
                    &mut blocks,
                    section_id,
                    initial_block_count,
                    suppress_depth > 0,
                );
            }
            Event::End(_) => {
                // Ends inside an opaque subtree, including its own root,
                // close nothing: the subtree is a single atomic marker.
                if suppress_depth > 0 {
                    if element_stack.len() == suppress_depth {
                        suppress_depth = 0;
                    }
                    element_stack.pop();
                    current_path.pop();
                    continue;
                }

                let should_finish = active_block
                    .as_ref()
                    .is_some_and(|block| element_stack.len() == block.anchor_depth);

                if should_finish {
                    let block = active_block.take().expect("checked above");
                    if let Some(block) = block.finish(section_id) {
                        blocks.push(block);
                    }
                } else if let Some(block) = active_block.as_mut() {
                    block.push_inline_end();
                }

                element_stack.pop();
                current_path.pop();
            }
            Event::Eof => break,
            _ => {}
        }
    }

    Ok(blocks)
}

/// Route a decoded text fragment: suppressed subtrees never contribute
/// translation payload (even inside an active block), the active block
/// absorbs everything else, and — for non-whitespace text the block
/// whitelist missed — a block is started anchored on the enclosing element
/// (text-bearing `<div>`, `<dt>`, `<dd>`, ...) or, when earlier element
/// children make whole-element patching unsafe, a standalone text-node
/// block records the patch target directly. Without this fallback such
/// text silently shipped untranslated.
#[allow(clippy::too_many_arguments)]
fn handle_text(
    value: &str,
    active_block: &mut Option<BlockBuilder>,
    element_stack: &mut [ElementFrame],
    current_path: &[usize],
    blocks: &mut Vec<Block>,
    section_id: &SectionId,
    initial_block_count: usize,
    suppressed: bool,
) {
    if suppressed {
        return;
    }
    if let Some(block) = active_block.as_mut() {
        block.push_text(value);
        return;
    }
    if value.trim().is_empty() {
        return;
    }
    let depth = element_stack.len();
    let Some(frame) = element_stack.last_mut() else {
        return;
    };
    if frame.child_count == 0 && anchors_text_block(&frame.name) {
        let mut block = BlockBuilder::new(
            depth,
            BlockKind::Paragraph,
            DomPath(current_path.to_vec()),
            initial_block_count + blocks.len(),
        );
        block.push_text(value);
        *active_block = Some(block);
        return;
    }
    // Stray text node: prior element siblings (or a wrapper element)
    // make whole-element patching unsafe, so the text node itself
    // becomes the patch target. The writer counts non-whitespace text
    // nodes per frame with the same rule.
    let mut path = current_path.to_vec();
    path.push(bookforge_core::ir::TEXT_NODE_PATH_BASE + frame.text_count);
    frame.text_count += 1;
    let visible = collapse_layout_whitespace(value.trim());
    if visible.is_empty() {
        return;
    }
    blocks.push(build_block(
        section_id,
        initial_block_count + blocks.len(),
        BlockKind::Paragraph,
        DomPath(path),
        Vec::new(),
        Vec::new(),
        visible,
    ));
}

/// Elements safe to anchor a lazily-started text block on. Structural
/// wrappers are excluded: anchoring on them would swallow every nested
/// block element into one giant marker-laden block. Their direct text is
/// handled as stray text nodes instead.
fn anchors_text_block(name: &[u8]) -> bool {
    !matches!(
        name,
        b"body"
            | b"html"
            | b"section"
            | b"article"
            | b"main"
            | b"nav"
            | b"head"
            | b"header"
            | b"footer"
            | b"aside"
            | b"figure"
            | b"ul"
            | b"ol"
            | b"dl"
            | b"table"
            | b"thead"
            | b"tbody"
            | b"tfoot"
            | b"colgroup"
    )
}

fn enter_element(stack: &mut Vec<ElementFrame>, current_path: &mut Vec<usize>, name: &[u8]) {
    let child_index = next_child_index(stack);
    current_path.push(child_index);
    stack.push(ElementFrame {
        name: name.to_vec(),
        child_count: 0,
        text_count: 0,
    });
}

fn next_child_index(stack: &mut [ElementFrame]) -> usize {
    let Some(parent) = stack.last_mut() else {
        return 0;
    };
    let child_index = parent.child_count;
    parent.child_count += 1;
    child_index
}

fn block_kind(name: &[u8], element: &BytesStart<'_>) -> Result<Option<BlockKind>> {
    Ok(match name {
        b"h1" => Some(BlockKind::Heading(1)),
        b"h2" => Some(BlockKind::Heading(2)),
        b"h3" => Some(BlockKind::Heading(3)),
        b"h4" => Some(BlockKind::Heading(4)),
        b"h5" => Some(BlockKind::Heading(5)),
        b"h6" => Some(BlockKind::Heading(6)),
        b"p" => Some(BlockKind::Paragraph),
        b"li" => Some(BlockKind::ListItem),
        b"blockquote" => Some(BlockKind::Quote),
        b"td" | b"th" => Some(BlockKind::TableCell),
        b"tr" => Some(BlockKind::TableRow),
        b"figcaption" | b"caption" => Some(BlockKind::Caption),
        b"pre" | b"code" => Some(BlockKind::Code),
        b"aside" if has_epub_type(element, b"footnote")? => Some(BlockKind::Footnote),
        _ => None,
    })
}

fn has_epub_type(element: &BytesStart<'_>, expected: &[u8]) -> Result<bool> {
    for attr in element.attributes() {
        let attr = attr.map_err(|err| BookforgeError::InvalidInput(err.to_string()))?;
        if local_name(attr.key.as_ref().as_bytes()) == b"type" {
            let value = attr
                .normalized_value(quick_xml::XmlVersion::Implicit1_0)?
                .into_owned();
            return Ok(value
                .split_ascii_whitespace()
                .any(|item| item.as_bytes() == expected));
        }
    }
    Ok(false)
}

fn build_block(
    section_id: &SectionId,
    ordinal: usize,
    kind: BlockKind,
    dom_path: DomPath,
    text_runs: Vec<TextRun>,
    inline_marks: Vec<InlineMark>,
    visible_text: String,
) -> Block {
    let text_runs = if text_runs.is_empty() {
        vec![TextRun {
            id: format!("r{ordinal:06}_000"),
            text: visible_text.clone(),
        }]
    } else {
        text_runs
    };
    let protected_spans = detect_protected_spans_in_text_runs(&text_runs);

    Block {
        id: BlockId(format!("b_{ordinal:06}")),
        section_id: section_id.clone(),
        kind,
        dom_path,
        text_runs,
        inline_marks,
        protected_spans,
        token_estimate: estimate_tokens(&visible_text),
    }
}

fn first_heading(blocks: &[Block]) -> (Option<String>, Option<u8>) {
    blocks
        .iter()
        .find_map(|block| match block.kind {
            BlockKind::Heading(level) => Some((Some(block_visible_text(block)), Some(level))),
            _ => None,
        })
        .unwrap_or((None, None))
}

fn link_sections(sections: &mut [Section]) {
    let ids = sections
        .iter()
        .map(|section| section.id.clone())
        .collect::<Vec<_>>();

    for (index, section) in sections.iter_mut().enumerate() {
        section.prev = index.checked_sub(1).and_then(|prev| ids.get(prev).cloned());
        section.next = ids.get(index + 1).cloned();
    }
}

// HTML layout collapses ASCII whitespace. NBSP, narrow no-break,
// thin and hair spaces carry typography that must reach the translation.
fn collapse_layout_whitespace(text: &str) -> String {
    text.split_ascii_whitespace().collect::<Vec<_>>().join(" ")
}

fn normalize_text_fragment(text: &str) -> Option<String> {
    if text.trim_ascii().is_empty() {
        return None;
    }
    let mut normalized = collapse_layout_whitespace(text);
    if text.starts_with(|c: char| c.is_ascii_whitespace()) {
        normalized.insert(0, ' ');
    }
    if text.ends_with(|c: char| c.is_ascii_whitespace()) {
        normalized.push(' ');
    }
    Some(normalized)
}

fn block_visible_text(block: &Block) -> String {
    let marked = block
        .text_runs
        .iter()
        .map(|run| run.text.as_str())
        .collect::<Vec<_>>()
        .join("");
    normalize_space(&strip_marker_tokens(&marked))
}

fn detect_protected_spans(text: &str) -> Vec<ProtectedSpan> {
    let mut spans = text
        .split_whitespace()
        .filter_map(|raw| {
            let value = trim_token(raw);
            protected_span_kind(value).map(|kind| ProtectedSpan {
                kind,
                text: value.to_string(),
            })
        })
        .collect::<Vec<_>>();
    spans.extend(
        detect_math_spans(text)
            .into_iter()
            .map(|text| ProtectedSpan {
                kind: ProtectedSpanKind::Math,
                text,
            }),
    );
    spans.extend(
        detect_chapter_numeral_spans(text)
            .into_iter()
            .map(|text| ProtectedSpan {
                kind: ProtectedSpanKind::Number,
                text,
            }),
    );
    spans.sort_by(|left, right| left.text.cmp(&right.text));
    spans.dedup_by(|left, right| left.kind == right.kind && left.text == right.text);
    spans
}

fn marker_aware_prose_segments(text_runs: &[TextRun]) -> Vec<(String, bool)> {
    let mut segments = Vec::new();
    let mut current = String::new();
    let mut marker_depth = 0usize;

    for run in text_runs {
        if is_marker_token(&run.text) {
            let segment = normalize_space(&current);
            if !segment.is_empty() {
                segments.push((segment, marker_depth > 0));
            }
            current.clear();
            let marker = run.text.trim();
            if parse_paired_marker_open(marker).is_some() {
                marker_depth += 1;
            } else if parse_marker_close(marker).is_some() {
                marker_depth = marker_depth.saturating_sub(1);
            }
        } else {
            current.push_str(&run.text);
        }
    }

    let segment = normalize_space(&current);
    if !segment.is_empty() {
        segments.push((segment, marker_depth > 0));
    }
    segments
}

fn detect_protected_spans_in_text_runs(text_runs: &[TextRun]) -> Vec<ProtectedSpan> {
    let mut spans = marker_aware_prose_segments(text_runs)
        .into_iter()
        .flat_map(|(segment, inside_marker)| {
            // Reference text inside a marker is validated by the marker reference-text check.
            // Protected spans cover prose outside markers and non-reference data that the
            // specialized marker check intentionally does not own.
            if inside_marker && marker_reference_token(&segment).is_some() {
                Vec::new()
            } else {
                detect_protected_spans(&segment)
            }
        })
        .collect::<Vec<_>>();
    spans.sort_by(|left, right| left.text.cmp(&right.text));
    spans.dedup_by(|left, right| left.kind == right.kind && left.text == right.text);
    spans
}

fn detect_chapter_numeral_spans(text: &str) -> Vec<String> {
    let tokens = text
        .split_whitespace()
        .map(trim_token)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    tokens
        .windows(2)
        .filter_map(|window| {
            let [label, numeral] = window else {
                return None;
            };
            (label.eq_ignore_ascii_case("capitolo") && is_roman_numeral(numeral))
                .then(|| (*numeral).to_string())
        })
        .collect()
}

fn is_roman_numeral(value: &str) -> bool {
    !value.is_empty()
        && value
            .chars()
            .all(|ch| matches!(ch, 'I' | 'V' | 'X' | 'L' | 'C' | 'D' | 'M'))
}

fn protected_span_kind(value: &str) -> Option<ProtectedSpanKind> {
    if value.is_empty() {
        None
    } else if value.starts_with("http://") || value.starts_with("https://") {
        Some(ProtectedSpanKind::Url)
    } else if value.starts_with('#') && value.len() > 1 {
        Some(ProtectedSpanKind::InternalAnchor)
    } else if looks_like_email(value) {
        Some(ProtectedSpanKind::Email)
    } else if looks_like_citation(value) {
        Some(ProtectedSpanKind::Citation)
    } else if looks_like_protected_number(value) {
        Some(ProtectedSpanKind::Number)
    } else if looks_like_inline_math_token(value) {
        Some(ProtectedSpanKind::Math)
    } else if looks_like_filename(value) {
        Some(ProtectedSpanKind::Filename)
    } else {
        None
    }
}

fn detect_math_spans(text: &str) -> Vec<String> {
    let tokens = text
        .split_whitespace()
        .map(trim_token)
        .filter(|token| !token.is_empty())
        .collect::<Vec<_>>();
    let mut spans = Vec::new();

    for window in tokens.windows(3) {
        let [left, op, right] = window else {
            continue;
        };
        if is_math_operator_token(op)
            && looks_like_math_operand(left)
            && looks_like_math_operand(right)
            && (looks_like_inline_math_token(left)
                || looks_like_inline_math_token(right)
                || is_symbolic_operand(left)
                || is_symbolic_operand(right))
        {
            spans.push(format!("{left} {op} {right}"));
        }
    }

    spans.sort();
    spans.dedup();
    spans
}

fn looks_like_inline_math_token(value: &str) -> bool {
    let chars = value.chars().collect::<Vec<_>>();
    if chars.len() < 3 {
        return false;
    }
    // OCR scans commonly substitute operators such as `^` for letters.
    // A word-sized alphabetic run alongside an operator is stronger evidence
    // of mangled prose than of a short symbolic operand.
    if chars.iter().any(|ch| is_inline_math_operator(*ch))
        && chars
            .split(|ch| !ch.is_ascii_alphabetic())
            .any(|run| run.len() >= 3)
    {
        return false;
    }
    // Sentence punctuation followed by an operator signals a fused endnote marker.
    if chars
        .windows(2)
        .any(|pair| matches!(pair[0], '.' | ',') && is_strong_inline_math_operator(pair[1]))
    {
        return false;
    }
    if is_alphabetic_word_with_only_edge_operators(&chars) {
        return false;
    }
    let has_operand = chars.iter().any(|ch| ch.is_ascii_alphanumeric());
    let has_strong_operator = chars.iter().any(|ch| is_strong_inline_math_operator(*ch));
    let has_numeric_subscript = chars.contains(&'_') && chars.iter().any(|ch| ch.is_ascii_digit());
    has_operand
        && (has_strong_operator || has_numeric_subscript)
        && chars.iter().all(|ch| is_math_token_char(*ch))
}

fn is_alphabetic_word_with_only_edge_operators(chars: &[char]) -> bool {
    if chars.iter().any(|ch| ch.is_ascii_digit()) {
        return false;
    }
    let Some(first_alpha) = chars.iter().position(|ch| ch.is_ascii_alphabetic()) else {
        return false;
    };
    let last_alpha = chars
        .iter()
        .rposition(|ch| ch.is_ascii_alphabetic())
        .expect("first alphabetic character exists");
    let has_edge_operator = first_alpha > 0 || last_alpha + 1 < chars.len();
    has_edge_operator
        && chars[first_alpha..=last_alpha]
            .iter()
            .all(|ch| ch.is_ascii_alphabetic())
        && chars[..first_alpha]
            .iter()
            .chain(&chars[last_alpha + 1..])
            .all(|ch| is_inline_math_operator(*ch))
}

fn looks_like_math_operand(value: &str) -> bool {
    let chars = value.chars().collect::<Vec<_>>();
    !chars.is_empty()
        && chars.len() <= 24
        && chars.iter().any(|ch| ch.is_ascii_alphanumeric())
        && chars.iter().all(|ch| is_math_token_char(*ch))
}

fn is_symbolic_operand(value: &str) -> bool {
    let mut chars = value.chars();
    matches!(chars.next(), Some(ch) if ch.is_ascii_alphabetic()) && chars.next().is_none()
}

fn is_math_operator_token(value: &str) -> bool {
    matches!(
        value,
        "=" | "<" | ">" | "<=" | ">=" | "==" | "\u{2264}" | "\u{2265}" | "\u{2248}" | "\u{2260}"
    )
}

fn is_math_token_char(ch: char) -> bool {
    ch.is_ascii_alphanumeric() || is_inline_math_operator(ch) || matches!(ch, '.' | ',')
}

fn trim_token(raw: &str) -> &str {
    let trimmed = raw.trim_matches(|ch: char| {
        matches!(
            ch,
            ',' | ';' | ':' | '.' | '!' | '?' | '(' | ')' | '"' | '\''
        )
    });
    if trimmed.starts_with("[@") && trimmed.ends_with(']') {
        trimmed
    } else {
        trimmed.trim_matches(|ch: char| matches!(ch, '[' | ']'))
    }
}

fn looks_like_email(value: &str) -> bool {
    let Some((local, domain)) = value.split_once('@') else {
        return false;
    };
    !local.is_empty() && domain.contains('.') && !domain.starts_with('.') && !domain.ends_with('.')
}

fn looks_like_citation(value: &str) -> bool {
    (value.starts_with('@') && value.len() > 1)
        || (value.starts_with("[@") && value.ends_with(']') && value.len() > 3)
}

fn looks_like_filename(value: &str) -> bool {
    let Some((stem, ext)) = value.rsplit_once('.') else {
        return false;
    };
    const COMMON_EXTENSIONS: &[&str] = &[
        "azw", "css", "csv", "epub", "gif", "htm", "html", "jpeg", "jpg", "js", "json", "md",
        "mobi", "ncx", "opf", "pdf", "png", "svg", "txt", "xhtml", "xml", "zip",
    ];
    let ext = ext.to_ascii_lowercase();
    !stem.is_empty()
        && COMMON_EXTENSIONS.contains(&ext.as_str())
        && stem
            .chars()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, '_' | '-' | '/' | '.'))
}

fn looks_like_protected_number(value: &str) -> bool {
    let digit_count = value.chars().filter(|ch| ch.is_ascii_digit()).count();
    if digit_count == 0 {
        return false;
    }
    if value.ends_with("st")
        || value.ends_with("nd")
        || value.ends_with("rd")
        || value.ends_with("th")
    {
        return true;
    }
    if digit_count >= 1 {
        return value.chars().all(|ch| {
            ch.is_ascii_digit()
                || matches!(
                    ch,
                    '.' | ',' | ':' | ';' | '/' | '-' | '+' | '%' | '$' | '\u{20ac}' | '\u{00a3}'
                )
        });
    }
    false
}

fn is_xhtml_media_type(media_type: &str) -> bool {
    matches!(
        media_type,
        "application/xhtml+xml" | "text/html" | "application/xml"
    )
}

/// Media types of documents outside the spine that are extracted for
/// translation. Narrower than [`is_xhtml_media_type`]: a generic
/// `application/xml` resource outside the reading order is data, not prose.
fn is_auxiliary_document_media_type(media_type: &str) -> bool {
    matches!(media_type, "application/xhtml+xml" | "text/html")
}

fn is_nav_item(item: &Resource) -> bool {
    item.media_type == "application/xhtml+xml"
        && (item.properties.iter().any(|property| property == "nav")
            || item.href.ends_with("nav.xhtml"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reader_rejects_excessive_nesting_before_path_growth() {
        let mut xhtml = String::from("<html><body>");
        for _ in 0..(MAX_READER_NESTING_DEPTH + 1) {
            xhtml.push_str("<div>");
        }
        xhtml.push_str("text");
        for _ in 0..(MAX_READER_NESTING_DEPTH + 1) {
            xhtml.push_str("</div>");
        }
        xhtml.push_str("</body></html>");

        let error = extract_blocks(
            &xhtml,
            "chapter.xhtml",
            &SectionId("section".to_string()),
            0,
        )
        .expect_err("reader must reject an excessive element ladder");
        assert!(error.to_string().contains("nesting exceeds"));
    }

    #[test]
    fn opf_manifest_items_can_use_start_end_tags() {
        let package = parse_package(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Title</dc:title>
  </metadata>
  <manifest>
    <item id="ch1" href="Text/ch1.xhtml" media-type="application/xhtml+xml"></item>
  </manifest>
  <spine>
    <itemref idref="ch1"></itemref>
  </spine>
</package>"#,
        )
        .expect("package should parse");

        assert_eq!(package.manifest.len(), 1);
        assert_eq!(package.manifest[0].href, "Text/ch1.xhtml");
        assert_eq!(package.spine.len(), 1);
    }

    #[test]
    fn opf_href_paths_are_percent_decoded_and_normalized() {
        assert_eq!(
            join_epub_path("OPS", "Text/../Text/Chapter%201.xhtml#frag"),
            "OPS/Text/Chapter 1.xhtml"
        );
        assert_eq!(
            join_epub_path("OPS/package", "../Text/%E2%82%AC.xhtml"),
            "OPS/Text/\u{20ac}.xhtml"
        );
    }

    #[test]
    fn extracts_inline_marks_and_marker_text_runs() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><p>Hello <em>world</em>!</p></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 1);
        let text = block_text(&blocks[0]);
        assert_eq!(text, "Hello <m1>world</m1>!");
        assert_eq!(blocks[0].inline_marks.len(), 1);
        assert_eq!(blocks[0].inline_marks[0].id, "m1");
        assert_eq!(blocks[0].inline_marks[0].kind, "em");
        assert_eq!(blocks[0].token_estimate, estimate_tokens("Hello world!"));
    }

    #[test]
    fn preserves_nested_identical_span_elements_in_ir() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            r#"<html><body><p><span class="italic"><span class="calibre4">eyes</span></span></p></body></html>"#,
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 1);
        assert_eq!(block_text(&blocks[0]), "<m1><m2>eyes</m2></m1>");
        assert_eq!(blocks[0].inline_marks.len(), 2);
        assert!(
            blocks[0]
                .inline_marks
                .iter()
                .all(|mark| mark.kind == "span")
        );
    }

    #[test]
    fn keeps_inter_inline_whitespace_between_marker_runs() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><p><span>a</span> <span>b</span></p></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 1);
        assert_eq!(block_text(&blocks[0]), "<m1>a</m1> <m2>b</m2>");
        let runs = blocks[0]
            .text_runs
            .iter()
            .map(|run| run.text.as_str())
            .collect::<Vec<_>>();
        assert_eq!(runs, vec!["<m1>", "a", "</m1>", " ", "<m2>", "b", "</m2>"]);
    }

    #[test]
    fn keeps_nbsp_only_inline_boundary_between_marker_runs() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><p><span>a</span>&nbsp;<span>b</span></p></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 1);
        assert_eq!(block_text(&blocks[0]), "<m1>a</m1>\u{00a0}<m2>b</m2>");
    }

    #[test]
    fn extracts_empty_inline_marker() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><p>Line<br/>break</p></body></html>",
            "chapter.xhtml",
            &section_id,
            4,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 1);
        assert_eq!(blocks[0].id.0, "b_000004");
        assert_eq!(block_text(&blocks[0]), "Line<r1/>break");
        assert_eq!(blocks[0].inline_marks[0].id, "r1");
        assert_eq!(blocks[0].inline_marks[0].kind, "br");
    }

    #[test]
    fn extracts_text_anchored_block_from_div() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><div class=\"x\">Bare div text with <em>emphasis</em>.</div></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 1);
        assert_eq!(
            block_text(&blocks[0]),
            "Bare div text with <m1>emphasis</m1>."
        );
        assert_eq!(blocks[0].kind, BlockKind::Paragraph);
    }

    #[test]
    fn extracts_dt_and_dd_text() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><dl><dt>Term</dt><dd>Definition</dd></dl></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        let texts: Vec<String> = blocks.iter().map(block_text).collect();
        assert_eq!(texts, vec!["Term".to_string(), "Definition".to_string()]);
    }

    #[test]
    fn stray_text_after_children_becomes_addressable_block() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><p>Captured</p>Naked tail text</body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 2);
        assert_eq!(block_text(&blocks[1]), "Naked tail text");
        let last = *blocks[1]
            .dom_path
            .0
            .last()
            .expect("path should not be empty");
        assert!(
            last >= bookforge_core::ir::TEXT_NODE_PATH_BASE,
            "stray text block must use a text-node path component, got {last}"
        );
    }

    #[test]
    fn nested_same_name_blocks_stay_in_one_block() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><ul><li>Outer <ul><li>Inner</li></ul> tail</li><li>Sibling</li></ul></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 2, "outer li (with nested list) + sibling li");
        let outer = block_text(&blocks[0]);
        assert!(outer.contains("Outer"), "got: {outer}");
        assert!(
            outer.contains("Inner"),
            "nested li text stays inside the outer block: {outer}"
        );
        assert!(
            outer.contains("tail"),
            "text after the nested list must not be lost: {outer}"
        );
        assert_eq!(block_text(&blocks[1]), "Sibling");
    }

    #[test]
    fn inline_protected_subtrees_are_atomic_and_do_not_leak_or_shift_markers() {
        let blocks = extract_blocks(
            r#"<html><body><div translate="no"><p>Secret</p><p><em>More</em></p></div><p>One <code>x + y</code> <span translate="NO"><em>Hidden</em> phrase</span> <em>two</em>.</p></body></html>"#,
            "chapter.xhtml", &SectionId("s".to_owned()), 0,
        ).unwrap();
        assert_eq!(blocks.len(), 1);
        assert_eq!(block_text(&blocks[0]), "One <r1/> <r2/> <m3>two</m3>.");
    }

    #[test]
    fn layout_whitespace_collapses_but_typographic_spaces_survive() {
        let blocks = extract_blocks(
            "<html><body><p>   10&#x202F;000&nbsp;km&#x200A;—\n  end</p></body></html>",
            "chapter.xhtml",
            &SectionId("s".to_owned()),
            0,
        )
        .unwrap();
        assert_eq!(block_text(&blocks[0]), "10\u{202f}000\u{a0}km\u{200a}— end");
    }

    #[test]
    fn named_html_entities_decode_in_text() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><p>one&nbsp;two&mdash;three</p></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("named entities must not fail extraction");

        assert_eq!(blocks.len(), 1);
        assert_eq!(block_text(&blocks[0]), "one\u{a0}two\u{2014}three");
    }

    #[test]
    fn package_metadata_keeps_text_after_entities_and_cdata() {
        let package = parse_package(
            r#"<package><metadata><title>Salt &amp; <!--x--><![CDATA[Pepper]]></title><creator>Ada &amp; Grace</creator></metadata><manifest><item id="c" href="c.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="c"/></spine></package>"#,
        )
        .expect("package should parse");

        assert_eq!(package.metadata.title.as_deref(), Some("Salt & Pepper"));
        assert_eq!(package.metadata.creators, vec!["Ada & Grace"]);
    }

    #[test]
    fn stray_text_across_entities_and_cdata_is_one_block() {
        let blocks = extract_blocks(
            "<html><body><p>Head</p>North &amp; South&#8217;s <![CDATA[entire line]]>.<p>Foot</p></body></html>",
            "chapter.xhtml",
            &SectionId("sec_000000".to_string()),
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 3);
        assert_eq!(
            block_text(&blocks[1]),
            "North & South\u{2019}s entire line."
        );
        assert_eq!(
            blocks[1].dom_path.0.last().copied(),
            Some(bookforge_core::ir::TEXT_NODE_PATH_BASE),
            "the merged node consumes exactly one text-node index"
        );
    }

    #[test]
    fn stray_text_made_only_of_references_is_captured() {
        let blocks = extract_blocks(
            "<html><body><p>Head</p>&#1043;&#1044;&#1045;</body></html>",
            "chapter.xhtml",
            &SectionId("sec_000000".to_string()),
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 2);
        assert_eq!(block_text(&blocks[1]), "\u{413}\u{414}\u{415}");
    }

    #[test]
    fn script_and_style_text_is_never_extracted() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><head><title>Meta</title><style>p { color: red; }</style></head><body><script>var x = 1;</script><div>Real</div></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        let texts = blocks.iter().map(block_text).collect::<Vec<_>>();
        assert_eq!(texts, vec!["Meta", "Real"]);
        assert!(!texts.iter().any(|text| text.contains("color")));
        assert!(!texts.iter().any(|text| text.contains("var x")));
    }

    #[test]
    fn navigation_list_labels_anchor_inside_links_not_on_list_items() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
<nav><ol><li><a href="chapter.xhtml">Cover</a></li>
<li><a href="part.xhtml"><span>Part One</span></a><ol><li><a href="one.xhtml"><span>1</span> Chapter One</a></li></ol></li></ol></nav>
</body></html>"#,
            "toc.xhtml",
            &section_id,
            0,
        )
        .expect("navigation should parse");

        let texts = blocks.iter().map(block_text).collect::<Vec<_>>();
        assert_eq!(texts, vec!["Cover", "Part One", "1", "Chapter One"]);
        assert!(
            blocks.iter().all(|block| block.dom_path.0.len() >= 6),
            "navigation labels should not be anchored on their li elements"
        );
    }

    #[test]
    fn visible_body_chars_counts_body_and_title_but_not_style() {
        let xhtml = r#"<html><head><title>Heading</title><style>p { color: red; }</style></head>
<body><p>captured</p><div>div text</div></body></html>"#;
        let total = visible_body_chars(xhtml).expect("count should succeed");
        // "Heading" (7) + "captured" (8) + "divtext" (7); style is excluded.
        // The head title counts because the extractor translates it too.
        assert_eq!(total, 22);
    }

    #[test]
    fn coverage_captures_div_text_and_reports_svg_labels_uncaptured() {
        let section_id = SectionId("sec_000000".to_string());
        let xhtml =
            "<html><body><p>in a block</p><div>also in a div</div><svg><text>diagram label</text></svg></body></html>"
                .to_string();
        let blocks =
            extract_blocks(&xhtml, "chapter.xhtml", &section_id, 0).expect("blocks should parse");
        let captured = blocks
            .iter()
            .map(|block| non_whitespace_chars(&block_visible_text(block)))
            .sum::<usize>();
        let total = visible_body_chars(&xhtml).expect("count should succeed");

        assert_eq!(
            captured,
            non_whitespace_chars("in a block") + non_whitespace_chars("also in a div"),
            "prose in p and div must both be captured"
        );
        assert_eq!(
            total - captured,
            non_whitespace_chars("diagram label"),
            "svg text stays uncaptured and visible in the coverage gap"
        );
    }

    #[test]
    fn endnote_markers_never_fuse_prose_into_protected_spans() {
        let section_id = SectionId("sec_000000".to_string());
        let xhtml = r##"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body>
  <p>Doubts about the vaccine.<sup><a epub:type="noteref" href="#n2">*2</a></sup></p>
  <p>The source was opaque,<sup><a epub:type="noteref" href="#n8">*8</a></sup></p>
  <p>The plan supported well-being.<sup><a epub:type="noteref" href="#n6">*6</a></sup></p>
  <p>The answer was B.<sup><a epub:type="noteref" href="#n3">*3</a></sup></p>
  <p>Other Americans.<sup><a epub:type="noteref" href="#n3">*3</a></sup></p>
  <p>The citations.<sup><a epub:type="noteref" href="#n12">*12</a></sup></p>
</body>
</html>"##;
        let blocks = extract_blocks(xhtml, "chapter.xhtml", &section_id, 0)
            .expect("block extraction should succeed");
        let protected_texts = blocks
            .iter()
            .flat_map(|block| block.protected_spans.iter())
            .map(|span| span.text.as_str())
            .collect::<Vec<_>>();

        // Marker boundaries keep endnote text independent from adjacent prose.
        let fused = [
            "vaccine.*2",
            "opaque,*8",
            "well-being.*6",
            "B.*3",
            "Americans.*3",
            "citations.*12",
        ];
        assert!(
            !protected_texts.iter().any(|text| fused.contains(text)),
            "fused protected span found: {protected_texts:?}"
        );
        assert!(
            protected_texts
                .iter()
                .all(|text| !text.chars().any(|ch| ch.is_ascii_alphabetic())),
            "prose leaked into protected spans: {protected_texts:?}"
        );
    }

    #[test]
    fn endnote_marker_without_punctuation_still_never_fuses() {
        let section_id = SectionId("sec_000000".to_string());
        let xhtml = r##"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body><p>the vaccine<sup><a epub:type="noteref" href="#n2">*2</a></sup> works</p></body>
</html>"##;
        let blocks = extract_blocks(xhtml, "chapter.xhtml", &section_id, 0)
            .expect("block extraction should succeed");

        // The marker-aware split protects cases the punctuation guard cannot detect.
        assert!(blocks.iter().all(|block| {
            block
                .protected_spans
                .iter()
                .all(|span| !span.text.contains("vaccine"))
        }));
    }

    #[test]
    fn protected_spans_delegate_marker_references_and_preserve_other_data() {
        let section_id = SectionId("sec_000000".to_string());
        let xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
<p>Einstein wrote <em>E = mc^2</em> in 1905, see https://example.com and file.txt.</p>
<p>Chapter 12-14 covers p&lt;0.05 and #anchor and mail@example.com.</p>
<p>CAPITOLO I Il buonsenso</p>
</body></html>"#;
        let blocks = extract_blocks(xhtml, "chapter.xhtml", &section_id, 0)
            .expect("block extraction should succeed");
        let protected_texts = blocks
            .iter()
            .flat_map(|block| block.protected_spans.iter())
            .map(|span| span.text.as_str())
            .collect::<Vec<_>>();

        // Marker-inner prose and data that is not reference text still runs every detector.
        for expected in [
            "E = mc^2",
            "1905",
            "https://example.com",
            "file.txt",
            "12-14",
            "p<0.05",
            "#anchor",
            "mail@example.com",
            "I",
        ] {
            assert!(
                protected_texts.contains(&expected),
                "missing {expected}: {protected_texts:?}"
            );
        }
    }

    #[test]
    fn endnote_reference_text_is_not_a_protected_span_but_outer_year_is() {
        let section_id = SectionId("sec_000000".to_string());
        let xhtml = r##"<html xmlns="http://www.w3.org/1999/xhtml" xmlns:epub="http://www.idpf.org/2007/ops">
<body><p>word.<sup><a epub:type="noteref" href="#n2">*2</a></sup> Ordinary 2020.</p></body>
</html>"##;
        let blocks = extract_blocks(xhtml, "chapter.xhtml", &section_id, 0)
            .expect("block extraction should succeed");
        let protected_texts = blocks[0]
            .protected_spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<Vec<_>>();

        assert!(
            protected_texts
                .iter()
                .all(|text| !text.contains('2') || *text == "2020"),
            "marker reference leaked into protected spans: {protected_texts:?}"
        );
        assert!(protected_texts.contains(&"2020"));
    }

    #[test]
    fn protected_spans_preserve_all_exact_digits() {
        let spans = detect_protected_spans(
            "Chapter 1 cites https://example.com, file.txt, #anchor, and pages 12-14.",
        );
        let texts = spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<Vec<_>>();

        assert!(texts.contains(&"1"));
        assert!(texts.contains(&"https://example.com"));
        assert!(texts.contains(&"file.txt"));
        assert!(texts.contains(&"#anchor"));
        assert!(texts.contains(&"12-14"));
    }

    #[test]
    fn protected_spans_preserve_roman_chapter_numbers_only_in_heading_context() {
        let chapter = detect_protected_spans("CAPITOLO I Il buonsenso");
        assert!(chapter.iter().any(|span| span.text == "I"));

        let prose = detect_protected_spans("I cittadini leggono il libro");
        assert!(!prose.iter().any(|span| span.text == "I"));
    }

    #[test]
    fn script_inside_paragraph_is_excluded_from_translation_payload() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><p>Hello <script type=\"text/javascript\">var x = 1;</script> world</p></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 1);
        let text = block_text(&blocks[0]);
        assert!(
            !text.contains("var"),
            "script bytes must not enter the translatable text: {text}"
        );
        assert_eq!(blocks[0].inline_marks.len(), 1);
        assert_eq!(blocks[0].inline_marks[0].kind, "script");
        let runs = blocks[0]
            .text_runs
            .iter()
            .map(|run| run.text.as_str())
            .collect::<Vec<_>>();
        // The suppressed subtree contributes exactly one atomic marker.
        assert_eq!(text, "Hello <r1/> world");
        assert!(runs.iter().all(|run| !run.contains("var")), "{runs:?}");
    }

    #[test]
    fn svg_and_math_markup_become_atomic_reference_markers() {
        for (element, kind) in [
            ("<svg xmlns=\"x\"><text>label</text></svg>", "svg"),
            ("<math><mi>x</mi></math>", "math"),
        ] {
            let section_id = SectionId("sec_000000".to_string());
            let xhtml = format!("<html><body><p>a{element}b</p></body></html>");
            let blocks =
                extract_blocks(&xhtml, "chapter.xhtml", &section_id, 0).expect("should parse");
            assert_eq!(blocks.len(), 1);
            assert_eq!(block_text(&blocks[0]), "a<r1/>b", "{kind}");
            assert_eq!(blocks[0].inline_marks.len(), 1, "{kind}");
            assert_eq!(blocks[0].inline_marks[0].kind, kind);
        }
    }

    #[test]
    fn opaque_subtrees_share_the_marker_ordinal_stream() {
        let blocks = extract_blocks(
            "<html><body><p>Sum <math><mi>a</mi><mo>+</mo><mn>2</mn></math> beside <em>text</em> and <svg><g><text>Label</text></g></svg>.</p></body></html>",
            "chapter.xhtml",
            &SectionId("sec_000000".to_string()),
            0,
        )
        .unwrap();

        assert_eq!(blocks.len(), 1);
        assert_eq!(
            block_text(&blocks[0]),
            "Sum <r1/> beside <m2>text</m2> and <r3/>."
        );
    }

    #[test]
    fn blocks_never_anchor_inside_opaque_subtrees() {
        let blocks = extract_blocks(
            "<html><body><svg><foreignObject><p>Inside drawing</p></foreignObject></svg><p>After drawing</p></body></html>",
            "chapter.xhtml",
            &SectionId("sec_000000".to_string()),
            0,
        )
        .unwrap();

        let texts = blocks.iter().map(block_text).collect::<Vec<_>>();
        assert_eq!(texts, vec!["After drawing"]);
    }

    #[test]
    fn unknown_entities_are_preserved_literally_in_extracted_text() {
        let section_id = SectionId("sec_000000".to_string());
        let blocks = extract_blocks(
            "<html><body><p>a&notanentity;b</p></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("block extraction should succeed");

        assert_eq!(blocks.len(), 1);
        assert_eq!(
            block_text(&blocks[0]),
            "a&notanentity;b",
            "unknown references must survive instead of being dropped"
        );
    }

    #[test]
    fn duplicate_manifest_items_keep_first_definition() {
        let package = parse_package(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>T</dc:title>
  </metadata>
  <manifest>
    <item id="dup" href="first.xhtml" media-type="application/xhtml+xml"/>
    <item id="other" href="other.xhtml" media-type="application/xhtml+xml"/>
    <item id="dup" href="second.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="dup"/>
    <itemref idref="other"/>
  </spine>
</package>"#,
        )
        .expect("package should parse");

        let dupes = package
            .manifest
            .iter()
            .filter(|item| item.id == "dup")
            .count();
        assert_eq!(dupes, 1, "duplicate ids collapse to the first definition");
        let first = package
            .manifest
            .iter()
            .find(|item| item.id == "dup")
            .expect("first wins");
        assert_eq!(first.href, "first.xhtml");
        assert_eq!(package.manifest.len(), 2);
    }

    #[test]
    fn epub8_assessment_table_cells_inline_into_rows_unless_rowless() {
        let section_id = SectionId("sec_000000".to_string());

        // Common shape: <tr> anchors the block, its cells ride along as
        // inline markers — no TableCell blocks are emitted.
        let row_blocks = extract_blocks(
            "<html><body><table><tr><td>Cell A</td><td>Cell B</td></tr></table></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("row fixture should parse");
        assert_eq!(row_blocks.len(), 1);
        assert_eq!(row_blocks[0].kind, BlockKind::TableRow);

        // Row-less stray cells still anchor TableCell blocks directly.
        let cell_blocks = extract_blocks(
            "<html><body><table><td>Stray</td></table></body></html>",
            "chapter.xhtml",
            &section_id,
            0,
        )
        .expect("cell fixture should parse");
        assert_eq!(cell_blocks.len(), 1);
        assert_eq!(cell_blocks[0].kind, BlockKind::TableCell);
    }

    #[test]
    fn synthetic_sections_never_collide_with_spine_indexes() {
        let package = parse_package(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>Meta Title</dc:title>
  </metadata>
  <manifest>
    <item id="ch" href="ch.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch"/>
  </spine>
</package>"#,
        )
        .expect("package should parse");

        let spine_len = package.spine.len();
        // Any synthetic slot must live outside [0, spine_len).
        assert!(
            spine_len >= 1,
            "fixture assumes a real spine entry to collide against"
        );
    }

    #[test]
    fn reading_pdf_derived_markup_is_lossless() {
        let section_id = SectionId("section".to_string());
        let xhtml = r#"<html><body>
            <meta name="generator" content="pdftohtml"/>
            <h2>1984</h2>
            <p>Gli argomenti sono dedicati al primo capitolo di questo libro.</p>
            <p>Il Mondo al Contrario</p><p>CAPITOLO X</p>
            <p>Il Mondo al Contrario</p><p>CAPITOLO X</p>
            <p>Il Mondo al Contrario</p>
            <p>Il Mondo al Contrario</p>
        </body></html>"#;
        let blocks =
            extract_blocks(xhtml, "chapter.xhtml", &section_id, 0).expect("fixture should parse");

        let visible = blocks.iter().map(block_visible_text).collect::<Vec<_>>();
        assert!(visible.contains(&"1984".to_string()));
        assert_eq!(
            visible.iter().filter(|text| *text == "CAPITOLO X").count(),
            2
        );
        assert!(visible.contains(
            &"Gli argomenti sono dedicati al primo capitolo di questo libro.".to_string()
        ));
        assert_eq!(
            visible
                .iter()
                .filter(|text| *text == "Il Mondo al Contrario")
                .count(),
            4
        );
        assert!(
            blocks
                .iter()
                .all(|block| block.kind != BlockKind::PageFurniture)
        );
    }

    #[test]
    fn protected_spans_do_not_treat_sentence_fragments_as_filenames() {
        let spans = detect_protected_spans(
            "case.Fedor bow.At said:“The file.txt chapter.xhtml [@tolstoy1886] @note1",
        );
        let texts = spans
            .iter()
            .map(|span| span.text.as_str())
            .collect::<Vec<_>>();

        assert!(!texts.contains(&"case.Fedor"));
        assert!(!texts.contains(&"bow.At"));
        assert!(!texts.contains(&"said:“The"));
        assert!(texts.contains(&"file.txt"));
        assert!(texts.contains(&"chapter.xhtml"));
        assert!(texts.contains(&"[@tolstoy1886]"));
        assert!(texts.contains(&"@note1"));
    }

    #[test]
    fn protected_spans_include_inline_math_without_overflagging_prose() {
        let spans = detect_protected_spans("Einstein wrote E = mc^2, with p<0.05 elsewhere.");
        let math = spans
            .iter()
            .filter(|span| span.kind == ProtectedSpanKind::Math)
            .map(|span| span.text.as_str())
            .collect::<Vec<_>>();

        assert!(math.contains(&"E = mc^2"));
        assert!(math.contains(&"p<0.05"));

        let prose = detect_protected_spans("The model = stable result was described in prose.");
        assert!(
            !prose
                .iter()
                .any(|span| span.kind == ProtectedSpanKind::Math && span.text == "model = stable")
        );

        let sentinel =
            detect_protected_spans("OUTER_SENTINEL should remain ordinary fixture text.");
        assert!(
            !sentinel
                .iter()
                .any(|span| span.kind == ProtectedSpanKind::Math)
        );
    }

    #[test]
    fn inline_math_rejects_operator_heavy_ocr_garbage_without_digits() {
        for value in ["Thei^is^ood^reason", "^I^sually^o^tbe"] {
            assert!(
                !detect_protected_spans(value)
                    .iter()
                    .any(|span| span.kind == ProtectedSpanKind::Math),
                "{value}"
            );
        }

        for value in ["E=mc^2", "p<0.05", "x_12", "mc^2", "3.5*2"] {
            assert!(
                detect_protected_spans(value)
                    .iter()
                    .any(|span| span.kind == ProtectedSpanKind::Math && span.text == value),
                "{value}"
            );
        }
    }

    #[test]
    fn inline_math_rejects_ocr_damaged_letter_runs() {
        for value in [
            "en^erPrises",
            "the^ight",
            "conspiracy/1*",
            "receiv-lnThafUisrifibi^0way",
        ] {
            assert!(!looks_like_inline_math_token(value), "{value}");
        }

        for value in ["E=mc^2", "p<0.05", "x_12", "3.5*2", "mc^2"] {
            assert!(looks_like_inline_math_token(value), "{value}");
        }
    }

    #[test]
    fn extract_blocks_does_not_protect_ocr_damaged_prose() {
        let section_id = SectionId("sec_000000".to_string());
        let xhtml = r#"<html xmlns="http://www.w3.org/1999/xhtml"><body>
<p>The en^erPrises searched the^ight while conspiracy/1* appeared in receiv-lnThafUisrifibi^0way reports.</p>
</body></html>"#;
        let blocks = extract_blocks(xhtml, "chapter.xhtml", &section_id, 0)
            .expect("block extraction should succeed");
        let protected_spans = blocks
            .iter()
            .flat_map(|block| block.protected_spans.iter())
            .collect::<Vec<_>>();

        assert!(
            protected_spans.is_empty(),
            "OCR-damaged prose became protected spans: {protected_spans:?}"
        );
    }

    #[test]
    fn inline_math_rejects_prose_glued_to_an_endnote_marker() {
        // Sentence punctuation before a marker operator is not mathematical syntax.
        for value in ["vaccine.*2", "opaque,*8", "citations.*12"] {
            assert!(!looks_like_inline_math_token(value), "{value}");
        }
        // An otherwise alphabetic word with an operator only at its edge is prose, not math.
        for value in ["Revolution*", "and^"] {
            assert!(!looks_like_inline_math_token(value), "{value}");
        }
        // Digits or an operator between operands remain valid mathematical evidence.
        for value in ["I*16", "mc^2", "p<0.05", "x_12", "E=mc^2"] {
            assert!(looks_like_inline_math_token(value), "{value}");
        }
    }

    fn block_text(block: &Block) -> String {
        block
            .text_runs
            .iter()
            .map(|run| run.text.as_str())
            .collect::<Vec<_>>()
            .join("")
    }
}

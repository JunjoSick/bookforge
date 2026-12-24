# Architecture

BookForge is an EPUB-first translation engine. The program owns document
structure; language models translate prose segments only.

## Crates

- `bookforge-core` defines the IR, script-aware token estimation, segmentation,
  run settings (`ReasoningMode`, `BilingualMode`, `BilingualStyle`, profiles,
  presets), provider registry and pricing catalogs (including DeepSeek off-peak
  window calculation), progress events, cache namespace rules,
  glossary/style/entity helpers, and inline marker parsing.
- `bookforge-pdf` owns Poppler-backed PDF layout extraction, deterministic
  reconstruction, optional OCR recovery, synthetic EPUB assembly, and fidelity
  reports.
- `bookforge-epub` reads EPUB containers into the IR, reflows broken paragraphs
  (`reflow_epub`), validates output (plus EPUBCheck integration), and rebuilds
  EPUBs by patching original XML resources in place.
- `bookforge-llm` owns prompt rendering (`v3` single-segment, `batch_v5` batch,
  `book_bible.v1`, `editorial_consistency.v1`, `editorial_audit.v1`), the
  shared `OpenAiCompatibleProvider` transport and native `WireDialect`
  adapters (`provider_dialects.rs`: OpenAI-compatible, Anthropic Messages,
  Google Gemini `generateContent`), pre-translation Book Bible generation
  (`book_bible.rs`), two-pass editorial review (`editorial_review.rs`),
  batching, validation, repair, QA, context registries, and telemetry.
- `bookforge-store` owns the SQLite job store (migrations 1–16): job metadata,
  segment records, block translations, cache lookup, retry state, run
  snapshots, crash-safe `pending_publications`, per-wire-send
  `translation_attempts`, `editorial_review_suggestions`,
  `translation_revisions` (undo/revert history), and the Knowledge Base
  (`glossary_terms`, `style_sheets`, `entities`).
- `bookforge-audio` owns chapter extraction, typed narration chunking, TTS
  providers, resumable synthesis, stale-chunk cleanup, and optional ffmpeg
  stitching.
- `bookforge-cli` wires those pieces into commands (`translate`, `bible`,
  `editorial-review`, `resume`, `retry`, `reconfigure`, `correct`, `review`,
  `inspect`, `plan`, `estimate`, `validate`, `status`, `tail`, `watch`,
  `convert`, `reflow`, `glossary`, `style`, `entities`, `doctor`, `benchmark`,
  `audiobook`, and `serve` — the local web dashboard with Review Studio v2,
  live model catalog discovery, and SHA-256 cached PDF drop-in ingestion).

## Translation Flow

1. `translate` resolves profile, preset, reasoning mode, and optional `--plan`
   or `--auto-bible` settings. The default profile is `v1-fast`, which enables
   batching (`batch_v5`) and adaptive sizing.
2. The EPUB reader parses the package document, NCX files, spine XHTML, XHTML
   head titles, and visible body text into stable sections and blocks.
3. Segmentation groups blocks into bounded translation units. Code blocks and
   `translate="no"` spans are retained in the IR and preserved verbatim.
4. The CLI reserves output paths in preflight, creates a job, snapshots the
   input EPUB and resolved run settings, inserts segment records, and scans the
   cache (`CacheIdentity` v3).
5. `commands/translate/engine.rs` runs the shared checkpointed execution path
   used by both fresh translation and resume. Every wire attempt passes through
   `WireAttemptGuard` into the attempt ledger and enforces whole-job request,
   token, and USD budgets before dispatch.
6. Post-processing can run QA, fallback, and double-check passes depending on
   settings.
7. The EPUB writer stages the rebuilt book (replace or bilingual mode) and
   reports together through the 3-phase publication journal before atomically
   replacing the target export.

The key invariant is that models never produce EPUB structure. They produce
JSON translations of prose strings. Rust validates the response, maps
marker-protected prose back to known blocks, and patches the original package
resources.

## Pre-Translation Book Bible Flow

1. `bookforge bible` (or `translate --auto-bible`, or Wizard Step 4
   `POST /api/bible/generate`) parses the EPUB once and builds a compact,
   deterministic digest: OPUB metadata, chapter TOC, recurring proper nouns and
   terms from `extract_glossary_candidates`, and 4–6 stratified chapter
   samples.
2. `bookforge_llm::generate_book_bible` sends a single structured JSON call
   (with context-limit halving backoff) to propose named entities (with
   grammatical gender and role), conceptual glossary entries, and a structured
   `StyleSheet` (register, tense, quotation/punctuation conventions,
   do-not-translate list).
3. Approved entries are stored in SQLite under a deterministic `book_<sha12>`
   ID (or exported to `glossary.toml`, `entities.toml`, and `style.toml` via
   `--out-dir`) and automatically injected into prompts starting from Segment 1.

## Two-Pass Editorial Review Flow

1. **Pass 1 (Whole-Book Consistency Scan):** `editorial_review.rs` samples
   translated segments across chapters and asks a reviewer model to synthesize
   a book-wide consistency sheet (`summary` + structured rules covering
   transliterations, terminology, register, and typography) locked to
   `--review-language`.
2. **Pass 2 (Parallel Chunk Audit):** Using the Pass 1 consistency sheet,
   `editorial_review.rs` audits the full book in bounded chunks and returns
   block-targeted redline suggestions (`suggested_text`, severity, category,
   explanation).
3. **Validation & Application:** Every suggestion is checked by Rust against
   the source block's inline markers (`<mN>`, `<brN/>`, protected spans) before
   storage in `editorial_review_suggestions`. Applying a single redline or a
   selective batch snapshots the prior text into `translation_revisions`
   (enabling 1-click Undo/Revert via `correct --revert` or Review Studio) and
   rebuilds the EPUB in a single validated pass. Pass 1 rules can be promoted
   directly into the Knowledge Base (`POST .../promote-rules`).

## PDF Conversion Flow

1. The `convert` command (and the dashboard's `serve/pdf_ingest.rs`, which
   automatically converts + reflows dropped `.pdf` files into a SHA-256 cache
   under `<upload_dir>/pdf-cache/`) uses Poppler's `pdftohtml -xml` output as
   the raw layout and `pdftotext` as the comparison baseline.
2. `parse.rs` turns the XML into pages of positioned fragments and styled spans.
3. `reconstruct.rs` merges fragments into lines, detects columns and reading
   order, clusters paragraphs, repairs line-end hyphenation, and derives
   headings from font sizes.
4. When an OCR endpoint is configured, `ocr.rs` uses an `OcrEngine` and
   `OcrDialect` to recover low-confidence pages through an OpenAI-compatible
   API.
5. `epub.rs` writes the synthetic EPUB and `report.rs` records per-page column
   decisions, low-confidence actions, media counts, and layout warnings.

The produced EPUB then flows through the ordinary BookForge pipeline. The PDF
crate is an ingestion front end, not a parallel translation path.

## Audiobook Flow

1. `text.rs` turns a parsed `bookforge_core::ir::Book` into chapters and typed
   title, heading, and body narration chunks. It splits within the configured
   provider character limit at sentence boundaries where possible.
2. `provider.rs` and `provider/` define `TtsProvider` and provide
   OpenAI-compatible, Gemini, ElevenLabs, and deterministic mock providers.
3. `builder.rs` orchestrates book to chunks to audio files with bounded
   concurrency, atomic per-chunk writes, content-and-settings-hashed file-based
   resume, and a JSON manifest.
4. The `--prune` path uses `cleanup.rs` to identify and remove managed chunk
   files that the current plan no longer uses.
5. `stitch.rs` optionally joins chunks per chapter and assembles a chaptered
   `.m4b` through `ffmpeg`. If `ffmpeg` is absent, it warns and leaves the
   per-chunk files intact.

The same invariant applies as in translation: deterministic Rust owns chapter
extraction, chunking, file layout, and resume. Providers receive plain text
chunks and return audio bytes.

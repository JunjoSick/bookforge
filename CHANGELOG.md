# Changelog

## [Unreleased]

## v3.1.0 - 2026-12-28

A major feature release on top of v3.0.0 delivering the overhauled web
dashboard, native Anthropic & Google Gemini providers, the Pre-Translation
Book Bible, Two-Pass Smart Editorial Reviewer & Review Studio v2, end-to-end
reasoning controls, Wizard PDF auto-convert & bilingual layout controls,
DeepSeek off-peak window awareness, durable export publication, and
per-wire-send accounting.

### Compatibility & Storage Notes

- **SQLite migrations 13–16:**
  - Migration 13 adds `pending_publications` for crash-safe export publication
    recovery.
  - Migration 14 expands `translation_attempts` and adds
    `translation_attempt_segments` for per-wire-send request accounting.
  - Migration 15 adds `editorial_review_suggestions` to store Pass 1 whole-book
    consistency sheets and Pass 2 marker-safe editorial redlines.
  - Migration 16 adds `translation_revisions` to preserve pre-correction block
    snapshots for 1-click Undo/Revert in the browser Review Studio and CLI
    `bookforge correct --revert` / `--revert-original`.
- **Job & cache isolation:** New jobs record build identity and refuse unsafe
  cross-version rebuilds until compatibility is verified (`resume --check`).
  `CacheIdentity` v3 includes hashed primary/fallback endpoints so switching
  servers never silently reuses translations from a different endpoint.
  Literary translation prompts moved to `v3` / `batch_v5` (and `"auto"`
  source-language Knowledge Base lookups now load Book Bible entries cleanly).

### Highlights since v3.0.0

- **Direct native Anthropic & Google Gemini providers (#207):** Added a shared
  `WireDialect` abstraction (`OpenAiCompatible`, `Anthropic`, `Gemini`) inside
  `OpenAiCompatibleProvider` so Anthropic Messages (`POST /v1/messages`,
  `x-api-key`, `anthropic-version: 2023-06-01`, ephemeral system-prompt
  caching, native extended `thinking` budgets) and Google Gemini
  (`POST /v1beta/models/{model}:generateContent`, `x-goog-api-key` header,
  `systemInstruction`, native `responseMimeType`, native `thinkingConfig`)
  inherit existing HTTP pooling, latency-aware timeouts, `WireAttemptGuard`
  accounting, retry-after/529 backoff, and cancellation across every CLI and
  dashboard workflow. Added bundled pricing entries and live model discovery
  in `POST /api/providers/models`.
- **Wizard PDF drop-in auto-convert, Bilingual toggle & DeepSeek off-peak window (#207):**
  - Wizard Step 1 accepts `.epub` and `.pdf` uploads and automatically runs
    `bookforge-pdf` conversion + `reflow_epub --pdf-cleanup` backed by a
    SHA-256 content-addressed cache (`<upload_dir>/pdf-cache/`) shared across
    `POST /api/upload/convert-pdf`, `/api/estimate`, `/api/bible/generate`, and
    `/api/translate`.
  - Wizard Step 4 adds an **Output layout** selector (**Translated only**,
    **Bilingual interleaved**, **Bilingual inline** with CSS style and inline
    separator) forwarded to `--mode`, `--bilingual-style`, and
    `--bilingual-separator`.
  - Added UTC `16:30–00:30` DeepSeek off-peak pricing awareness (`-50%`
    chat/flash, `-75%` reasoner/pro) in `bookforge-core`, `/api/estimate`, and
    Wizard Step 4 with an optional cancellable **Schedule for 16:30 UTC**
    countdown launcher.
- **Pre-Translation "Book Bible" (#206):** Added a 1-call pre-flight Book Bible
  engine (`crates/bookforge-llm/src/book_bible.rs`, `prompts/book_bible.v1.md`)
  feeding EPUB metadata, TOC, deterministically mined proper nouns/terms, and
  stratified chapter samples to produce entities, glossary terms, and a style &
  typography sheet before Segment 1. Added `bookforge bible` (`--dry-run`,
  `--out-dir` TOML export, `--json`), `translate --auto-bible`,
  `estimate --book-id`, and an interactive editable Wizard Step 4 preview bound
  by deterministic `book_<sha12>` IDs.
- **Two-Pass Smart Editorial Reviewer & Review Studio v2 (#204, #205):** Added
  `bookforge editorial-review` (including `--apply-saved high|all` for offline
  batch application of saved redlines) and the browser Review Studio editorial drawer:
  Pass 1 whole-book consistency scan + Pass 2 parallel chunk redlining with
  strict marker/placeholder validation, inline word-level LCS diffs with atomic
  `<m1>`/`<br1/>` marker tokens, selective batch apply (`POST .../apply-batch`
  by severity or category in one EPUB rebuild), 1-click Undo/Revert backed by
  Migration 16 (`POST .../segments/{id}/revert` and `correct --revert` /
  `--revert-original`), Knowledge Base rule promotion
  (`POST .../promote-rules`), and `--review-language` commentary language lock.
- **Web Dashboard UI overhaul, Live Model Picker, `ReasoningMode` & Literary Prompts (#202, #203):**
  - Overhauled dashboard UI, information architecture, accessibility, keyboard
    navigation, responsive 390–1440px layouts, dark/light theme persistence,
    and real-server Playwright Chromium E2E test suite.
  - Added live searchable provider model catalogs (`POST /api/providers/models`),
    end-to-end `ReasoningMode` (`auto|off|on|low|medium|high`) across CLI,
    estimates, and dashboard with wire-format hints, QA guards, and upgraded
    `v3` / `batch_v5` literary translation prompts.
- **Durability, accounting & EPUB fidelity (#195, #201):** Preflight reserves
  outputs, sidecars, and event logs before registration; 3-phase crash-safe
  publication journal; per-wire-send attempt ledger; persistent
  `--max-job-requests`, `--max-job-tokens`, and `--max-job-cost-usd` ceilings;
  calibrated estimates with `deepseek-flash` pricing; baseline-aware EPUBCheck
  validation; bilingual ID/link hygiene; `zh-Hans`/`zh-Hant` language tags;
  and authenticated `GET /api/jobs/{id}/epub` downloads.

## v3.0.0 - 2026-10-23

The first release since v2.6.1. It ships the 2026-08 deep-audit remediation
campaign (merged in #112): security hardening around the local dashboard,
reliability repairs in the checkpoint/resume lifecycle, translation-quality
work and audio/PDF fixes. It also ships the September-October work that came
out of real-book runs: typeset PDFs now convert into clean, chaptered EPUBs,
and batch translation no longer leaves paragraphs untranslated on transient
failures, mangled item IDs or bare language codes.

Read **Breaking-ish changes** below before upgrading. The dashboard now
requires its session token by default, `--ui json` lines are wrapped in a
versioned envelope, `doctor` exits non-zero when a check fails, and the
`clear` commands need `--yes`. Cached translations from earlier versions are
not reused (cache key schema v3). `docs/AUDIT-2026-08-31.md` tracks the audit
findings.

### Release pipeline

- Fix the macOS build. The process-liveness check compiled only on macOS and
  other non-Linux Unix called a string method on raw command output, so the
  macOS binaries failed to build. CI now runs clippy on macOS, and the release
  gate requires it.
- Let release tags on a merge commit pass the release gate. The gate required
  a `CodeQL` check run that GitHub creates only for pull-request commits, so no
  tag on the release branch's own merge commits could publish. It now reads
  code scanning directly: a CodeQL analysis of the exact commit that did not
  error, and no open high or critical alert on the release branch. The gate's
  synthetic tests now run in CI.

### Security

- Harden the dashboard's resume route: it checks the job-id allowlist like the
  other job routes, and passes the id to the replacement worker after `--`, so
  an id can never be read as an option.
- **Security:** the browser dashboard authenticates by default. The server
  prints a one-time bootstrap URL containing its session token, and every
  route beyond that page requires the token in the `x-bookforge-csrf` header —
  closing the hole where any local process could harvest a token from `/` and
  spend remembered provider keys. `--no-auth` restores unauthenticated serving
  for consoles-only environments.
- **Security:** `.bookforge` roots are created private (0700 on Unix) from the
  first moment, pre-existing loose components are tightened at startup,
  dashboard-uploaded EPUBs are written 0600, and estimate-upload parsing uses
  unpredictable owner-only temporary directories that self-delete.
- **Security:** cancel requests check whether the stored worker PID is alive
  before any process action, so PID reuse can no longer kill unrelated trees.
- **Security:** job ids passed through dashboard routes are strictly
  allowlisted before reaching filesystem paths, blocking traversal-shaped
  reads of arbitrary files.
- **Security:** concurrent dashboard launches are capped, protecting against
  many parallel billable runs sharing remembered keys, and every launch runs
  behind a panic boundary so a crash cannot take the server down mid-run.
- **Security:** book text enters prompts inside fenced, sanitized context
  blocks instead of unfenced sections, shrinking the prompt-injection surface
  while validation still bounds structural damage.
- **Security:** archive reads for `reflow` and `validate` now go through the
  same decompression budget as translation parsing — no CLI command remains
  that an under-declared zip entry can OOM.
- Infrastructure hardening: CI gains a least-privilege permissions block,
  SHA-pinned actions, and a checksum-verified EPUBCheck download; zip is built
  deflate-only on the pure-Rust zlib-rs backend (drops the zstd-sys C
  toolchain requirement); explicit ignore rules cover test-key files and
  editor scratch directories.

### Reliability

- Stop rejecting complete batch responses as incomplete. Batch prompts gave
  each item its internal ID, such as
  `seg_sec_000000_b_000070_be51253472d4:b_000130`, and models copied these
  long, look-alike IDs back mangled: in two runs of one book, 139 of the 142
  items reported missing had come back translated and in order under a
  mangled ID, and each such response was split and sent again. Prompts now
  number items `i1`, `i2`, ... and responses are mapped back to the real
  items; a response that echoes the full ID is still accepted.
- Name the languages in prompts. A target given as a code reached the model
  as "Translate from the source language to it.", and on some batches the
  model returned every paragraph untranslated; replaying those prompts gave
  the same result every time, and none once the prompt said Italian. Prompts
  now name a known ISO 639-1 code with the code kept, such as `Italian (it)`;
  full names and other values are used as given. On that book the items
  rejected and sent to repair fell from 72 and 90 per run to 13.
- Repair batch responses whose translations contain unescaped straight double
  quotes, the cause of the `expected , or } at line 1 column N` failures: the
  source used typographic quotes and the model wrote them back as bare `"`.
  The repair runs only after a strict parse fails, reads a quote as closing a
  string only where a batch response can continue, and must yield a response
  with no keys a batch response lacks; the items are then validated as before.
  It repairs five of the six malformed responses captured on that book; the
  sixth stops mid-string and is still rejected.
- Batch prompts now ask for one output item per input item in input order,
  including items whose text stays unchanged, and for straight double quotes
  to be escaped. The prompt version is unchanged, so cached translations
  remain valid.
- Together, on one English-to-Italian book with DeepSeek v4-flash and the
  default profile, two runs before and three after: requests 164 and 169
  became 116 to 127, incomplete responses 24 and 21 became 0 or 1, batch
  splits 22 became 0 to 4, and input tokens 316k and 327k became 284k to 285k.
- Add `BOOKFORGE_DEBUG_BATCH_RESPONSE_DIR`. When set, each batch response that
  fails to parse or has items rejected is written there with the prompt, the
  requested items, each rejected item's error and the provider's content, so
  the request can be read and replayed after the run. Nothing is written or
  logged otherwise; the files contain book text.
- Retry batch requests that fail to connect at least three times, whatever the
  profile allows. A connection error never reaches the provider and is never
  billed, but under the default one-attempt profile it failed every item of
  its batch; on one book that left 15 paragraphs untranslated.
- Stop splitting batches the planner has already sized to fit the timeout.
  The check before sending judged a batch by its truncation budget, about
  three times its expected output, so batches went out a few paragraphs at a
  time: one book's 114 planned batches became 376 requests. The check now
  uses the planner's own expected-output estimate; output budgets and the
  per-request timeout extension are unchanged. On the same book requests fell
  to 164 and untranslated paragraphs from 25 to 2.
- Give a single paragraph that came back as malformed JSON one more attempt,
  even when the profile allows only one. Larger batches already got several
  through bisection.
- Fix `translate --validate-output` failing after the translation whenever
  `--out` was a bare file name such as `book.it.epub`. The output and its
  validation report were compared through their parent directory, and a bare
  name's parent is the empty path, which could not be resolved. The EPUB was
  written, but the run exited 1 without its validation and report files.
- Fix resuming a paused job on Windows intermittently failing with "Access is
  denied (os error 5)". The resume signal replaced the worker's control file
  while the paused worker was reading it; control and sidecar files are now
  replaced with POSIX rename semantics, which succeed during such reads.
- Human corrections are frozen by SQL inside single immediate transactions:
  `INSERT … WHERE human_corrected = 0` guarantees neither the CLI worker nor a
  dashboard job racing the same segment can overwrite an accepted correction,
  including during deliberate double-runs via `resume --force`.
- Each segment checkpoint commits as one transaction instead of three to five
  separate autocommits, removing crash windows between related writes.
- One malformed batch response can no longer abort a paid run. Failures
  carrying the phantom `"unknown"` segment id are re-attributed to the actual
  requested segment (or dropped with a warning when unattributable), and the
  checkpoint writer survives per-command errors: each poisoned command is
  logged as an error event and skipped, with a final
  `checkpoint_dropped_commands` warning totaling what was lost versus saved.
- Resume tells the truth again. Completion is decided from persisted segment
  statuses — not merely from rebuilt blocks — so jobs whose segments failed
  again during resume no longer report `succeeded`, and dead-row failures are
  surfaced. Hard command errors mark jobs `failed` instead of leaving them
  stuck `running`.
- Plain `resume` acquires a worker lease just like the dashboard, preventing
  two live workers from doubling provider spend on the same job.
- The pause/stop watcher owns one long-lived store connection instead of
  reopening and fully migrating SQLite roughly ten times per second for the
  life of every run.
- Interrupting matters everywhere: Ctrl+C during `resume` cancels cleanly, an
  attached TUI quit passes cancellation through, and late pause/stop requests
  can no longer rewrite terminal outcomes in the completion window.
- Exit codes are a stable documented taxonomy: `0` success/intentional stop,
  `1` runtime failure, `2` usage error, `3` finished-with-unresolved-segments,
  `130` interrupted. `doctor` exits non-zero on failed checks with `--no-fail`
  preserving green scripts.
- Store hardening: job and segment statuses gain typed enums at the boundary
  enforced by CHECK constraints (migration 10, defensive `Unknown` decode);
  the bundled SQL migration files become documented-and-parity-guarded rather
  than silently drifted; retention groundwork lands as the store API
  `JobStore::prune_jobs` (age/count/dry-run, running jobs protected per
  deletion; a user-facing command is planned separately); file hashing
  streams in chunks instead of reading whole EPUBs into RAM; startup sweeps
  empty `retry_pending_overrides_<pid>` directories whose owner process is
  gone.

### Quality and performance

- Stop untranslated prose from hiding behind reference context. A Notes,
  Bibliography, References, Works Cited or Index section title, a leading
  `p. 12.`, or an `in English:` gloss now only excuses an unchanged block
  shorter than 120 characters; longer unchanged or near-copied text is checked
  like any other prose. A long citation that should stay verbatim needs
  explicit acceptance with `bookforge correct`.
- Hold saved and cached results to the same source-copy rule as fresh output.
  A cache hit that fresh output could not pass is treated as a miss. On
  resume, previously accepted provider output that contains a blocking copy
  moves to `needs_review` with its text, usage and provenance unchanged, and
  is not retranslated automatically. Human-accepted segments are never
  rechecked and are never shared across jobs.
- Keep human corrections out of the double-check pass on resume. The stored
  correction was protected, but the rebuilt EPUB could still pick up an
  automated rewrite of the same segment.
- Accept batch translations whose only source-copy finding is an editorial
  warning for a title, heading, or short proper-name line. Previously the
  report called these warnings while the parser still rejected the blocks.
  Unchanged prose and structural violations continue to fail validation.
- Split packed EPUB endnotes at consecutive anchored note backlinks during
  reading and rebuilding, keeping note text, formatting, and link targets intact.
  Converted books no longer send an entire multi-note paragraph as one oversized
  translation block.
- One canonical script-aware token estimator (`bookforge_core::token_estimate::estimate_tokens`)
  replaces eight divergent per-crate helpers (chars/4, bytes/4, words×4/3,
  dominant-case-class weighting) across batch packing, scheduler context
  budgets, glossary selection, QA and double-check chunking, the EPUB reader,
  provider mocks, and the judge examples. Unspaced-script characters (Han,
  Kana, Hangul) weigh one token each; everything else keeps the classic four
  characters per token, so mixed-script text is priced by proportion instead of
  a whole-text verdict. `CACHE_KEY_SCHEMA_VERSION` bumps to v3 and glossary
  fingerprint payloads to schema 2, invalidating cached translations produced
  under differently-sized segment groupings or glossary packing.
- Output-token budgets are honored uniformly: the effective ceiling is the
  smaller of the user cap and the context remainder, floors apply to net
  output, and batch and single-segment paths behave identically.
- Transient batch retries are paced with backoff and classify 408/425 as
  retryable; malformed JSON responses tolerate markdown fences and trailing
  prose, avoiding needless split/retry churn.
- Double-check concurrency settings are actually used; multiple correction
  rounds run for real, and applied corrections persist transactionally with a
  visible persistence marker before terminal events drain.
- Long prompts stopped shipping mojibake em-dashes; seven templates were
  repaired and a guard test keeps them clean.
- EPUB internals: script/style/svg/math content is suppressed as verbatim
  paired markers instead of being absorbed as translatable inline text;
  marker nesting is depth-capped; sixteen divergent helper implementations
  collapsed into one platform-neutral utility; validation matches extensions
  case-insensitively and checks each file once.
- Script-aware source-copy detection replaces the heuristic's Latin biases.
- Terminal surfaces sanitize external text, unify tri-state flag syntax,
  keep `--ui json` stdout free of human chatter, emit honest
  `DroppedEvents` records when events are lost, and rebaseline rate/ETA on
  resume epochs.
- Pricing loaders and provider/model defaults collapsed into one
  `bookforge_core::providers` registry (CLI wrappers, judge examples, and the
  glossary base-url table all consume it); bundled pricing JSON lives in a
  single package-owned copy instead of three divergent tree paths; `estimate`
  gains an optional `--pass-costs` breakdown covering QA/double-check/repair
  planning heuristics (`--double-check-passes`, `--repair-share`).
- Dead code removed after caller verification: unused core config/marker/
  entity/IR helpers, several CLI-only store/test plumbing pieces, PDF's dead
  image-type arms, and a wide slice of audiobook crate internals (public
  serde/report schemas untouched); the cache namespace gains its missing
  glossary domain separator.

### Audio

- A transient network failure during ElevenLabs auto-model selection now
  degrades deterministically to the cheapest suitable tier (never Eleven v3 or
  another premium tier) instead of failing open to Multilingual v2 pricing;
  the deterministic choice keeps resumed runs cache-compatible, and library
  consumers see `degraded: true` plus a reason.
- Audiobook output directories are locked cross-process while a build runs;
  concurrent invocations fail fast instead of corrupting manifests or pruning
  the other run's paid chunks, and stale locks left by dead processes are
  reclaimed automatically.
- Sentence chunking understands CJK punctuation (`。！？`) and stops cutting CJK
  prose mid-word and English sentences after abbreviations such as "Mr.".
- ffmpeg never blocks waiting for terminal input (`-nostdin`, null stdin),
  runs under timeouts, and is killed-and-reaped when hung; `--loudnorm`
  normalizes per-chapter intermediates so chapter markers track the published
  audio, and silently ignored options now warn loudly instead.
- `--prune` sweeps crash debris (interrupted `.part.tmp` writes, legacy
  `.replace.bak` backups, staged concat inputs) while never deleting managed
  outputs or lock files.

### PDF

- Rebuild typeset books from PDF with far fewer broken paragraphs. Page
  numbers are recognised from their page-to-page sequence and dropped, so a
  sentence running over a page break stays one paragraph instead of being
  cut by the folio. Note reference marks stay inline in their sentence as
  `<sup>` instead of becoming paragraphs of their own, a title wrapped over
  several centred lines becomes one heading, and font sizes declared on an
  earlier page apply to later ones. On one 213-page book the paragraph count
  fell from 1,604 to 885 and stray note numbers from 416 to 8.
- Keep each numbered note from a PDF in its own paragraph. One-line notes
  share a margin and ordinary leading, so a page's notes used to run
  together, several to a paragraph, and the translator saw them as one
  block. A line now starts a new note when it opens with a label ("12. ",
  "12 ", "[12]", a raised 12) that the next label continues at the same
  left edge and size, and the line before it ends short of the measure or
  closes a sentence. Wrapped note lines stay with their note, and prose that
  wraps onto a number at line start, a year included, is not split. This is
  the PDF counterpart of the EPUB endnote split.
- Rank PDF heading sizes that recur across pages ahead of one-off title-page
  type. A cover and title page set in two large sizes used to take two of the
  three heading levels, leaving section headings as plain paragraphs.
- Read a title set across a two-page spread once. Text lying wholly outside
  its page is skipped and counted in the conversion report.
- Drop printed page numbers from a PDF's contents page. Each entry's page
  number sits flush right on the entry's first line, too far from the title to
  join it, so the numbers became paragraphs of their own or ran into the next
  entry's text. A number is dropped only on a page with at least three that
  share a right edge, rise down the page, and stay within the document's page
  count, which keeps years and table figures.
- Continue body text that runs over a page break below the previous page's
  footnotes. The next page's opening words were glued onto the last footnote,
  leaving the body paragraph cut mid-sentence and the note garbled. Text now
  continues the last paragraph set at its own size, skipping notes and other
  smaller type at the foot of the page. On one 213-page book, sentences split
  across two paragraphs fell from 22 to 11.
- Stop deleting footnote lines as running footers. Two notes that end with
  the same short line ("Title, 189.") put it in the bottom margin band of two
  pages, so it matched as a repeated footer and both copies were dropped. A
  margin line now counts as a running head or foot only when it stands apart
  from the text of its own size next to it.
- Split converted PDFs into one XHTML file per chapter by default, starting
  a chapter at each level-1 heading. A typical book now produces one file per
  chapter plus front matter: a 213-page book that used to be one 600 KB
  `content.xhtml` now converts to 5 files, the largest 250 KB (a cover, the
  title pages with the introduction, and three chapter files; its fourth
  chapter's title is set as an image, so that chapter shares the third's
  file). A half-title page or part title with nothing but headings merges
  into the next chapter, so no file is empty or heading-only. A document
  with fewer than two chapters of body text, such as a paper whose only
  level-1 heading is its title, keeps the single `content.xhtml` byte for
  byte, and so does a book where level-1 headings are more than 256 or more
  than half of its text blocks, with a conversion warning.
  `--chapter-prefix` works as before.
- List each chapter's own sections under it in the contents of a
  multi-file EPUB, linked into that chapter's file. Heading ids now count
  across the whole book, so they stay unique between files.
- Keep sections of the same rank as siblings in the PDF-derived contents
  when a rank is skipped. A chapter heading followed by numbered `h3`
  sections listed each section inside the one before it.
- Stop `convert` from leaving pdftohtml's page images next to the source
  PDF. They were never used and stayed behind after every conversion.
- Credit text that continues a paragraph from an earlier page to the page it
  was read on, and stop warning about pages whose only text was a page number
  or running header. The conversion report no longer calls a page full of
  text "no text reconstructed".
- Temporary working directories are cleaned up through RAII even when figure
  or media passes fail early; successful OCR no longer wipes figure blocks
  anchored on the same pages; running-header removal is accounted for before
  coverage thresholds fire spurious OCR.
- Generated conversion artifacts gain deterministic content-hashed UIDs,
  respect `SOURCE_DATE_EPOCH`, and build their table of contents from the
  detected heading structure; caption detection warns when non-English labels
  will be missed; render sizes and OCR request bodies are capped.
- RTL lines (Arabic/Hebrew) emerge in logical reading order via a line-level
  bidi pass; dominant-RTL pages report `rtl_dominant` and stop skewing the
  coverage metric with embedding controls; justified-CJK kinsoku continuations
  merge across pages without invented spaces; caption detection now covers
  CJK typed prefixes (図/图/圖/表), a language-neutral lead-word fallback, and
  fullwidth ordinals — the foreign-caption warning fires only for numeral
  systems outside that repertoire.
- A PopplerBackend seam plus an in-process fake poppler drive the conversion
  test matrix on any OS, so env-scrubbing, timeouts, pipes, and cleanup claims
  no longer ship untested on Windows (TEST-2/PDF-2).

### Large-book dogfooding

Fixes from a live English-to-Italian run of a 400-page-scale EPUB.

- **Latency-aware batch budgets:** batch planning caps output tokens so the
  expected generation fits inside 80% of the request timeout, and the provider
  extends an individual request's deadline to cover its own output budget
  (never below the configured timeout, with a one-time log when it engages).
  Large single-segment batches no longer race a fixed 180s deadline. A
  slow-trickling-body regression test now proves the client timeout fires
  mid-body instead of hanging.
- **In-flight visibility:** `RequestProgress` heartbeats (every 5s per
  outstanding request) make long normal generations distinguishable from a
  stall, and `RequestStarted` gained an optional `effective_timeout_seconds`.
- **Structured, block-attributed QA findings:** deterministic findings persist
  with `kind`, instance severity, message, and `block_id` (migration 11).
  Source-copy hits on title/heading/short proper-noun blocks are warnings —
  leaving a book title or author line untranslated is editorially correct —
  while unchanged prose stays an error. Reports, `status`, and the review page
  prefer structured rows; legacy error strings decompose through a documented
  parser. The CLI no longer regex-parses engine error text.
- **Honest `estimate --pass-costs`:** per-pass surcharge lines plus a real
  `Estimated total incl. passes` (the old line printed the surcharge alone,
  less than the primary estimate). JSON events gained
  `est_cost_usd_passes`/`est_cost_usd_total`.
- **Supervised retries:** `retry` gains `--ui`, spawns a supervised
  replacement worker whose deaths are surfaced (`replacement_worker_died`
  events with exit status and stderr tail), respawn with exponential backoff,
  and bounded give-up that marks the job honestly. Root-caused and fixed the
  silent respawn loop from the dogfood run: the dashboard resume path held
  the runtime launch claim across child spawn, so every replacement worker
  bailed instantly on the claim check with its stderr discarded.
- **Friendly validation errors:** persisted error text no longer leaks raw
  serde internals ("missing field `translation` at line 1 column 157");
  categorized plain-language sentences instead, with raw detail in debug logs.
- `--no-thinking` and the provider connection flags gained real help text.

### Breaking-ish changes

Automation consumers: `--ui json` stdout now carries a versioned envelope
(UI-23). Every line is `{"v":2,"kind":"event"|"audiobook","payload":{…}}`:

- `translate --ui json` and `resume --ui json`: each line previously was a raw
  `ProgressEvent` object; it is now `kind:"event"` with that same object as
  `payload`. Update parsers to read `payload`.
- `audiobook --ui json`: each line previously was a raw `{"event":"…",…}`
  object; it is now `kind:"audiobook"` with that object unchanged as
  `payload`.
- Scripts pinned to the old shapes can pass `--ui json-v1`, a deprecated alias
  that reproduces the raw v1 streams byte-for-byte. The persisted
  `events.jsonl` file log, `tail <job-id> --json`, and dashboard SSE frames are
  **unchanged**. See `docs/events.md` for the full contract and stream table.
- Rendering consolidation (UI-31): all four dashboards (TUI, progress bars,
  `tail` reconstruction, serve folds) now share one RunState+EpochTracker view
  and formatter set. Visible nits: an ETA of zero/unknown renders as `—`
  instead of `0s` in the bars' rate line, and `tail`'s human reconstruction
  block gained a `status:` row using the shared status vocabulary. Counts,
  rates, and ETA values were already cross-checked by the wave-2 epoch tests
  and remain identical otherwise.
- `glossary clear`, `style clear`, and `entities clear` now require an
  explicit `--yes` before they destroy data.
- `doctor` exits non-zero when health checks fail (see Reliability) — scripts
  that treated a failed check as green need `--no-fail`.
- The dashboard authenticates by default (see Security): scripts driving the
  loopback API without the session token receive `401`. `--no-auth` opts out.
- The `bookforge-audio` crate's internal surface was trimmed: narration text
  helpers (`Chapter::text`, `chunk_text`, `chapters_from_book`), ElevenLabs
  constants/`fetch_elevenlabs_subscription_with_key`/`resolve_preferred_elevenlabs_model`
  (superseded by `*_reported_with_cancel` variants), and
  `single_file_ffmpeg_args` are no longer public. The serde report/manifest
  schemas are unchanged.

### Audit corrections

- PDF-1 was refuted: `cargo test -p bookforge-pdf` compiles and runs on
  Windows, and the ungated tests touch none of the cfg(unix) helpers.
- PDF-4 was refuted with poppler 26.08 evidence: adding `-i` to pdftohtml
  strips the image-placement tags the converter relies on, so the flag stays
  absent deliberately.

## v2.6.1 - 2026-07-21

- **Security:** ElevenLabs keys are no longer passed to the quota lookup through
  a process environment variable. Setting `set_var` in a multi-threaded program
  is unsound on Unix and let concurrently spawned children inherit the key.
- **Security:** EPUB decompression is bounded by entry count, per-entry and total
  uncompressed size, and compression ratio, enforced during the read so an entry
  that understates its size in the header cannot expand unchecked.
- **Security:** poppler invocations time out, have their output capped, and run
  with a cleared environment plus a narrow allowlist, so a compromised tool no
  longer sees every provider key. Temporary directories are randomized and 0700.
- **Security:** provider responses, OCR responses and event-log lines are read
  against explicit byte ceilings.
- **Security:** `.bookforge` directories are created 0700 and EPUB snapshots 0600
  on Unix, applied at creation.
- **Security:** dashboard-spawned jobs receive only the provider key they need,
  and dashboard responses carry CSP, `X-Frame-Options`, `nosniff`,
  `Referrer-Policy` and `Cache-Control: no-store`. The Google Fonts dependency is
  gone in favour of a system font stack.
- **Security:** release workflow actions are pinned to commit SHAs via
  `dist-workspace.toml`, so the pins survive workflow regeneration.
- Fixed `eleven_v3` audiobook runs failing with `unsupported_model`: the request
  carried `previous_text`/`next_text`, which that model rejects.
- Fixed the ElevenLabs quota preflight comparing raw characters against a balance
  denominated in credits, which warned about runs that comfortably fit.

## v2.6.0 - 2026-07-21

- **Breaking:** existing audio chunk caches are invalidated by the
  `bookforge-audio-v2` synthesis hash and manifest schema 3. The manifest adds
  narration kind, seed, language, text-normalization, gaps, and author data
  while retaining serde-defaulted backward reads. Rerun audiobook jobs with
  `--prune` to remove superseded chunk files (`--prune --dry-run` previews the
  cleanup).
- Audiobook narration now preserves document hierarchy: chapter titles and
  in-section headings are emitted as separate typed chunks instead of being
  packed into body prose. Stitching adds configurable chapter, title/heading,
  and paragraph silence (1200/800/0 ms by default), with automatic ElevenLabs
  `<break>` tags on supported v2 models.
- ElevenLabs synthesis now supplies up to 300 characters of same-chapter
  `previous_text` and `next_text` for smoother joins, plus optional `--seed`,
  `--language`, and `--text-normalization` controls. Language codes are sent
  only to Flash/Turbo v2.5 and are warned-and-dropped for every other model or
  provider.
- A chaptered `audiobook.m4b` with chapter markers and title/artist metadata is
  now the default deliverable when ffmpeg is available; `--no-book-file` opts
  out and `--single` adds a flat audio file for on-the-go listening. Added
  configurable whole-book `--loudnorm` while leaving per-chapter files
  unnormalized.
- Added schema-1 per-character TTS pricing in
  `crates/bookforge-cli/pricing/audio-providers.json`, estimated dollar/credit
  cost in audiobook plan and dry-run output, and a non-fatal ElevenLabs
  subscription-quota preflight. Pricing figures are estimates; provider billing
  is authoritative. Added one-based chapter subset selection with `--chapters` and
  ElevenLabs account voice discovery with `--list-voices`.
- Brought the browser audiobook workflow to CLI parity: ElevenLabs now offers
  `Auto (recommended)` model selection and a server-side voice-list proxy at
  `GET /api/audio/voices`; pre-launch estimates from
  `POST /api/audiobook/estimate` include cost and quota; progress is grouped by
  chapter; and completed `.m4b` files can be played in-page. An Advanced
  section exposes chapter pause, flat-file output, loudness normalization,
  seed, and language.
- Added optional OCR recovery for low-confidence PDF pages through
  OpenAI-compatible endpoints, including the SGLang-specific Unlimited-OCR
  dialect, retrying blocking HTTP client, `action=ocr` reporting, and a
  loopback-friendly endpoint doctor.
- Added an Unlimited-OCR deployment guide and helper script for serializing
  SGLang's custom no-repeat n-gram logit processor.
- Audiobook chapter extraction now recognizes canonical Toki Pona headings
  such as `lipu nanpa VI` and can recover chapter boundaries from legacy
  BookForge translations that used the old `KAPITELO` label.
- ElevenLabs audiobook requests now enforce each model's documented character
  limit consistently in the CLI, dashboard, server, and provider layer: 40,000
  for Flash/Turbo v2.5, 10,000 for Multilingual v2, and 5,000 for Eleven v3.
- ElevenLabs live audiobook runs now auto-select the first available compatible
  model in the preference order Eleven v3, Flash v2.5, Turbo v2.5, then
  Multilingual v2, with a warning and Multilingual v2 fallback if preflight
  fails. Explicit models still bypass preflight, and dry runs stay offline.
- ElevenLabs requests now omit `voice_settings` at the default speed, reject
  speed changes with Eleven v3, and list dashboard models in preference order
  while retaining Multilingual v2 as the dashboard default.

## v2.5.1 - 2026-07-16

- Fixed drag-and-drop uploads in the dashboard. The translation and audiobook
  "drop" zones looked droppable but only responded to clicks — dragging an
  EPUB onto them did nothing. They now handle drag-and-drop, validate the
  `.epub` extension, and highlight while a file is dragged over them.
- Fixed "Access is denied. (os error 5)" when starting a translation from the
  dashboard. The server and the runs it spawns persist state under a
  `.bookforge` directory resolved relative to the process working directory.
  Launched from the desktop shell (a Start Menu shortcut, an installer, or a
  URL/protocol handler), that directory is often read-only (for example
  `System32` or `Program Files`), so the first upload write failed. `bookforge
  serve` now relocates to a per-user data directory (`%LOCALAPPDATA%\BookForge`
  on Windows, `$XDG_DATA_HOME`/`$HOME` elsewhere) when the working directory
  is not writable, and leaves a writable working directory untouched.

## v2.5.0 - 2026-07-15

- Added audiobook generation: `bookforge audiobook <book.epub>` narrates an
  EPUB chapter by chapter through any OpenAI-compatible text-to-speech
  endpoint (OpenAI, or a local server such as kokoro-fastapi via
  `--base-url`). Deterministic Rust owns structure — chapter extraction that
  skips the OPF metadata and table of contents, sentence-boundary chunking
  under the provider character limit, atomic per-chunk writes, file-based
  resume keyed by content and synthesis settings, and a JSON manifest — while
  the provider only ever sees a text chunk and returns audio bytes. The hosted
  default is `gpt-4o-mini-tts`, with optional pronunciation/delivery
  instructions. Optional `--stitch`/`--m4b` join the parts with
  ffmpeg (with chapter markers when ffprobe is present), degrading gracefully
  when ffmpeg is absent. A deterministic mock provider backs `--dry-run` and
  the offline test suite. New `bookforge-audio` crate. See
  [docs/audiobooks.md](docs/audiobooks.md).
- Added native Gemini and ElevenLabs audiobook providers. Gemini Generate
  Content TTS decodes its 24 kHz PCM response into WAV by default and supports
  prompted delivery guidance. ElevenLabs uses its voice-ID path, `xi-api-key`
  authentication, native `model_id` payload, and MP3/Opus/WAV/PCM formats.
- Added `bookforge audiobook --prune` to remove audio chunk files left over
  from earlier runs (a different voice, model, speed, format, or edited source
  text) that the current plan no longer uses. It never deletes the current
  run's chunks, the stitched per-chapter outputs, the assembled `.m4b`, or the
  manifest, and `--prune --dry-run` reports what would be removed without
  deleting anything.
- Added Toki Pona as a first-class translation target: selecting it
  automatically activates a tested minimalist-language translation contract,
  it is offered in the dashboard language list, and the repo ships an editable style sheet
  (`docs/styles/toki-pona.style.toml`) plus a run guide
  ([docs/toki-pona.md](docs/toki-pona.md)) covering model choice, name
  tokiponization, and why suspicious-mode QA is a poor fit for a ~120-word
  target language.
- Added matching audiobook workflows to the full-screen terminal UI and local
  browser dashboard. Audiobooks can be generated directly from any source
  EPUB; translation is optional.
- Hardened EPUB rebuilding so source-language chapter labels and nested NCX
  navigation remain intact, and made ordinary EPUB reading lossless by moving
  PDF-derived cleanup behind the explicit reflow command.
- Added a conservative Toki Pona profile with 200-token, single-item
  requests, marker-safe fallback, and validation that rejects suspect output
  instead of semantically rewriting it.
- Added durable audiobook operation manifests, real in-flight request
  telemetry, provider payload/signature validation, redirect-safe API-key
  handling, corrupt-cache recovery, and retry/backoff improvements.

## v2.4.1 - 2026-07-14

BookForge v2.4.1 is a security-gate maintenance release.

- Replaced the yanked transitive `spin 0.9.8` lockfile entry with the
  compatible, non-yanked `spin 0.9.9` release.
- Granted the RustSec workflow the minimal Checks API permission it needs to
  report audit results without turning dependency warnings into workflow
  failures.
- Added GitHub/Sigstore provenance attestations for release assets so users
  can verify that downloads were produced by BookForge's release workflow.
- Hardened the lifecycle release gate against child-process scheduling delays
  on loaded Linux CI runners.

## v2.4.0 - 2026-07-13

BookForge v2.4.0 closes the local review loop and makes safe runtime tuning
genuinely live while strengthening the release gates around both changes.

- Added revisioned, atomic live job reconfiguration through the CLI and the
  dashboard. Cache-safe concurrency, request-budget, retry, adaptive sizing,
  QA, double-check, and validation settings now apply at explicit request,
  batch, or finalize-stage boundaries without changing in-flight requests or
  retranslating completed segments.
- Added worker leases and lease-aware dashboard controls: Resume signals a
  live worker or safely launches one replacement for a stopped, crashed, or
  dead-paused job, with concurrent launch attempts deduplicated.
- Added durable, auditable human corrections and flags to the CLI and Review
  dashboard. Corrected segments are frozen against model/QA/cache overwrites,
  guided retries persist across resume, and retry guidance now uses an inline
  editor with explicit Stop/Resume workflow.
- Added Windows workspace CI, Dependabot coverage, RustSec auditing, and Rust
  CodeQL analysis; the new workflows have been exercised on the v2.4 draft PR.
- Added escalation-first handling for truncated batch responses and prominent
  systemic-truncation alerts across CLI, watch, and dashboard surfaces.
- Fixed resume override ordering, adaptive batch override propagation, stale
  override cleanup, stop/resume lifecycle timing races (including scheduler-
  delayed CI child startup), and dashboard wizard API-key retention.
- Bumped the batch translate prompts (plain, marker-safe, run-preserving, and
  their compact variants) from v2 to v3 to teach models about a per-item
  `retry_guidance` field; the batch prompt cache tag moved from `batch_v2`
  to `batch_v3` so translations cached under the old prompt text are not
  reused.
- Split the largest dashboard, batch, store, PDF-conversion, and translate
  modules behind behavior-preserving seams while retaining the embedded
  single-binary dashboard and existing public APIs.
- Added an explicit pre-v2.4 database migration regression proving existing
  translations and blocks survive the new human-correction audit columns.
- Exercised the generated installers on native x86_64/aarch64 macOS and Linux
  plus Windows MSVC, and completed a selected DeepSeek pause, live-reconfigure,
  correction, guided-retry, replacement-worker, persistence, and output-
  validation acceptance run.

## v2.3.0 - 2026-07-05

BookForge v2.3.0 added source-EPUB reflow and cooperative job controls.

- Added `bookforge reflow`, including the opt-in `--aggressive` level, while
  preserving the rule that source EPUBs are never silently rewritten during
  translation.
- Added pause, resume, and stop controls to the engine, CLI, terminal watcher,
  and browser dashboard, with completed segments checkpointed before parking.
- Made finalize-stage QA and double-check requests honor pause/stop controls;
  stopped jobs remain resumable without retranslating completed segments.
- Hardened reflow boundaries around letterless paragraphs, inline whitespace,
  dehyphenation, and class-based merge guards.

## v2.2.0 - 2026-07-04

BookForge v2.2.0 ships the v1.7 roadmap milestone: bilingual output.
A new `--mode` flag produces bilingual EPUBs with the translation
appended after the original instead of replacing it — for language
learners, bilingual readers, and verification reading.

- `--mode replace|append-text|append-block` (default `replace`,
  unchanged behavior). `append-block` adds a sibling
  `<p class="bookforge-translation" lang="…">` after each source block;
  `append-text` adds one inline span at the end of each block's content,
  separated by `--bilingual-separator` (default " / ").
- Per-element append policy keeps output EPUB-valid: nested paragraphs
  inside list items, table cells, and captions; heading translations as
  styled paragraphs; code/pre untouched; block markup inside translation
  wrappers is flattened.
- Bundled stylesheet (`--bilingual-style minimal|prominent|inline-only`)
  or custom `--bilingual-css`; CJK targets skip italics; RTL targets
  (ar/he/fa) get `dir="rtl"`; unmappable language names fall back to
  the `und` language tag.
- The target language is recorded as a secondary `<dc:language>`; the
  table of contents stays source-language in append modes.
- Bilingual mode is a pure reassembly concern: same prompts, same
  single-target translation contract, and the segment cache is shared
  across modes — switching modes reuses every cached translation.
- Resume/retry remember the mode; pre-v2.2 jobs resume unchanged.

Validation: full workspace suite (476+ tests), mock-provider end-to-end
in both append modes on a real converted book with structural validation
and manual inspection of the output XHTML.

## v2.1.0 - 2026-07-03

BookForge v2.1.0 ships the v1.6 roadmap milestone: PDF ingestion hardening.
Scientific papers and unorthodox-layout books (landscape art books, zine
formats) now convert to translation-ready EPUBs with figures, tables, and
equations preserved as correctly-cropped images.

- Figure/table/equation regions are detected and preserved as page crops,
  with crop coordinates correctly scaled between pdftohtml XML units and the
  render DPI (pdftohtml zoom is now pinned explicitly).
- Extracted raster sub-images cluster into one composite figure per diagram;
  decorative/repeated rasters are filtered and reported instead of emitted.
- Media regions are mutually exclusive (figures over tables over equations),
  detectors skip fragments inside image regions, and vector-figure/table
  regions clamp to their column on two-column pages — prose is never absorbed
  into an image region.
- pdfimages mask/stencil rows no longer shift page attribution; extracted
  images pair with layout regions by dimensions rather than position.
- pdfimages/pdftoppm are optional: without them conversion degrades to
  text-only with a warning instead of failing (`doctor` lists them as
  recommended).
- Low-confidence pages fall back per `--low-confidence` (linearize/preserve);
  coverage reporting credits media-preserved characters separately so
  preserved figures never read as text loss.
- Layout audit warnings itemize every text fragment absorbed into a media
  crop and flag paragraph joins around media blocks for review.
- Shared math-symbol classification moved to `bookforge-core`, used by both
  PDF equation detection and EPUB inline-math protection.

Validated end-to-end with real poppler against a two-column scientific paper
(arXiv 1810.04805) and two unorthodox-layout books (a 213-page landscape
InDesign art book at 99.3% text coverage and a small-format zine at 100%),
including full EN→IT translation runs on the converted output.

## v2.0.3 - 2026-07-02

BookForge v2.0.3 hardens the local browser dashboard, fixes inline-marker
spacing in translated EPUBs, and cleans up release quality gates for the v2
line.

- Dashboard requests now validate the `Host` header against the loopback host
  and bound port, closing DNS-rebinding access to the unauthenticated local UI.
- Browser-launched `openai-compatible` runs now require an `https://` base URL,
  CSRF token comparison no longer uses direct string equality, and detached
  translation launches get a short early-exit check before the dashboard reports
  success.
- The dashboard library, wizard, and progress grids now adapt to narrow windows,
  including a mobile breakpoint that stacks the wizard rail above the panel.
- EPUB extraction now keeps whitespace-only text nodes between adjacent inline
  elements as their own marker-boundary runs, and EPUB rebuild re-inserts a
  deterministic space when a model strips whitespace at an originally spaced
  inline boundary.
- CLI help/error printing now treats broken pipes as clean exits, including
  minimal builds that print help when run without the dashboard feature.
- Established long-argument helper APIs now carry targeted clippy allows so
  the exact workspace clippy gate is quiet.
- `docs/ROADMAP.md` now marks v2.0 as shipped and points readers to current
  docs for live behavior.

Validation:

- `cargo check -p bookforge-cli --all-features`
- `cargo test -p bookforge-cli`
- `cargo test -p bookforge-epub`
- `cargo check --workspace --all-features`
- `cargo test --workspace`
- `cargo clippy --workspace --all-features`
- `cargo fmt --check`
- `git diff --check`
- `cargo run -p bookforge-cli --features serve -- serve --bind 127.0.0.1:0`

## v2.0.2 - 2026-07-02

BookForge v2.0.2 corrects the non-technical install commands so they point to
the installer asset names produced by the release workflow.

- macOS/Linux documentation now downloads `bookforge-cli-installer.sh`.
- Windows documentation now downloads `bookforge-cli-installer.ps1`.

Validation:

- `cargo metadata --no-deps --format-version 1`
- `cargo fmt --all --check`
- `git diff --check`

## v2.0.1 - 2026-07-02

BookForge v2.0.1 is a usability patch for the new local browser workflow.
It makes the release binary friendlier for non-technical users who do not have
Rust or Cargo installed.

- Running `bookforge` with no subcommand now opens the local browser dashboard
  in default release builds.
- The README install guide now leads with prebuilt installers and plain
  `bookforge` startup instructions instead of Cargo-oriented setup.
- Minimal `--no-default-features` builds still omit the dashboard and print CLI
  help when run without a subcommand.

Validation:

- `cargo fmt --all --check`
- `git diff --check`
- `cargo test -p bookforge-cli --features serve`
- `cargo test -p bookforge-cli --no-default-features`
- `cargo clippy --workspace --all-targets --all-features -- -A clippy::too_many_arguments -D warnings`
- `cargo run -p bookforge-cli --features serve -- --help`

## v1.8.5 - 2026-06-29

BookForge v1.8.5 is a hardening release for translation reliability,
validation accuracy, EPUB rebuild coverage, checkpoint reporting, and PDF
conversion safety.

- LLM batch translation now caps transient retries, preserves document block
  order during finalization, rejects unknown or duplicate run IDs, and keeps
  provider-level failures out of item repair.
- QA and double-check passes now preserve non-corrective warnings, report
  provider-omitted audit items, and use the QA batch prompt with the configured
  batch token budget.
- EPUB ingestion/rebuild now handles non-spine EPUB3 navigation documents,
  start/end OPF manifest items, normalized/percent-decoded OPF hrefs, and
  target-language `dc:language` updates.
- EPUB validation now performs marker and protected-span checks once per
  translated block instead of duplicating them for every XML file.
- CLI lifecycle handling now fails unsupported providers correctly, writes
  failed reports after strict validation failures, emits checkpoint progress
  after persistence, counts all terminal segment states, and keeps queued jobs
  in `needs_review`.
- Style/entity global upserts and scoped clear commands now handle NULL/global
  scopes correctly.
- PDF conversion now obtains the `pdftotext` baseline before writing the EPUB,
  avoiding orphan output files when baseline extraction fails.

Validation:

- `cargo test --workspace`
- `cargo fmt --check`
- `git diff --check`
- `cargo clippy --workspace --all-targets --all-features`

## v1.8.1 - 2026-06-22

BookForge v1.8.1 hardens translation-response validation after full-book
DeepSeek testing exposed malformed markers and untranslated prose that could
otherwise reach a checkpoint and be preserved by the EPUB writer.

### Fixes

- Validate each run-preserving batch item after its runs are joined, rejecting
  malformed, missing, duplicated, or unknown inline markers before
  checkpointing.
- Use block-local markers throughout batch construction and double-checking
  instead of requiring markers that belong to sibling blocks.
- Reject long unchanged or nearly unchanged source-language prose in normal
  batch, turbo, and non-batch translation paths, while exempting
  notes/bibliography-style sections and same-language/mock runs.
- Include cached translations in double-check audits and match source blocks
  by stable block ID instead of array position.
- Route deterministic untranslated-copy findings directly to correction, use
  smaller correction batches, and reject malformed-marker or unchanged
  corrections.

### Validation

- Full locked workspace tests, formatting, clippy, and release build.
- Package contents verified for all six crates; the `bookforge-core` package
  also completed registry-resolution and compile verification.
- EPUBCheck 5.3.0 and BookForge validation of both full EPUB fixtures.
- Structural and text-coverage verification of the available PDF fixture.

## v1.8.0 - 2026-06-20

BookForge v1.8 adds the structural-credibility layer planned in ROADMAP
section 8.

### Highlights

- Added EPUBCheck-backed `validate` reports with structured messages,
  graceful unavailable-tool handling, and strict warning mode.
- Added `translate --validate-output [--strict-epubcheck]`.
- Added a pinned nine-book Standard Ebooks corpus, fetch/smoke tooling,
  pull-request coverage, and nightly/manual full-corpus CI.
- Added `local-ollama` and `local-llamacpp` presets plus `/models`
  health checks.
- Moved provider/model prices to bundled JSON with `--pricing` and
  `BOOKFORGE_PRICING_PATH` overrides.
- Kept the compile-time pricing copy inside the CLI crate so crates.io
  packages contain the same bundled catalog as workspace builds.
- Rewrote the README around the deterministic structure boundary and
  documented corpus and local-model workflows.
- Fixed navigation-list translation so labels stay inside EPUB nav links.
- Made PDF-converted EPUBs EPUB 3 conforming with a nav document and
  `dcterms:modified` metadata.
- Accounted for per-item JSON overhead in batch output budgets and enabled
  extended DeepSeek output budgets, reducing avoidable truncation/splitting.
- Disabled DeepSeek thinking mode in translation presets to avoid spending
  output budget and latency on hidden reasoning.
- Stopped provider doctor output from revealing partial API-key characters.
- Staged EPUB rebuilds beside the destination and swapped them into place only
  after ZIP finalization, including safe in-place source replacement.
- Added balanced/mis-nested marker validation before checkpointing so a job
  cannot report success while the writer silently preserves source blocks.

## v1.7.0 - 2026-06-20

BookForge v1.7.0 aligns the workspace packages, CLI version, and GitHub
release metadata on the current application version. It also publishes
the latest roadmap, repository ignore rules, and project handoff notes.

The executable feature set remains the extraction, scheduling, and
initial poppler-based PDF-to-EPUB conversion work already present on
`main`; bilingual output remains planned and is not claimed by this
release.

### Validation

- `cargo fmt --all --check`
- `RUSTFLAGS="-D warnings" cargo test --workspace --locked`
- `RUSTFLAGS="-D warnings" cargo clippy --all-targets --all-features -- -A clippy::too_many_arguments -D warnings`
- `RUSTFLAGS="-D warnings" cargo build --release --locked`

## v1.5.0 - 2026-06-13

BookForge v1.5 is the extraction and scheduling hardening release. It
focuses on making EPUB translation safer before spending real provider
tokens. The GitHub `main` release base also includes the first committed
PDF ingestion slice: poppler-based PDF-to-EPUB conversion P0/P1.

### Highlights

- Added text-coverage reporting to `inspect`, including per-file
  low-coverage diagnostics for visible text that would not be translated.
- Captured more real EPUB text shapes: bare text in common containers,
  OPF titles, NCX TOC labels, XHTML head titles, named HTML entities,
  nested same-name blocks, and text outside the original block whitelist.
- Kept `pre` and `code` blocks out of translation so source whitespace is
  preserved byte-for-byte.
- Replaced long inline marker tags with short per-block markers and moved
  translation prompts to the v2 prompt contract.
- Changed missing protected spans from silent append-repair into explicit
  validation failures that fall back to source text and `needs_review`.
- Made sliding context best-effort by default to avoid serializing or
  deadlocking long runs; `--context-strict` restores the old completion
  fence when needed.
- Shared the checkpointed run engine between `translate` and `resume`,
  with expanded lifecycle tests using synthetic EPUB fixtures.
- Made `v1-fast` the default translation profile.
- Added `bookforge convert` for initial poppler-based PDF text
  extraction and synthetic EPUB assembly.

### Validation

- `cargo fmt --all --check`
- `RUSTFLAGS="-D warnings" cargo test --workspace --locked`
- `RUSTFLAGS="-D warnings" cargo clippy --all-targets --all-features -- -A clippy::too_many_arguments -D warnings`
- `RUSTFLAGS="-D warnings" cargo build --release --locked`

The local Rust 1.88.0 MSRV check and crates.io packaging verification
were not run in this environment because external download approval was
blocked earlier.

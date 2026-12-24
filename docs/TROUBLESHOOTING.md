# Troubleshooting BookForge

> **Version note:** this document describes v3.0.0. The dashboard token-auth
> behavior in the "dashboard does not open" section is new in v3.0.0; v2.x
> dashboards are unauthenticated.

Start with these three checks:

```bash
bookforge --version
bookforge doctor --storage
bookforge status <job-id>
```

Then use the section that matches the failure. Error reports should include the
BookForge version, operating system, provider and model, the command with all
secrets removed, and a redacted validation or QA report.

## `bookforge` is not found

Close and reopen the terminal after using a prebuilt installer so its `PATH`
refreshes. Confirm the binary from a new terminal:

```bash
bookforge --version
```

When running from a source checkout, use:

```bash
cargo run -p bookforge-cli -- --version
```

Building from source requires Rust 1.89 or newer. The prebuilt installers do
not require Rust, Cargo, Git, Python, or Node.

## The dashboard does not open

Start it explicitly and open the printed address yourself:

```bash
bookforge serve --open
```

The default address is `http://127.0.0.1:8765`. BookForge intentionally
accepts only a loopback bind, and the dashboard requires authentication by
default: the console prints a one-time bootstrap URL (`?token=…`, valid for
five minutes), which the browser exchanges once for an `HttpOnly`,
`SameSite=Strict` `bookforge_session` cookie (see the dashboard notes in
[CLI_REFERENCE.md](CLI_REFERENCE.md#local-browser-dashboard)). Open that printed
URL rather than typing a bare address — with `--no-auth` any local process could
reach remembered provider keys. Do not expose the port through a public
interface or reverse proxy in either mode.

If the URL from an older terminal or shell history stopped working, restart
`bookforge serve` and use the freshly printed bootstrap link: each server
process generates its own session token.

If port 8765 is occupied, choose another loopback port:

```bash
bookforge serve --bind 127.0.0.1:8877 --open
```

## A job is missing

BookForge opens `.bookforge/jobs.sqlite` relative to the current working
directory. Return to the directory where the job was created and retry:

```bash
bookforge status <job-id>
```

The dashboard follows the same rule. Starting it from another folder displays
that folder's independent job library — with one exception: when the dashboard's
working directory is not writable, `serve` relocates to a per-user data
directory and says so on its console
(`working directory was not writable; storing data in …`). Dashboard jobs then
live under the printed directory and stay invisible to CLI commands run from
the original folder; run them from there instead. There is no global store-path
override today.

Do not move only `jobs.sqlite`: run directories contain event logs, snapshots,
review artifacts, and control files referenced by the database. Move or back
up the entire `.bookforge/` directory together.

## The API key is missing or rejected

The browser dashboard accepts a key for the life of that server process and
does not write it to disk. CLI commands read keys from environment variables.

Bash or zsh:

```bash
export DEEPSEEK_API_KEY="..."
export OPENROUTER_API_KEY="..."
export ANTHROPIC_API_KEY="..."
export GEMINI_API_KEY="..."
export OPENAI_API_KEY="..."
```

PowerShell:

```powershell
$env:DEEPSEEK_API_KEY = "..."
$env:OPENROUTER_API_KEY = "..."
$env:ANTHROPIC_API_KEY = "..."
$env:GEMINI_API_KEY = "..."
$env:OPENAI_API_KEY = "..."
```

Check the exact provider and model before translating:

```bash
bookforge doctor --provider openrouter --model google/gemini-2.5-flash-lite
bookforge doctor --provider anthropic --model claude-sonnet-4-5
bookforge doctor --provider gemini --model gemini-2.5-flash
```

For a custom OpenAI-compatible endpoint, make the key variable explicit with
`--api-key-env`, and check that `--base-url` includes the provider's `/v1` base
when required. See [PROVIDERS.md](PROVIDERS.md).

## A translation appears stuck

First inspect persisted state rather than restarting blindly:

```bash
bookforge status <job-id>
bookforge tail <job-id> --last 60
bookforge watch <job-id>
```

An in-flight provider request can take up to the configured timeout. Rate-limit
backoff and response validation retries also make a segment take longer without
losing earlier checkpoints.

If the worker is no longer running, `resume` starts a replacement and reuses
completed work:

```bash
bookforge resume <job-id>
```

If the job is paused and its original worker is still alive, normal `resume`
wakes it. Use `resume --force` only when you know that paused process is gone;
two live workers can duplicate provider requests.

## Pause or stop is not immediate

Both controls are cooperative. BookForge finishes or safely abandons the
current request, checkpoint, or finalize-stage boundary before changing state.
This protects the EPUB and job database from partial writes.

Use `status` or `tail` to confirm the resulting state:

```bash
bookforge pause <job-id>
bookforge status <job-id>
```

## Reconfiguration is rejected

Only settings that preserve checkpoint and cache compatibility can change on
an existing job. Concurrency, batch budgets, provider attempts, adaptive
sizing, QA, double-check, and output validation are mutable.

Provider, model, languages, prompt/profile, segmentation, context, glossary,
style, and entity guidance are immutable for that job. Start a new translation
when one of those needs to change. Also check that the job is running, paused,
or stopped and still has remaining work.

## Segments are `failed` or `needs_review`

`failed` usually means provider attempts were exhausted. `needs_review` means
BookForge preserved safety by refusing to accept suspect output, or that a
human flag requested review.

Generate the side-by-side report before retrying everything:

```bash
bookforge review <job-id> --open
```

Then choose a scope and resume:

```bash
bookforge retry <job-id> --only failed
bookforge retry <job-id> --only needs-review
bookforge resume <job-id>
```

`retry` only marks segments `retry_pending`; `resume` performs the requests.
For a known correct translation, use `bookforge correct` instead of spending
another provider request. See [CLI_REFERENCE.md](CLI_REFERENCE.md#review-flag-and-correct).

When the finding is deterministic, read the exact message before retrying:

- `translation is unchanged...` and `translation retains N%...` are both
  source-copy checks. The latter may appear as `other` in
  `replay_validation`; it is not the Toki Pona target-language gate.
- Number protection compares numeric value across comma/point decimals,
  comma/point/space grouping, numeric date reordering, and translated word
  suffixes. Thus `1,000.50` to `1.000,50`, `4th` to `4º`, and `December 8` to
  `8 dicembre` are valid. A different digit value is still a defect.
- A missing small number is a hard error in a list marker or recognized month
  context and a warning otherwise. Inspect OCR-derived source text before
  retrying: malformed scans remain the dominant source of protected-number and
  math false positives in the measured corpus.

## Batch responses come back incomplete, as invalid JSON, or untranslated

`batch_incomplete_response_split` and `batch_invalid_response_split` warnings
in `events.jsonl` mean a provider response left items out or could not be
parsed. BookForge splits the batch and sends the halves again, so these cost
extra requests rather than translations. Items the response returned but
validation rejected, such as a paragraph left in the source language, go to
a repair request instead. The events keep only the parser's error, such as
`expected , or } at line 1 column 3684`, or a count, not the response.

To see the responses themselves, point `BOOKFORGE_DEBUG_BATCH_RESPONSE_DIR`
at a directory before the run:

```bash
BOOKFORGE_DEBUG_BATCH_RESPONSE_DIR=./failed-responses bookforge translate book.epub --target it
```

Each batch response that failed to parse or had items rejected is written
there as one JSON file holding the error, each rejected item's error, the
requested items, the prompt that was sent and the provider's content
verbatim, so the request can be replayed. Nothing is written while the
variable is unset, and the content is never logged. The files contain book
text: keep them local.

## Validation cannot find EPUBCheck

BookForge's built-in structural validation still runs. Missing EPUBCheck is
reported as `status: unavailable` and is non-fatal unless your own workflow
requires it.

Set `BOOKFORGE_EPUBCHECK` to one of:

- the EPUBCheck executable;
- the directory containing the executable; or
- an `epubcheck.jar` file.

Run validation again and inspect the JSON report:

```bash
bookforge validate output.epub --report output.validation.json
```

`--strict-epubcheck` turns EPUBCheck warnings into validation failures; omit it
when warnings are acceptable.

## EPUB inspection reports low text coverage

Do not start a paid translation until you understand the missing coverage.
`inspect` lists files whose visible text sits outside supported translatable
blocks. That text would otherwise remain in the source language.

If the EPUB came from a PDF or contains broken paragraph boundaries, preview an
explicit reflow:

```bash
bookforge reflow source.epub --output source.reflowed.epub --dry-run
```

Review the report before running without `--dry-run`. Reflow repairs flow; it
does not make arbitrary page layouts or image-only text translatable.

## PDF conversion cannot find Poppler

Check the dependency:

```bash
bookforge doctor --pdf
```

Install Poppler command-line tools and put their binary directory on `PATH`, or
set `POPPLER_PATH` to that directory. On Windows, use a Poppler for Windows
release and point `POPPLER_PATH` at its `bin` directory.

Conversion can degrade when optional render/extraction tools are missing, so
read both `doctor --pdf` and the generated conversion report before
translating. Image-heavy, scanned, or unusual-layout PDFs may need OCR or manual
review even when conversion succeeds.

## Audiobook stitching or M4B assembly fails

Synthesis chunks are checkpointed independently, so a stitching failure does
not require you to pay for synthesis again. Install `ffmpeg` for `--stitch` and
both `ffmpeg` and `ffprobe` for chapterized `--m4b`, then rerun the same command.

Use a dry run to verify provider, voice, format, chapter count, and chunk plan:

```bash
bookforge audiobook book.epub --provider mock --dry-run
```

See [audiobooks.md](audiobooks.md) for provider-specific formats and limits.

## Cost estimates are unavailable or stale

Pricing comes from the bundled `crates/bookforge-core/pricing/providers.json`.
A custom or newly
released model may not have a known price even though translation works.
Override the catalog per command or environment:

```bash
bookforge estimate book.epub --target Italian --pricing custom-pricing.json
```

Set `BOOKFORGE_PRICING_PATH` to use the same custom catalog across commands.
Treat estimates as planning values; provider billing is authoritative.

## What is safe to share

Do not publish `.bookforge/`, generated review artifacts, or a
`BOOKFORGE_DEBUG_BATCH_RESPONSE_DIR` capture directory. They can contain:

- the uploaded or snapshotted book;
- full source and translated text;
- provider/model settings and event logs;
- human review notes and corrections.

BookForge does not persist dashboard-pasted API keys, but redact commands,
screenshots, URLs, reports, and logs before attaching them to an issue. Never
include an API key or a copyrighted book in a public bug report.


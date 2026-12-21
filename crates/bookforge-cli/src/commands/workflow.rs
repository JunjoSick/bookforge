//! Shared workflow policy across CLI commands, TUI watch, and the web dashboard.
//!
//! Finding 32 extracted three policy layers here in dependency order while
//! preserving the existing IR and scheduler:
//! 1. **Read-only preflight**: validates saved jobs, snapshots, namespaces,
//!    inputs, segment plans, pending publications, and output path sets without
//!    mutating SQLite or the filesystem.
//! 2. **Job state transition table**: single exhaustive policy over
//!    [`bookforge_store::JobStatus`] for manual corrections, runtime
//!    reconfiguration, retry queueing, resume/override loading, control
//!    signaling, and terminal status determination.
//! 3. **Publication service**: single staging, rebuild, validation, reporting,
//!    draft-preservation, and 3-phase durable publication flow shared by
//!    `translate`, `resume`, and `correct`.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail};
use bookforge_core::{
    ResolvedRunSettings, RunConfigSnapshot, merge_scope_terms,
    segment::{
        BlockTranslation, Segment, SegmentStatus as CoreSegmentStatus, build_segments,
        compute_cache_namespace, compute_cache_namespace_v1,
    },
};
use bookforge_epub::{RebuildOptions, rebuild_epub_with_report, validate_translated_epub};
use bookforge_llm::{QaSegmentReview, SegmentTranslation};
use bookforge_store::{
    JobRecord, JobStatus, JobStore, JobSummary, PendingPublicationRecord, SaveManualCorrection,
    SegmentRecord, SegmentStatus as StoreSegmentStatus, StoredSegmentTranslation,
};

use crate::{
    performance::performance_summary_from_events,
    report::{ReportFiles, ReportInput, TranslationQaInput},
};

use super::{
    output::{
        DurablePublishOutcome, DurablePublishPlan, Publication, PublicationRecovery,
        PublishPrepare, ensure_distinct_paths,
    },
    resolve_job_input, validate,
};

// ===========================================================================
// 1. Read-only preflight
// ===========================================================================

/// Complete, verified snapshot of a saved job assembled without mutating
/// SQLite, creating directories, writing probe files, or altering control state.
pub(crate) struct SavedJobPreflight {
    pub job: JobRecord,
    pub snapshot: RunConfigSnapshot,
    #[allow(dead_code)]
    pub input_path: PathBuf,
    pub book: bookforge_core::ir::Book,
    pub segments: Vec<Segment>,
    pub pending_publication: Option<PendingPublicationRecord>,
}

/// Load a job's saved run configuration snapshot without mutating storage.
pub(crate) fn load_saved_snapshot(store: &JobStore, job_id: &str) -> Result<RunConfigSnapshot> {
    let Some(snapshot) = store.load_job_config_snapshot(job_id)? else {
        bail!(
            "job '{job_id}' does not have a run configuration snapshot; it cannot be resumed deterministically"
        );
    };
    Ok(snapshot)
}

/// Complete-but-compatible snapshot guard: deterministic reuse requires the
/// fields that define translation identity. Called before any status/control
/// mutation so an incomplete snapshot can never leave a half-mutated job.
pub(crate) fn validate_resume_snapshot(job_id: &str, snapshot: &RunConfigSnapshot) -> Result<()> {
    let mut missing = Vec::new();
    if snapshot.target_language.trim().is_empty() {
        missing.push("target language");
    }
    if snapshot.provider.trim().is_empty() {
        missing.push("provider");
    }
    if snapshot.model.trim().is_empty() {
        missing.push("model");
    }
    if snapshot.prompt_version.trim().is_empty() {
        missing.push("prompt version");
    }
    if snapshot.cache_namespace.trim().is_empty() {
        missing.push("cache namespace");
    }
    if !missing.is_empty() {
        bail!(
            "job '{job_id}' has an incomplete run configuration snapshot; missing: {}",
            missing.join(", ")
        );
    }
    Ok(())
}

/// Recompute the expected cache namespace for a saved job and verify that it
/// matches the snapshot stored when the job was created.
pub(crate) fn compatible_namespace(
    job_id: &str,
    snapshot: &RunConfigSnapshot,
    settings: &ResolvedRunSettings,
    fingerprint: &str,
) -> Result<String> {
    let prompt_version = snapshot.prompt_version.as_str();
    let cache_namespace = if snapshot.glossary_fingerprint.is_empty() {
        compute_cache_namespace_v1(
            settings.segmentation.max_segment_tokens,
            settings.segmentation.context_tokens,
            settings.profile.namespace_str(),
            settings.batch.enabled,
            prompt_version,
        )
    } else {
        compute_cache_namespace(
            settings.segmentation.max_segment_tokens,
            settings.segmentation.context_tokens,
            settings.profile.namespace_str(),
            settings.batch.enabled,
            prompt_version,
            fingerprint,
            if snapshot.style_rendered_block.is_empty() {
                ""
            } else {
                snapshot.style_fingerprint.as_str()
            },
            if snapshot.entities_rendered_block.is_empty() {
                ""
            } else {
                snapshot.entities_fingerprint.as_str()
            },
        )
    };
    if cache_namespace != snapshot.cache_namespace {
        bail!(
            "resume cache namespace mismatch for job '{job_id}': snapshot={}, recomputed={}. The segment rules or configuration changed. Finish on an isolated copy using the producing build ({}) or start a separate job from a verified original. Keep existing edits.",
            snapshot.cache_namespace,
            cache_namespace,
            snapshot
                .finalize
                .producer
                .as_deref()
                .unwrap_or("unknown legacy build")
        );
    }
    Ok(cache_namespace)
}

pub(crate) fn check_snapshot_namespace(job_id: &str, snapshot: &RunConfigSnapshot) -> Result<()> {
    let fingerprint = super::translate::glossary_fingerprint(
        snapshot.glossary_format,
        snapshot.glossary_budget_tokens,
        snapshot.prompt_extra.as_deref(),
        &merge_scope_terms(&snapshot.glossary_terms),
    );
    compatible_namespace(
        job_id,
        snapshot,
        &snapshot.settings.to_settings(),
        &fingerprint,
    )?;
    Ok(())
}

pub(crate) fn check_segment_plan(
    store: &JobStore,
    job_id: &str,
    segments: &[Segment],
) -> Result<()> {
    if !store.matches_segment_plan(job_id, segments)? {
        bail!(
            "job '{job_id}' has a different saved segment plan. Use a copy with the producing build or start a separate job from a verified original."
        );
    }
    Ok(())
}

/// Verify snapshot completeness, cache namespace compatibility, and stored
/// segment plan against an already-loaded segment list. Strictly read-only.
pub(crate) fn check_loaded_plan(
    store: &JobStore,
    job_id: &str,
    snapshot: &RunConfigSnapshot,
    segments: &[Segment],
) -> Result<()> {
    validate_resume_snapshot(job_id, snapshot)?;
    check_snapshot_namespace(job_id, snapshot)?;
    check_segment_plan(store, job_id, segments)
}

/// Verify a saved job's snapshot, input checksum, EPUB parse, cache namespace,
/// and stored segment plan without writing anything to disk or SQLite.
pub(crate) fn preflight_saved_job_readonly(
    store: &JobStore,
    job_id: &str,
) -> Result<SavedJobPreflight> {
    let job = store
        .get_job(job_id)?
        .ok_or_else(|| anyhow::anyhow!("job '{job_id}' was not found"))?;
    let snapshot = load_saved_snapshot(store, &job.id)?;
    let input_path = resolve_job_input(&job, &snapshot)?;
    let book = bookforge_epub::read_epub(&input_path)?;
    let segments = build_segments(&book, &snapshot.settings.to_settings().segmentation)?;
    check_loaded_plan(store, &job.id, &snapshot, &segments)?;
    let pending_publication = store.get_pending_publication(&job.id)?;
    Ok(SavedJobPreflight {
        job,
        snapshot,
        input_path,
        book,
        segments,
        pending_publication,
    })
}

/// Convenience wrapper for callers that already hold `job` and only need the
/// verified [`RunConfigSnapshot`]. Strictly read-only.
pub(crate) fn check_saved_plan(store: &JobStore, job: &JobRecord) -> Result<RunConfigSnapshot> {
    let snapshot = load_saved_snapshot(store, &job.id)?;
    let input = resolve_job_input(job, &snapshot)?;
    let book = bookforge_epub::read_epub(&input)?;
    let segments = build_segments(&book, &snapshot.settings.to_settings().segmentation)?;
    check_loaded_plan(store, &job.id, &snapshot, &segments)?;
    Ok(snapshot)
}

/// Read-only validation of an output write set: checks path aliasing against
/// sources, the SQLite database (and WAL/SHM/journal sidecars), and sibling
/// artifacts, and verifies that existing destinations are regular files rather
/// than directories or dangling symlinks. Performs zero filesystem writes.
pub(crate) fn check_write_set_readonly<'a>(
    sources: impl IntoIterator<Item = &'a Path>,
    db: &Path,
    output: &Path,
    log: Option<&Path>,
) -> Result<()> {
    let reports = crate::report::report_paths(output);
    let validation = validate::default_report_path(output);
    let mut writes = vec![
        ("output", output),
        ("JSON report", &reports.json),
        ("validation report", &validation),
        ("Markdown report", &reports.markdown),
    ];
    if let Some(log) = log {
        writes.push(("progress log", log));
    }
    let mut protected = vec![db.to_owned()];
    for suffix in ["-wal", "-shm", "-journal"] {
        let mut path = db.as_os_str().to_owned();
        path.push(suffix);
        protected.push(PathBuf::from(path));
    }
    for source in sources {
        for &(name, path) in &writes {
            ensure_distinct_paths(&format!("input/{name}"), source, path)?;
        }
        for database in &protected {
            ensure_distinct_paths("input/database", source, database)?;
        }
    }
    for (i, &(name, path)) in writes.iter().enumerate() {
        for database in &protected {
            ensure_distinct_paths(&format!("database/{name}"), database, path)?;
        }
        for &(other, previous) in &writes[..i] {
            ensure_distinct_paths(&format!("{other}/{name}"), previous, path)?;
        }
        if path.file_name().is_none() {
            bail!("invalid {name} path '{}'", path.display());
        }
        if path.try_exists()? {
            if !path.is_file() {
                bail!("{name} path '{}' is not a regular file", path.display());
            }
        } else if path.is_symlink() {
            bail!("{name} path '{}' is a dangling symlink", path.display());
        }
    }
    Ok(())
}

// ===========================================================================
// 2. Job state transition table
// ===========================================================================

/// High-level workflow actions governed by the shared job state machine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JobAction {
    /// Save a human correction for a segment (draft-only on stopped/interrupted/
    /// retry-pending runs; rebuild + publish on terminal runs).
    ManualCorrection,
    /// Edit mutable runtime settings (`reconfigure` CLI or dashboard endpoint).
    RuntimeReconfigure,
    /// Mark failed/needs-review/specific segments as `retry_pending`.
    QueueRetry,
    /// Send a Pause or Stop control signal to a live worker.
    ControlSignal,
}

/// Policy decision returned by [`evaluate_transition`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum TransitionDecision {
    /// Action is allowed with full normal semantics.
    Allow,
    /// Action is allowed in draft-only mode (persists durable state without
    /// publishing a partial EPUB or changing the job's lifecycle status).
    AllowDraftOnly,
    /// Action is refused in the job's current state with an operator-facing reason.
    Deny(String),
}

/// Exhaustive job state transition table.
///
/// Every entry point (CLI `correct`, `reconfigure`, `retry`, `resume`, TUI
/// `watch`, and dashboard `serve`) consults this table so a job in any given
/// [`JobStatus`] behaves identically regardless of how the user invokes it.
pub(crate) fn evaluate_transition(
    job_id: &str,
    status: &JobStatus,
    action: JobAction,
) -> TransitionDecision {
    match action {
        JobAction::ManualCorrection => match status {
            JobStatus::Running | JobStatus::Paused => TransitionDecision::Deny(format!(
                "job '{job_id}' is {status}; stop it before applying a manual correction"
            )),
            JobStatus::Stopped | JobStatus::Interrupted | JobStatus::RetryPending => {
                TransitionDecision::AllowDraftOnly
            }
            JobStatus::Succeeded | JobStatus::NeedsReview | JobStatus::Failed => {
                TransitionDecision::Allow
            }
            JobStatus::Unknown(other) => TransitionDecision::Deny(format!(
                "job '{job_id}' has unsupported status '{other}'; stop or repair it before applying a manual correction"
            )),
        },
        JobAction::RuntimeReconfigure => {
            if job_status_has_unfinished_pipeline_work(status) {
                TransitionDecision::Allow
            } else {
                TransitionDecision::Deny(format!(
                    "job '{job_id}' is '{status}'; runtime settings are editable only while running, paused, or stopped"
                ))
            }
        }
        JobAction::QueueRetry => match status {
            JobStatus::Running | JobStatus::Paused => TransitionDecision::Deny(format!(
                "job '{job_id}' is {status}; stop it before requesting a retry"
            )),
            JobStatus::Stopped
            | JobStatus::Interrupted
            | JobStatus::Succeeded
            | JobStatus::Failed
            | JobStatus::NeedsReview
            | JobStatus::RetryPending => TransitionDecision::Allow,
            JobStatus::Unknown(other) => TransitionDecision::Deny(format!(
                "job '{job_id}' has unsupported status '{other}'; cannot queue a retry"
            )),
        },
        JobAction::ControlSignal => {
            if job_status_is_terminal(status) {
                TransitionDecision::Deny(format!(
                    "job '{job_id}' already finished with status '{status}' and cannot be signaled"
                ))
            } else {
                TransitionDecision::Allow
            }
        }
    }
}

/// Enforce [`evaluate_transition`], returning `Err` on [`TransitionDecision::Deny`].
pub(crate) fn ensure_transition(
    job_id: &str,
    status: &JobStatus,
    action: JobAction,
) -> Result<TransitionDecision> {
    match evaluate_transition(job_id, status, action) {
        TransitionDecision::Deny(reason) => bail!("{reason}"),
        allowed => Ok(allowed),
    }
}

/// Statuses where the job may still have unfinished pipeline stages (translation,
/// QA, double-check, rebuild, validation, or reporting).
pub(crate) fn job_status_has_unfinished_pipeline_work(status: &JobStatus) -> bool {
    matches!(
        status,
        JobStatus::Running | JobStatus::Paused | JobStatus::Stopped
    )
}

/// Final completion outcomes that late Pause/Stop controls must never overwrite
/// (CLI-4).
pub(crate) fn job_status_is_terminal(status: &JobStatus) -> bool {
    matches!(
        status,
        JobStatus::Succeeded | JobStatus::NeedsReview | JobStatus::Failed
    )
}

/// Statuses from which a subsequent `resume` loads saved runtime overrides.
pub(crate) fn job_status_accepts_saved_overrides(status: &JobStatus) -> bool {
    matches!(
        status,
        JobStatus::Paused
            | JobStatus::Stopped
            | JobStatus::Interrupted
            | JobStatus::RetryPending
            | JobStatus::NeedsReview
            | JobStatus::Failed
    )
}

/// Statuses that a hard worker error should flip to `failed` so the job is not
/// stranded in limbo (CLI-5).
pub(crate) fn should_mark_failed_on_hard_error(status: &JobStatus) -> bool {
    matches!(status, JobStatus::Running)
        || matches!(status, JobStatus::Unknown(other) if other == "queued")
}

/// Statuses that a user cancellation (`Ctrl+C` / TUI quit) should flip to
/// `interrupted` while preserving an explicit `stopped` state (CLI-3).
pub(crate) fn should_mark_interrupted_on_cancel(status: &JobStatus) -> bool {
    matches!(
        status,
        JobStatus::Running | JobStatus::RetryPending | JobStatus::Interrupted
    ) || matches!(status, JobStatus::Unknown(other) if other == "queued")
}

/// Whether `resume` must transition the persisted job status back to `running`
/// before entering the worker loop.
pub(crate) fn should_mark_running_for_resume(status: &JobStatus, force: bool) -> bool {
    (*status == JobStatus::Paused && force) || *status == JobStatus::Stopped
}

/// Whether a job without a live worker has resumable work (either pending
/// segments or unfinished pipeline stages backed by a run snapshot).
#[cfg(any(test, feature = "serve"))]
pub(crate) fn can_resume_without_live_worker(
    status: &JobStatus,
    has_resumable_segments: bool,
    has_snapshot: bool,
) -> bool {
    has_resumable_segments || (job_status_has_unfinished_pipeline_work(status) && has_snapshot)
}

/// Whether launching a replacement worker without a live lease requires
/// `--force` (only for orphaned `paused` jobs whose worker is gone).
#[cfg(any(test, feature = "serve"))]
pub(crate) fn requires_forced_resume_when_not_live(status: &JobStatus, live: bool) -> bool {
    !live && *status == JobStatus::Paused
}

/// Authoritative final job status calculation shared by `translate` and `resume`.
///
/// The SQLite summary is authoritative: segments can hold a `failed` or
/// `needs_review` row without any stored translation blocks, so scanning only
/// in-memory translations would falsely mark a partial book `succeeded`.
pub(crate) fn compute_finished_job_status(
    store: &JobStore,
    job_id: &str,
    translations: &[SegmentTranslation],
    validation_failed: bool,
) -> Result<JobStatus> {
    if validation_failed {
        return Ok(JobStatus::Failed);
    }
    let Some(summary) = store.summary(job_id)? else {
        bail!("job '{job_id}' was not found");
    };
    let terminal_segments =
        summary.succeeded + summary.cached + summary.failed + summary.needs_review;
    if terminal_segments < summary.total_segments
        || summary.retry_pending > 0
        || summary.failed > 0
        || summary.needs_review > 0
        || translations.iter().any(|translation| {
            matches!(
                translation.status,
                CoreSegmentStatus::Failed | CoreSegmentStatus::NeedsReview
            )
        })
    {
        Ok(JobStatus::NeedsReview)
    } else {
        Ok(JobStatus::Succeeded)
    }
}

/// Authoritative final job status derived directly from updated segment records
/// (used by manual corrections prior to persisting the corrected row).
pub(crate) fn compute_status_from_segment_records(
    segment_records: &[SegmentRecord],
    validation_failed: bool,
) -> JobStatus {
    if validation_failed {
        return JobStatus::Failed;
    }
    let unresolved = segment_records
        .iter()
        .filter(|record| {
            !matches!(
                StoreSegmentStatus::from_db_text(&record.status),
                StoreSegmentStatus::Succeeded | StoreSegmentStatus::SkippedCached
            )
        })
        .count();
    if !segment_records.is_empty() && unresolved == 0 {
        JobStatus::Succeeded
    } else {
        JobStatus::NeedsReview
    }
}

// ===========================================================================
// 3. Unified publication service
// ===========================================================================

/// Post-rebuild validation strategy for [`publish_job`].
pub(crate) enum PublicationValidation {
    /// Skip post-rebuild validation.
    None,
    /// Run full BookForge + optional EPUBCheck validation (`translate` / `resume`).
    OutputValidator {
        strict_epubcheck: bool,
        print_stdout: bool,
        /// When `true` (`resume`), a validation failure preserves the staged
        /// directory, marks the job failed immediately, and returns an error.
        /// When `false` (`translate`), reports are still durably published
        /// (without the EPUB) under `JobStatus::Failed`, then the error is raised.
        preserve_draft_dir_on_failure: bool,
    },
    /// Run structural XML/marker validation on the rebuilt EPUB (`correct`).
    StructuralOnly,
}

/// How [`publish_job`] handles an incomplete rebuild when an output file
/// already exists on disk.
pub(crate) enum PublicationIncompletePolicy {
    /// Preserve the existing output and bail pointing at the staged draft
    /// (`translate`).
    PreserveExistingOrBail,
    /// Preserve the existing output, keep the staged draft + reports, and
    /// record the draft report paths in SQLite via `finalize_draft_publication`
    /// (`resume`).
    KeepDraftAndRecordReports,
    /// Always promote the rebuilt EPUB (`correct`).
    AlwaysPromote,
}

/// Entry-point-specific payload supplied to [`publish_job`].
pub(crate) enum PublicationMode<'a> {
    Translate {
        translations: &'a [SegmentTranslation],
        qa_reviews: &'a [QaSegmentReview],
    },
    Resume {
        translations: &'a [SegmentTranslation],
        qa_reviews: &'a [QaSegmentReview],
        snapshot: &'a mut RunConfigSnapshot,
    },
    ManualCorrection {
        correction: SaveManualCorrection<'a>,
        segment_ordinal: usize,
        has_reports: bool,
    },
}

/// Complete request handled by the shared publication service.
pub(crate) struct PublishRequest<'a> {
    pub store: &'a JobStore,
    pub job: &'a JobRecord,
    pub book: &'a bookforge_core::ir::Book,
    pub segments: &'a [Segment],
    pub block_translations: &'a [BlockTranslation],
    pub source_path: Option<&'a Path>,
    pub output_path: &'a Path,
    pub events_path: Option<&'a Path>,
    pub rebuild_options: &'a RebuildOptions,
    pub validation: PublicationValidation,
    pub incomplete_policy: PublicationIncompletePolicy,
    pub mode: PublicationMode<'a>,
}

/// Metadata returned when [`publish_job`] completes a durable or draft-preserving publication.
pub(crate) struct PublishedJob {
    #[allow(dead_code)]
    pub job: JobRecord,
    pub summary: JobSummary,
    pub artifact_path: PathBuf,
    pub reports: ReportFiles,
    #[allow(dead_code)]
    pub target_status: JobStatus,
    #[allow(dead_code)]
    pub preserved_previous_export: bool,
}

/// Result of [`publish_job`].
pub(crate) enum PublishOutcome {
    Published(Box<PublishedJob>),
    AbortedByControl,
}

/// Idempotently recover any interrupted 3-phase publication journal for `job_id`.
/// Callers must hold [`super::output::lock_job`] for `job_id`.
pub(crate) fn recover_pending_publication(
    store: &JobStore,
    job_id: &str,
) -> Result<PublicationRecovery> {
    super::output::recover_pending_publication(store, job_id)
}

/// Stage, rebuild, validate, report, and durably publish a job's artifacts.
///
/// Shared by `translate`, `resume`, and `correct` so rebuild coverage,
/// attempt-ledger summaries, report generation, draft preservation, and
/// 3-phase crash-safe publication live in one place.
pub(crate) fn publish_job(request: PublishRequest<'_>) -> Result<PublishOutcome> {
    let PublishRequest {
        store,
        job,
        book,
        segments,
        block_translations,
        source_path,
        output_path,
        events_path,
        rebuild_options,
        validation,
        incomplete_policy,
        mode,
    } = request;

    let mark_failed_on_error = !matches!(mode, PublicationMode::ManualCorrection { .. });
    let publication = Publication::new(output_path)?;
    let rebuild_coverage = match rebuild_epub_with_report(
        book,
        block_translations,
        &publication.staged,
        rebuild_options,
    ) {
        Ok(coverage) => coverage,
        Err(error) => {
            if mark_failed_on_error {
                store.mark_job_failed(&job.id).with_context(|| {
                    format!(
                        "EPUB rebuild failed ({error}); could not persist the failed job status"
                    )
                })?;
            }
            return Err(error.into());
        }
    };

    let mut validation_failure: Option<PathBuf> = None;
    match validation {
        PublicationValidation::None => {}
        PublicationValidation::OutputValidator {
            strict_epubcheck,
            print_stdout,
            preserve_draft_dir_on_failure,
        } => {
            let validation_path = validate::default_report_path(output_path);
            let outcome = publication.validate(strict_epubcheck, source_path)?;
            if print_stdout {
                if let Some(baseline) = &outcome.report.epubcheck.baseline {
                    if outcome.report.epubcheck.status == "pre_existing_errors" {
                        println!(
                            "Validation: 0 new EPUBCheck regressions ({} pre-existing error(s) in source EPUB)",
                            baseline.pre_existing_error_count
                        );
                    } else if baseline.new_error_count > 0 {
                        println!(
                            "Validation: {} new EPUBCheck regression(s) ({} pre-existing in source EPUB)",
                            baseline.new_error_count, baseline.pre_existing_error_count
                        );
                    }
                }
                println!("Validation report: {}", validation_path.display());
            }
            if outcome.failed {
                if preserve_draft_dir_on_failure {
                    store.mark_job_failed(&job.id)?;
                    let recovery = publication.keep_failed();
                    bail!(
                        "rebuilt EPUB failed validation. Inspect the draft and report in {}",
                        recovery.display()
                    );
                }
                validation_failure = Some(validation_path);
            }
        }
        PublicationValidation::StructuralOnly => {
            let result =
                validate_translated_epub(&publication.staged, segments, block_translations);
            if !result.xml_valid
                || result
                    .issues
                    .iter()
                    .any(|issue| issue.severity == bookforge_epub::ValidationSeverity::Error)
            {
                bail!(
                    "corrected EPUB failed structural validation; the correction was not saved and the \
                     existing output at {} is unchanged",
                    output_path.display()
                );
            }
        }
    }

    match mode {
        PublicationMode::Translate {
            translations,
            qa_reviews,
        } => publish_translate_or_resume(
            store,
            job,
            segments,
            translations,
            qa_reviews,
            output_path,
            events_path,
            publication,
            rebuild_coverage,
            validation_failure,
            incomplete_policy,
            "translate",
            None,
        ),
        PublicationMode::Resume {
            translations,
            qa_reviews,
            snapshot,
        } => publish_translate_or_resume(
            store,
            job,
            segments,
            translations,
            qa_reviews,
            output_path,
            events_path,
            publication,
            rebuild_coverage,
            validation_failure,
            incomplete_policy,
            "resume",
            Some(snapshot),
        ),
        PublicationMode::ManualCorrection {
            correction,
            segment_ordinal,
            has_reports,
        } => publish_manual_correction(
            store,
            job,
            segments,
            output_path,
            events_path,
            publication,
            rebuild_coverage,
            correction,
            segment_ordinal,
            has_reports,
        ),
    }
}

#[allow(clippy::too_many_arguments)]
fn publish_translate_or_resume(
    store: &JobStore,
    job: &JobRecord,
    segments: &[Segment],
    translations: &[SegmentTranslation],
    qa_reviews: &[QaSegmentReview],
    output_path: &Path,
    events_path: Option<&Path>,
    publication: Publication<'_>,
    rebuild_coverage: bookforge_epub::RebuildCoverageReport,
    validation_failure: Option<PathBuf>,
    incomplete_policy: PublicationIncompletePolicy,
    kind: &'static str,
    snapshot: Option<&mut RunConfigSnapshot>,
) -> Result<PublishOutcome> {
    let target_status =
        compute_finished_job_status(store, &job.id, translations, validation_failure.is_some())?;
    let segment_records = store.segment_records(&job.id)?;
    let current_job = store
        .get_job(&job.id)?
        .ok_or_else(|| anyhow::anyhow!("job '{}' was not found after {kind}", job.id))?;
    let mut summary = store
        .summary(&job.id)?
        .ok_or_else(|| anyhow::anyhow!("job '{}' was not found after {kind}", job.id))?;
    summary.status = target_status.as_db_text().to_owned();

    let qa_inputs = translations
        .iter()
        .map(|translation| {
            TranslationQaInput::new(
                translation.segment_id.0.clone(),
                matches!(
                    translation.status,
                    CoreSegmentStatus::Succeeded | CoreSegmentStatus::SkippedCached
                ),
                translation.joined_text(),
            )
        })
        .collect::<Vec<_>>();
    let corrected_segments = store
        .load_terminal_segment_translations(&job.id)?
        .iter()
        .filter(|translation| translation.human_corrected)
        .count();

    let has_unresolved = summary.failed > 0 || summary.needs_review > 0;
    let keep_draft_and_record = matches!(
        incomplete_policy,
        PublicationIncompletePolicy::KeepDraftAndRecordReports
    ) && has_unresolved
        && output_path.try_exists()?;
    let artifact_path = if keep_draft_and_record {
        publication.staged.clone()
    } else {
        output_path.to_path_buf()
    };

    let performance = events_path
        .or(current_job.events_path.as_deref())
        .and_then(|path| performance_summary_from_events(path).ok().flatten());
    crate::report::write_report_at(
        ReportInput {
            job: &current_job,
            summary: &summary,
            segments,
            segment_records: &segment_records,
            translations: &qa_inputs,
            qa_reviews,
            qa_findings: store.segment_qa_findings(&job.id)?,
            performance,
            attempt_ledger: Some(store.job_attempt_ledger_summary(&job.id)?),
            rebuild_coverage: Some(rebuild_coverage),
            output: &artifact_path,
            corrected_segments,
        },
        &publication.staged,
    )?;

    if keep_draft_and_record {
        let folder = publication.keep_failed();
        let report = crate::report::report_paths(&artifact_path);
        let (next_snapshot, config_json) = if let Some(existing) = snapshot.as_deref() {
            let mut updated = existing.clone();
            updated.report_json_path = Some(report.json.clone());
            updated.report_markdown_path = Some(report.markdown.clone());
            let json = serde_json::to_string(&updated)?;
            (Some(updated), Some(json))
        } else {
            (None, None)
        };
        if !store.finalize_draft_publication(
            &job.id,
            target_status.clone(),
            &report.json,
            &report.markdown,
            config_json.as_deref(),
        )? {
            let _ = std::fs::remove_dir_all(&folder);
            return Ok(PublishOutcome::AbortedByControl);
        }
        if let (Some(slot), Some(updated)) = (snapshot, next_snapshot) {
            *slot = updated;
        }
        eprintln!(
            "Previous export preserved. Draft and reports in {}",
            folder.display()
        );
        return Ok(PublishOutcome::Published(Box::new(PublishedJob {
            job: current_job,
            summary,
            artifact_path,
            reports: report,
            target_status,
            preserved_previous_export: true,
        })));
    }

    let (next_snapshot, updated_config_json) = if let Some(existing) = snapshot.as_deref() {
        let target_reports = crate::report::report_paths(output_path);
        let mut updated = existing.clone();
        updated.report_json_path = Some(target_reports.json);
        updated.report_markdown_path = Some(target_reports.markdown);
        let json = serde_json::to_string(&updated)?;
        (Some(updated), Some(json))
    } else {
        (None, None)
    };

    let preserve_existing_on_incomplete = match incomplete_policy {
        PublicationIncompletePolicy::PreserveExistingOrBail => {
            validation_failure.is_some() || has_unresolved
        }
        PublicationIncompletePolicy::KeepDraftAndRecordReports
        | PublicationIncompletePolicy::AlwaysPromote => false,
    };

    let reports = match publication.publish_durable(DurablePublishPlan {
        store,
        job_id: &job.id,
        prepare: PublishPrepare::TranslateOrResume {
            kind,
            reject_if_stopped_or_paused: true,
        },
        target_status: target_status.clone(),
        include_epub: validation_failure.is_none(),
        include_reports: true,
        preserve_existing_on_incomplete,
        updated_config_json,
    })? {
        DurablePublishOutcome::Published(reports) => {
            if let (Some(slot), Some(updated)) = (snapshot, next_snapshot) {
                *slot = updated;
            }
            reports
        }
        DurablePublishOutcome::AbortedByControl => return Ok(PublishOutcome::AbortedByControl),
    };

    if let Some(validation_path) = validation_failure {
        bail!(
            "rebuilt EPUB failed validation; see {}",
            validation_path.display()
        );
    }

    Ok(PublishOutcome::Published(Box::new(PublishedJob {
        job: current_job,
        summary,
        artifact_path,
        reports,
        target_status,
        preserved_previous_export: false,
    })))
}

#[allow(clippy::too_many_arguments)]
fn publish_manual_correction(
    store: &JobStore,
    job: &JobRecord,
    segments: &[Segment],
    output_path: &Path,
    events_path: Option<&Path>,
    publication: Publication<'_>,
    rebuild_coverage: bookforge_epub::RebuildCoverageReport,
    correction: SaveManualCorrection<'_>,
    segment_ordinal: usize,
    has_reports: bool,
) -> Result<PublishOutcome> {
    let segment_id = correction.segment_id;
    let mut segment_records = store.segment_records(&job.id)?;
    let mut previous_segment_status = None;
    for record in &mut segment_records {
        if record.id == segment_id {
            previous_segment_status = Some(StoreSegmentStatus::from_db_text(&record.status));
            record.status = StoreSegmentStatus::Succeeded.as_db_text().to_owned();
            record.error = None;
            break;
        }
    }
    let target_status = compute_status_from_segment_records(&segment_records, false);

    let mut summary = store
        .summary(&job.id)?
        .ok_or_else(|| anyhow::anyhow!("job '{}' was not found after correction", job.id))?;
    summary.status = target_status.as_db_text().to_owned();
    if let Some(previous) = previous_segment_status {
        match previous {
            StoreSegmentStatus::Succeeded => {
                summary.succeeded = summary.succeeded.saturating_sub(1);
            }
            StoreSegmentStatus::Failed => {
                summary.failed = summary.failed.saturating_sub(1);
            }
            StoreSegmentStatus::NeedsReview => {
                summary.needs_review = summary.needs_review.saturating_sub(1);
            }
            StoreSegmentStatus::RetryPending => {
                summary.retry_pending = summary.retry_pending.saturating_sub(1);
            }
            StoreSegmentStatus::SkippedCached => {
                summary.cached = summary.cached.saturating_sub(1);
            }
            StoreSegmentStatus::Queued | StoreSegmentStatus::Unknown(_) => {}
        }
        summary.succeeded += 1;
    }

    if has_reports {
        let mut stored_translations = store.load_terminal_segment_translations(&job.id)?;
        if let Some(existing) = stored_translations
            .iter_mut()
            .find(|item| item.segment_id == segment_id)
        {
            existing.status = StoreSegmentStatus::Succeeded.as_db_text().to_owned();
            existing.translated_text = correction.translated_text.to_owned();
            existing.human_corrected = true;
        } else {
            stored_translations.push(StoredSegmentTranslation {
                segment_id: segment_id.to_owned(),
                ordinal: segment_ordinal,
                status: StoreSegmentStatus::Succeeded.as_db_text().to_owned(),
                error: None,
                translated_text: correction.translated_text.to_owned(),
                blocks: correction.blocks.to_vec(),
                provider: "manual".to_owned(),
                model: "manual".to_owned(),
                human_corrected: true,
                corrected_at: None,
            });
        }
        let corrected_segments = stored_translations
            .iter()
            .filter(|translation| translation.human_corrected)
            .count();
        let qa_inputs = stored_translations
            .iter()
            .map(|translation| {
                TranslationQaInput::new(
                    translation.segment_id.clone(),
                    matches!(
                        StoreSegmentStatus::from_db_text(&translation.status),
                        StoreSegmentStatus::Succeeded | StoreSegmentStatus::SkippedCached
                    ),
                    translation.translated_text.clone(),
                )
            })
            .collect::<Vec<_>>();
        let qa_findings = store
            .segment_qa_findings(&job.id)?
            .into_iter()
            .filter(|finding| finding.segment_id != segment_id)
            .collect::<Vec<_>>();
        let performance = events_path
            .or(job.events_path.as_deref())
            .and_then(|path| performance_summary_from_events(path).ok().flatten());
        crate::report::write_report_at(
            ReportInput {
                job,
                summary: &summary,
                segments,
                segment_records: &segment_records,
                translations: &qa_inputs,
                qa_reviews: &[],
                qa_findings,
                performance,
                attempt_ledger: Some(store.job_attempt_ledger_summary(&job.id)?),
                rebuild_coverage: Some(rebuild_coverage),
                output: output_path,
                corrected_segments,
            },
            &publication.staged,
        )?;
    }

    let reports = match publication.publish_durable(DurablePublishPlan {
        store,
        job_id: &job.id,
        prepare: PublishPrepare::ManualCorrection(correction),
        target_status: target_status.clone(),
        include_epub: true,
        include_reports: has_reports,
        preserve_existing_on_incomplete: false,
        updated_config_json: None,
    })? {
        DurablePublishOutcome::Published(reports) => reports,
        DurablePublishOutcome::AbortedByControl => return Ok(PublishOutcome::AbortedByControl),
    };

    let updated_job = store.get_job(&job.id)?.unwrap_or_else(|| job.clone());

    Ok(PublishOutcome::Published(Box::new(PublishedJob {
        job: updated_job,
        summary,
        artifact_path: output_path.to_path_buf(),
        reports,
        target_status,
        preserved_previous_export: false,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use bookforge_core::{
        BilingualMode, BilingualStyle, FinalizeCheckpointSnapshot, GlossaryFormat,
        JobBudgetSnapshot, ResolvedRunSettingsSnapshot, TranslationProfile, config::ContextScope,
    };
    use bookforge_store::{CreateJob, SaveTranslation};
    use sha2::{Digest, Sha256};
    use std::{fs, io::Write};
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    fn write_test_epub(path: &Path) {
        let file = fs::File::create(path).expect("epub file should create");
        let mut zip = ZipWriter::new(file);
        zip.start_file(
            "mimetype",
            SimpleFileOptions::default().compression_method(CompressionMethod::Stored),
        )
        .unwrap();
        zip.write_all(b"application/epub+zip").unwrap();
        let stored = SimpleFileOptions::default().compression_method(CompressionMethod::Deflated);
        zip.start_file("META-INF/container.xml", stored).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/content.opf", stored).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:identifier id="uid">urn:uuid:workflow-test</dc:identifier>
    <dc:title>Workflow Test</dc:title>
    <dc:language>en</dc:language>
  </metadata>
  <manifest>
    <item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/>
    <item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/>
  </manifest>
  <spine>
    <itemref idref="ch1"/>
    <itemref idref="ch2"/>
  </spine>
</package>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/ch1.xhtml", stored).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Ch1</title></head><body><p>First chapter line.</p></body></html>"#,
        )
        .unwrap();
        zip.start_file("OEBPS/ch2.xhtml", stored).unwrap();
        zip.write_all(
            br#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Ch2</title></head><body><p>Second chapter line.</p></body></html>"#,
        )
        .unwrap();
        zip.finish().unwrap();
    }

    struct WorkflowFixture {
        _dir: tempfile::TempDir,
        db_path: PathBuf,
        input_path: PathBuf,
        output_path: PathBuf,
        store: JobStore,
        job_id: String,
        segments: Vec<Segment>,
        snapshot: RunConfigSnapshot,
    }

    impl WorkflowFixture {
        fn new() -> Self {
            let dir = tempfile::tempdir().expect("tempdir");
            let input_path = dir.path().join("input.epub");
            write_test_epub(&input_path);
            let output_path = dir.path().join("nested").join("output.epub");
            let db_path = dir.path().join("jobs.sqlite");
            let store = JobStore::open(&db_path).expect("store opens");
            let job = store
                .create_job(CreateJob {
                    input: &input_path,
                    output: &output_path,
                    source_lang: Some("English"),
                    target_lang: "Italian",
                    provider: "mock",
                    model: "mock-identity",
                    base_url: None,
                    api_key_env: None,
                    book_id: None,
                    series_id: None,
                })
                .expect("job creates");
            let book = bookforge_epub::read_epub(&input_path).expect("epub parses");
            let settings = TranslationProfile::Balanced.resolve();
            let segments = build_segments(&book, &settings.segmentation).expect("segments build");
            let namespace = compute_cache_namespace_v1(
                settings.segmentation.max_segment_tokens,
                settings.segmentation.context_tokens,
                settings.profile.namespace_str(),
                settings.batch.enabled,
                "v1",
            );
            store
                .insert_segments(
                    &job.id,
                    &segments,
                    "v1",
                    "mock",
                    "mock-identity",
                    &namespace,
                )
                .expect("segments insert");
            for segment in &segments {
                let blocks = segment
                    .source
                    .blocks
                    .iter()
                    .map(|block| BlockTranslation {
                        block_id: block.block_id.clone(),
                        text: format!("[IT] {}", block.text),
                    })
                    .collect::<Vec<_>>();
                let text = blocks
                    .iter()
                    .map(|b| b.text.as_str())
                    .collect::<Vec<_>>()
                    .join("\n\n");
                store
                    .save_translation(SaveTranslation {
                        job_id: &job.id,
                        segment_id: &segment.id.0,
                        translated_text: &text,
                        blocks: &blocks,
                        input_tokens: Some(12),
                        input_cached_tokens: Some(0),
                        output_tokens: Some(14),
                        tokens_estimated: false,
                        provider: "mock",
                        model: "mock-identity",
                        prompt_version: "v1",
                    })
                    .expect("translation saves");
            }
            let sha: String = Sha256::digest(fs::read(&input_path).unwrap())
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            let snapshot = RunConfigSnapshot {
                input_path: input_path.clone(),
                input_snapshot_path: Some(input_path.clone()),
                input_sha256: Some(sha),
                output_path: output_path.clone(),
                events_path: None,
                report_json_path: None,
                report_markdown_path: None,
                source_language: Some("English".to_string()),
                target_language: "Italian".to_string(),
                creator: None,
                provider: "mock".to_string(),
                model: "mock-identity".to_string(),
                base_url: None,
                api_key_env: None,
                profile: settings.profile,
                provider_preset: None,
                prompt_version: "v1".to_string(),
                cache_namespace: namespace,
                book_id: None,
                series_id: None,
                glossary_budget_tokens: 800,
                glossary_format: GlossaryFormat::Json,
                prompt_extra: None,
                glossary_fingerprint: String::new(),
                glossary_terms: Vec::new(),
                context_window: 0,
                context_budget_tokens: 1200,
                context_scope: ContextScope::Chapter,
                style_fingerprint: String::new(),
                style_rendered_block: String::new(),
                entities_fingerprint: String::new(),
                entities_rendered_block: String::new(),
                bilingual_mode: BilingualMode::Replace,
                bilingual_separator: " / ".to_string(),
                bilingual_style: BilingualStyle::Minimal,
                bilingual_css: None,
                fallback: None,
                finalize: FinalizeCheckpointSnapshot::default(),
                budget: JobBudgetSnapshot::default(),
                qa_mode: "off".to_string(),
                validate_output: false,
                settings: ResolvedRunSettingsSnapshot::from_settings(&settings),
            };
            store
                .update_job_config_snapshot(&job.id, &snapshot)
                .expect("snapshot writes");
            Self {
                _dir: dir,
                db_path,
                input_path,
                output_path,
                store,
                job_id: job.id,
                segments,
                snapshot,
            }
        }
    }

    #[test]
    fn transition_table_covers_every_known_and_unknown_status_deterministically() {
        for status in JobStatus::all_known() {
            let corr = evaluate_transition("job-1", status, JobAction::ManualCorrection);
            let reconf = evaluate_transition("job-1", status, JobAction::RuntimeReconfigure);
            let retry = evaluate_transition("job-1", status, JobAction::QueueRetry);
            let ctrl = evaluate_transition("job-1", status, JobAction::ControlSignal);
            match status {
                JobStatus::Running => {
                    assert!(matches!(corr, TransitionDecision::Deny(_)));
                    assert_eq!(reconf, TransitionDecision::Allow);
                    assert!(matches!(retry, TransitionDecision::Deny(_)));
                    assert_eq!(ctrl, TransitionDecision::Allow);
                    assert!(job_status_has_unfinished_pipeline_work(status));
                    assert!(!job_status_is_terminal(status));
                    assert!(!job_status_accepts_saved_overrides(status));
                    assert!(should_mark_failed_on_hard_error(status));
                    assert!(should_mark_interrupted_on_cancel(status));
                    assert!(!should_mark_running_for_resume(status, false));
                    assert!(!requires_forced_resume_when_not_live(status, false));
                }
                JobStatus::Paused => {
                    assert!(matches!(corr, TransitionDecision::Deny(_)));
                    assert_eq!(reconf, TransitionDecision::Allow);
                    assert!(matches!(retry, TransitionDecision::Deny(_)));
                    assert_eq!(ctrl, TransitionDecision::Allow);
                    assert!(job_status_has_unfinished_pipeline_work(status));
                    assert!(!job_status_is_terminal(status));
                    assert!(job_status_accepts_saved_overrides(status));
                    assert!(!should_mark_failed_on_hard_error(status));
                    assert!(!should_mark_interrupted_on_cancel(status));
                    assert!(!should_mark_running_for_resume(status, false));
                    assert!(should_mark_running_for_resume(status, true));
                    assert!(requires_forced_resume_when_not_live(status, false));
                    assert!(!requires_forced_resume_when_not_live(status, true));
                }
                JobStatus::Stopped => {
                    assert_eq!(corr, TransitionDecision::AllowDraftOnly);
                    assert_eq!(reconf, TransitionDecision::Allow);
                    assert_eq!(retry, TransitionDecision::Allow);
                    assert_eq!(ctrl, TransitionDecision::Allow);
                    assert!(job_status_has_unfinished_pipeline_work(status));
                    assert!(!job_status_is_terminal(status));
                    assert!(job_status_accepts_saved_overrides(status));
                    assert!(!should_mark_failed_on_hard_error(status));
                    assert!(!should_mark_interrupted_on_cancel(status));
                    assert!(should_mark_running_for_resume(status, false));
                    assert!(can_resume_without_live_worker(status, false, true));
                    assert!(!can_resume_without_live_worker(status, false, false));
                }
                JobStatus::Interrupted | JobStatus::RetryPending => {
                    assert_eq!(corr, TransitionDecision::AllowDraftOnly);
                    assert!(matches!(reconf, TransitionDecision::Deny(_)));
                    assert_eq!(retry, TransitionDecision::Allow);
                    assert_eq!(ctrl, TransitionDecision::Allow);
                    assert!(!job_status_has_unfinished_pipeline_work(status));
                    assert!(!job_status_is_terminal(status));
                    assert!(job_status_accepts_saved_overrides(status));
                    assert!(should_mark_interrupted_on_cancel(status));
                }
                JobStatus::Succeeded => {
                    assert_eq!(corr, TransitionDecision::Allow);
                    assert!(matches!(reconf, TransitionDecision::Deny(_)));
                    assert_eq!(retry, TransitionDecision::Allow);
                    assert!(matches!(ctrl, TransitionDecision::Deny(_)));
                    assert!(!job_status_has_unfinished_pipeline_work(status));
                    assert!(job_status_is_terminal(status));
                    assert!(!job_status_accepts_saved_overrides(status));
                    assert!(!can_resume_without_live_worker(status, false, true));
                    assert!(can_resume_without_live_worker(status, true, true));
                }
                JobStatus::NeedsReview | JobStatus::Failed => {
                    assert_eq!(corr, TransitionDecision::Allow);
                    assert!(matches!(reconf, TransitionDecision::Deny(_)));
                    assert_eq!(retry, TransitionDecision::Allow);
                    assert!(matches!(ctrl, TransitionDecision::Deny(_)));
                    assert!(!job_status_has_unfinished_pipeline_work(status));
                    assert!(job_status_is_terminal(status));
                    assert!(job_status_accepts_saved_overrides(status));
                }
                JobStatus::Unknown(_) => unreachable!("all_known only yields canonical variants"),
            }
        }

        let legacy_queued = JobStatus::Unknown("queued".to_owned());
        assert!(should_mark_failed_on_hard_error(&legacy_queued));
        assert!(should_mark_interrupted_on_cancel(&legacy_queued));
        assert!(matches!(
            evaluate_transition("job-1", &legacy_queued, JobAction::ManualCorrection),
            TransitionDecision::Deny(_)
        ));
        assert!(matches!(
            evaluate_transition("job-1", &legacy_queued, JobAction::QueueRetry),
            TransitionDecision::Deny(_)
        ));
    }

    #[test]
    fn readonly_preflight_verifies_plan_and_mutates_zero_files_or_rows() {
        let fixture = WorkflowFixture::new();
        fixture.store.mark_job_stopped(&fixture.job_id).unwrap();
        let before_job = fixture.store.get_job(&fixture.job_id).unwrap().unwrap();
        assert!(!fixture.output_path.parent().unwrap().exists());

        let readonly = JobStore::open_read_only(&fixture.db_path).expect("read-only open");
        let preflight = preflight_saved_job_readonly(&readonly, &fixture.job_id)
            .expect("read-only preflight succeeds");
        assert_eq!(preflight.job.id, fixture.job_id);
        assert_eq!(preflight.segments.len(), fixture.segments.len());
        assert!(preflight.pending_publication.is_none());

        check_write_set_readonly(
            [fixture.input_path.as_path()],
            &fixture.db_path,
            &fixture.output_path,
            None,
        )
        .expect("distinct output write set passes read-only check");
        assert!(
            !fixture.output_path.parent().unwrap().exists(),
            "read-only write-set check must not create missing output directories"
        );
        assert!(
            check_write_set_readonly(
                [fixture.input_path.as_path()],
                &fixture.db_path,
                &fixture.input_path,
                None,
            )
            .is_err(),
            "output aliasing input must fail read-only check"
        );
        assert!(
            check_write_set_readonly(
                [fixture.input_path.as_path()],
                &fixture.db_path,
                &fixture.db_path,
                None,
            )
            .is_err(),
            "output aliasing database must fail read-only check"
        );
        let after_job = fixture.store.get_job(&fixture.job_id).unwrap().unwrap();
        assert_eq!(before_job.status, after_job.status);
    }

    #[test]
    fn compute_finished_job_status_and_segment_records_agree_across_outcomes() {
        let fixture = WorkflowFixture::new();
        let records = fixture.store.segment_records(&fixture.job_id).unwrap();
        assert_eq!(
            compute_finished_job_status(&fixture.store, &fixture.job_id, &[], false).unwrap(),
            JobStatus::Succeeded
        );
        assert_eq!(
            compute_status_from_segment_records(&records, false),
            JobStatus::Succeeded
        );
        assert_eq!(
            compute_finished_job_status(&fixture.store, &fixture.job_id, &[], true).unwrap(),
            JobStatus::Failed
        );
        assert_eq!(
            compute_status_from_segment_records(&records, true),
            JobStatus::Failed
        );

        fixture
            .store
            .mark_segment_failed(&fixture.job_id, &fixture.segments[0].id.0, "boom")
            .unwrap();
        let failed_records = fixture.store.segment_records(&fixture.job_id).unwrap();
        assert_eq!(
            compute_finished_job_status(&fixture.store, &fixture.job_id, &[], false).unwrap(),
            JobStatus::NeedsReview
        );
        assert_eq!(
            compute_status_from_segment_records(&failed_records, false),
            JobStatus::NeedsReview
        );
    }

    #[test]
    fn publication_service_unifies_translate_resume_draft_and_manual_correction() {
        let mut fixture = WorkflowFixture::new();
        let preflight = preflight_saved_job_readonly(&fixture.store, &fixture.job_id).unwrap();
        let rebuild_options =
            super::super::translate::rebuild_options_from_snapshot(&preflight.snapshot);
        let stored_blocks = fixture
            .store
            .load_block_translations(&fixture.job_id)
            .unwrap();
        let block_translations = stored_blocks
            .iter()
            .map(|b| BlockTranslation {
                block_id: bookforge_core::ir::BlockId(b.block_id.clone()),
                text: b.text.clone(),
            })
            .collect::<Vec<_>>();
        let translations = preflight
            .segments
            .iter()
            .map(|seg| SegmentTranslation {
                segment_id: seg.id.clone(),
                ordinal: seg.ordinal,
                block_ids: seg.block_ids.clone(),
                blocks: seg
                    .source
                    .blocks
                    .iter()
                    .map(|b| BlockTranslation {
                        block_id: b.block_id.clone(),
                        text: format!("[IT] {}", b.text),
                    })
                    .collect(),
                checksum: seg.checksum.clone(),
                status: CoreSegmentStatus::Succeeded,
                template: String::new(),
                error: None,
                input_tokens: Some(12),
                input_cached_tokens: Some(0),
                output_tokens: Some(14),
                tokens_estimated: false,
                findings: Vec::new(),
            })
            .collect::<Vec<_>>();

        // 1. Translate mode promotes EPUB + reports and marks the job succeeded.
        let translate_outcome = publish_job(PublishRequest {
            store: &fixture.store,
            job: &preflight.job,
            book: &preflight.book,
            segments: &preflight.segments,
            block_translations: &block_translations,
            source_path: None,
            output_path: &fixture.output_path,
            events_path: None,
            rebuild_options: &rebuild_options,
            validation: PublicationValidation::None,
            incomplete_policy: PublicationIncompletePolicy::PreserveExistingOrBail,
            mode: PublicationMode::Translate {
                translations: &translations,
                qa_reviews: &[],
            },
        })
        .expect("translate publication succeeds");
        let PublishOutcome::Published(published) = translate_outcome else {
            panic!("expected published outcome");
        };
        assert_eq!(published.target_status, JobStatus::Succeeded);
        assert!(!published.preserved_previous_export);
        assert!(fixture.output_path.is_file());
        assert!(published.reports.json.is_file());
        assert!(published.reports.markdown.is_file());
        let initial_epub_bytes = fs::read(&fixture.output_path).unwrap();

        // 2. Resume mode with an unresolved segment preserves the existing EPUB
        //    on disk and saves the draft + reports in a staged folder.
        let target_seg = &preflight.segments[1];
        fixture
            .store
            .mark_segment_failed(&fixture.job_id, &target_seg.id.0, "provider error")
            .unwrap();
        let job_before_resume = fixture.store.get_job(&fixture.job_id).unwrap().unwrap();
        let resume_outcome = publish_job(PublishRequest {
            store: &fixture.store,
            job: &job_before_resume,
            book: &preflight.book,
            segments: &preflight.segments,
            block_translations: &block_translations,
            source_path: None,
            output_path: &fixture.output_path,
            events_path: None,
            rebuild_options: &rebuild_options,
            validation: PublicationValidation::None,
            incomplete_policy: PublicationIncompletePolicy::KeepDraftAndRecordReports,
            mode: PublicationMode::Resume {
                translations: &translations,
                qa_reviews: &[],
                snapshot: &mut fixture.snapshot,
            },
        })
        .expect("resume draft publication succeeds");
        let PublishOutcome::Published(draft_published) = resume_outcome else {
            panic!("expected draft published outcome");
        };
        assert!(draft_published.preserved_previous_export);
        assert_eq!(draft_published.target_status, JobStatus::NeedsReview);
        assert_ne!(draft_published.artifact_path, fixture.output_path);
        assert_eq!(
            fs::read(&fixture.output_path).unwrap(),
            initial_epub_bytes,
            "previous good export must remain intact when resume is incomplete"
        );
        assert_eq!(
            fixture
                .store
                .get_job(&fixture.job_id)
                .unwrap()
                .unwrap()
                .status,
            "needs_review"
        );

        // 3. Manual correction on the failed segment promotes a fresh EPUB and
        //    returns the job to succeeded.
        let corrected_blocks = target_seg
            .source
            .blocks
            .iter()
            .map(|b| BlockTranslation {
                block_id: b.block_id.clone(),
                text: "Manual fixed line.".to_string(),
            })
            .collect::<Vec<_>>();
        let mut merged_blocks = block_translations.clone();
        for cb in &corrected_blocks {
            if let Some(existing) = merged_blocks.iter_mut().find(|b| b.block_id == cb.block_id) {
                existing.text = cb.text.clone();
            }
        }
        let job_before_correct = fixture.store.get_job(&fixture.job_id).unwrap().unwrap();
        let correct_outcome = publish_job(PublishRequest {
            store: &fixture.store,
            job: &job_before_correct,
            book: &preflight.book,
            segments: &preflight.segments,
            block_translations: &merged_blocks,
            source_path: None,
            output_path: &fixture.output_path,
            events_path: None,
            rebuild_options: &rebuild_options,
            validation: PublicationValidation::StructuralOnly,
            incomplete_policy: PublicationIncompletePolicy::AlwaysPromote,
            mode: PublicationMode::ManualCorrection {
                correction: SaveManualCorrection {
                    job_id: &fixture.job_id,
                    segment_id: &target_seg.id.0,
                    translated_text: "Manual fixed line.",
                    blocks: &corrected_blocks,
                },
                segment_ordinal: target_seg.ordinal,
                has_reports: true,
            },
        })
        .expect("manual correction publication succeeds");
        let PublishOutcome::Published(corr_published) = correct_outcome else {
            panic!("expected published outcome");
        };
        assert_eq!(corr_published.target_status, JobStatus::Succeeded);
        assert_eq!(corr_published.job.status, "succeeded");
        assert_ne!(
            fs::read(&fixture.output_path).unwrap(),
            initial_epub_bytes,
            "rebuilt EPUB should reflect the manual correction"
        );
    }
}

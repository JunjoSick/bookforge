use std::{
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{Read, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use bookforge_core::path::{path_lock_keys, paths_are_aliases};
use bookforge_store::{
    JobStatus, JobStore, PendingPublicationFile, PendingPublicationRecord, SaveManualCorrection,
};
use sha2::{Digest, Sha256};

static PROMOTE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Debug/test-only crash injection hook for abrupt-termination recovery tests.
/// Release builds never honor environment-controlled crashes (CLI-18).
#[cfg(any(test, debug_assertions))]
pub(crate) fn maybe_inject_crash(point: &str) {
    if std::env::var("BOOKFORGE_TEST_CRASH_AT")
        .ok()
        .is_some_and(|value| value == point)
    {
        // `process::exit` skips Rust destructors (`Drop`, TempDir cleanup,
        // SQLite close), simulating an abrupt `SIGKILL` / power loss.
        std::process::exit(137);
    }
}

#[cfg(not(any(test, debug_assertions)))]
pub(crate) fn maybe_inject_crash(_point: &str) {}

/// Compare filesystem aliases, including a not-yet-created destination whose
/// parent is a symlink. This prevents commands from destroying their source
/// when users spell the same file through different paths (symlink, hardlink,
/// or lexical aliasing).
pub(crate) fn ensure_distinct_paths(label: &str, left: &Path, right: &Path) -> Result<()> {
    if paths_are_aliases(left, right)
        .with_context(|| format!("resolving {label} path pair ({left:?}, {right:?})"))?
    {
        bail!(
            "{label} paths must be different: {} / {}",
            left.display(),
            right.display()
        );
    }
    Ok(())
}

/// Serialize the complete read-modify-publish cycle, even between
/// different CLI processes and the dashboard. Never unlink the lock.
pub(crate) fn lock_job(
    store: &bookforge_store::JobStore,
    job_id: &str,
) -> Result<crate::control::ProcessFileLock> {
    lock_key(store, job_id, std::time::Duration::from_secs(10))
        .context("waiting to publish changes for this job")
}

fn lock_key(
    store: &bookforge_store::JobStore,
    key: &str,
    wait: std::time::Duration,
) -> Result<crate::control::ProcessFileLock> {
    let digest: String = Sha256::digest(key.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("publish-{digest}.lock");
    let path = store.path().with_file_name("locks").join(name);
    crate::control::ProcessFileLock::acquire(&path, wait)
}

/// Serialize claims on the same book and its derived reports. Two different
/// extensions can still have the same report stem. Recheck ownership under
/// the lock, including stopped jobs which have not yet written a file.
pub(crate) fn reserve_export(
    store: &bookforge_store::JobStore,
    owner: Option<&bookforge_store::JobRecord>,
    output: &Path,
    log: Option<&Path>,
) -> Result<Vec<crate::control::ProcessFileLock>> {
    let reports = crate::report::report_paths(output);
    let validation = super::validate::default_report_path(output);
    let destinations = [output, &reports.json, &reports.markdown, &validation];

    // Two new jobs can race before either exists in SQLite, even when only
    // their logs overlap. Lock every artifact before checking ownership.
    // Fail immediately on contention: a running worker can itself need the
    // job lock held by a concurrent resume or correction.
    let mut keys = std::collections::BTreeSet::new();
    for path in destinations.into_iter().chain(log) {
        keys.extend(path_lock_keys(path)?);
    }
    let guards = keys
        .into_iter()
        .map(|key| lock_key(store, &key, std::time::Duration::ZERO))
        .collect::<Result<Vec<_>>>()
        .context("another operation may be using the output, reports or progress log")?;

    if let (Some(job), Some(log)) = (owner, log) {
        // With both --out and --progress-jsonl overridden, the prior export
        // is absent from the new write set. Never append events to it.
        let prior = crate::report::report_paths(&job.output_path);
        let prior_validation = super::validate::default_report_path(&job.output_path);
        for path in [
            &job.output_path,
            &prior.json,
            &prior.markdown,
            &prior_validation,
        ]
        .into_iter()
        .chain(job.report_json_path.iter())
        .chain(job.report_markdown_path.iter())
        {
            ensure_distinct_paths("previous export/progress log", path, log)?;
        }
    }
    let same_output = owner
        .map(|job| paths_are_aliases(output, &job.output_path))
        .transpose()?
        .unwrap_or(false);
    if !same_output {
        for path in destinations {
            if path.try_exists()? {
                bail!(
                    "destination '{}' already exists. Choose a fresh --out path or resume the original job",
                    path.display()
                );
            }
        }
    }
    for id in store.list_job_ids()? {
        if owner.is_some_and(|job| job.id == id) {
            continue;
        }
        let Some(other) = store.get_job(&id)? else {
            continue;
        };
        let other_reports = crate::report::report_paths(&other.output_path);
        let other_validation = super::validate::default_report_path(&other.output_path);
        let protected = [
            &other.output_path,
            &other.input_path,
            &other_reports.json,
            &other_reports.markdown,
            &other_validation,
        ];
        for path in protected
            .into_iter()
            .chain(other.input_snapshot_path.iter())
            .chain(other.events_path.iter())
            .chain(other.report_json_path.iter())
            .chain(other.report_markdown_path.iter())
        {
            for new in destinations.into_iter().chain(log) {
                if paths_are_aliases(path, new)? {
                    bail!(
                        "destination '{}' belongs to job '{id}'. Choose a fresh output and log path",
                        new.display()
                    );
                }
            }
        }
    }
    Ok(guards)
}

/// How Phase 1 of [`Publication::publish_durable`] records the pending
/// publication in SQLite before any live file is replaced.
pub(crate) enum PublishPrepare<'a> {
    TranslateOrResume {
        kind: &'static str,
        reject_if_stopped_or_paused: bool,
    },
    ManualCorrection(SaveManualCorrection<'a>),
}

/// Complete specification for a crash-recoverable multi-file publication.
pub(crate) struct DurablePublishPlan<'a> {
    pub store: &'a JobStore,
    pub job_id: &'a str,
    pub prepare: PublishPrepare<'a>,
    pub target_status: JobStatus,
    pub include_epub: bool,
    pub include_reports: bool,
    pub preserve_existing_on_incomplete: bool,
    pub updated_config_json: Option<String>,
}

/// Outcome of [`Publication::publish_durable`].
#[derive(Debug)]
pub(crate) enum DurablePublishOutcome {
    Published(crate::report::ReportFiles),
    AbortedByControl,
}

/// Outcome of [`recover_pending_publication`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum PublicationRecovery {
    None,
    RolledForward {
        kind: String,
        target_status: String,
        output_path: PathBuf,
        report_json_path: Option<PathBuf>,
        report_markdown_path: Option<PathBuf>,
    },
    RolledBack {
        kind: String,
    },
}

/// Stage related files on the destination filesystem. Publish the book
/// last, so validation or serialization errors keep the last good export.
/// Durable publications write a SQLite journal row before replacing any live
/// file and preserve immutable staged copies until the final SQLite commit,
/// allowing idempotent roll-forward or rollback after an abrupt kill.
pub(crate) struct Publication<'a> {
    dir: tempfile::TempDir,
    target: &'a Path,
    pub staged: PathBuf,
}

impl<'a> Publication<'a> {
    pub fn new(target: &'a Path) -> Result<Self> {
        let parent = target
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        fs::create_dir_all(parent)?;
        let dir = tempfile::Builder::new()
            .prefix(".bookforge-stage-")
            .tempdir_in(parent)?;
        let staged = dir
            .path()
            .join(target.file_name().context("missing output file name")?);
        Ok(Self {
            dir,
            target,
            staged,
        })
    }

    pub fn keep_failed(self) -> PathBuf {
        self.dir.keep()
    }

    pub fn validate(&self, strict: bool) -> Result<bool> {
        let mut outcome = super::validate::validate_path(&self.staged, strict);
        outcome.report.epub_path = self.target.display().to_string();
        let path = super::validate::default_report_path(&self.staged);
        write_atomic(&path, &serde_json::to_vec_pretty(&outcome.report)?)?;
        Ok(outcome.failed)
    }

    /// Durably publish all staged artifacts together with the SQLite job state
    /// transition using a 3-phase protocol:
    /// 1. Sync staged artifacts + backups of existing live files, then write
    ///    the `pending_publications` journal row in one `IMMEDIATE` transaction
    ///    (keeping `jobs.status = 'running'` so premature success is never
    ///    visible while files are being swapped).
    /// 2. Promote every artifact idempotently from an immutable staged copy
    ///    (hard-link/copy + atomic rename) so `staged_path` stays intact even
    ///    if the process is killed mid-promotion.
    /// 3. Atomically commit the target `jobs.status`, report paths, and
    ///    optional snapshot JSON while deleting the journal row, then clean up
    ///    the staging directory.
    pub fn publish_durable(self, plan: DurablePublishPlan<'_>) -> Result<DurablePublishOutcome> {
        let reports = crate::report::report_paths(self.target);
        let validation = super::validate::default_report_path(self.target);
        let staged_validation = super::validate::default_report_path(&self.staged);
        if plan.preserve_existing_on_incomplete && self.target.try_exists()? {
            let details = self.dir.keep();
            bail!(
                "new EPUB is incomplete or failed validation. Preserved previous export. Inspect the draft and reports in {}",
                details.display()
            );
        }

        let staged_reports = crate::report::report_paths(&self.staged);
        let mut planned: Vec<(PathBuf, PathBuf)> = Vec::new();
        if plan.include_reports {
            planned.push((staged_reports.json, reports.json.clone()));
            planned.push((staged_reports.markdown, reports.markdown.clone()));
        }
        if staged_validation.try_exists()? {
            planned.push((staged_validation, validation));
        }
        if plan.include_epub {
            planned.push((self.staged.clone(), self.target.to_path_buf()));
        }

        let backup_dir = self.dir.path().join("old");
        fs::create_dir_all(&backup_dir)?;
        let mut files = Vec::with_capacity(planned.len());
        for (index, (src, dest)) in planned.into_iter().enumerate() {
            if !src.is_file() {
                bail!("missing staged artifact {}", src.display());
            }
            sync_file(&src)?;
            let expected_sha256 = file_sha256(&src)?;
            let (backup_path, backup_sha256) = if dest.try_exists()? {
                if !dest.is_file() {
                    bail!("destination '{}' is not a file", dest.display());
                }
                let backup = backup_dir.join(format!("backup-{index}"));
                copy_or_link_durable(&dest, &backup)?;
                let digest = file_sha256(&backup)?;
                (Some(backup), Some(digest))
            } else {
                (None, None)
            };
            files.push(PendingPublicationFile {
                staged_path: src,
                backup_path,
                destination_path: dest,
                expected_sha256,
                backup_sha256,
            });
        }
        sync_dir(&backup_dir);
        sync_dir(self.dir.path());

        let (kind, rollback_status) = match &plan.prepare {
            PublishPrepare::TranslateOrResume { kind, .. } => (*kind, JobStatus::Failed),
            PublishPrepare::ManualCorrection(_) => ("correct", JobStatus::Interrupted),
        };
        let publication_id = new_publication_id();
        let record = PendingPublicationRecord {
            job_id: plan.job_id.to_owned(),
            publication_id: publication_id.clone(),
            kind: kind.to_owned(),
            stage_dir: self.dir.path().to_path_buf(),
            target_status: plan.target_status.as_db_text().to_owned(),
            output_path: self.target.to_path_buf(),
            report_json_path: plan.include_reports.then(|| reports.json.clone()),
            report_markdown_path: plan.include_reports.then(|| reports.markdown.clone()),
            updated_config_json: plan.updated_config_json,
            files,
            created_at: String::new(),
        };

        maybe_inject_crash("before_prepare");
        let stage_dir = self.dir.keep();

        // Phase 1: commit the durable publication intent before touching any
        // live destination file.
        match plan.prepare {
            PublishPrepare::TranslateOrResume {
                reject_if_stopped_or_paused,
                ..
            } => match plan
                .store
                .begin_pending_publication(&record, reject_if_stopped_or_paused)
            {
                Ok(true) => {}
                Ok(false) => {
                    let _ = fs::remove_dir_all(&stage_dir);
                    return Ok(DurablePublishOutcome::AbortedByControl);
                }
                Err(error) => {
                    let _ = fs::remove_dir_all(&stage_dir);
                    return Err(error.into());
                }
            },
            PublishPrepare::ManualCorrection(correction) => {
                if let Err(error) = plan
                    .store
                    .save_manual_correction_with_pending_publication(correction, &record)
                {
                    let _ = fs::remove_dir_all(&stage_dir);
                    return Err(error.into());
                }
            }
        }
        maybe_inject_crash("after_prepare");

        // Phase 2: promote every file idempotently from its immutable staged copy.
        for (index, entry) in record.files.iter().enumerate() {
            if let Err(error) = promote_staged_file(&stage_dir, index, entry) {
                for j in (0..index).rev() {
                    if let Err(rollback) = restore_backup_file(&stage_dir, j, &record.files[j]) {
                        bail!(
                            "publication failed ({error}). Restore failed ({rollback}). \
                             Pending publication remains recorded for job '{}' in {}; \
                             run `bookforge resume {}` to recover.",
                            plan.job_id,
                            stage_dir.display(),
                            plan.job_id
                        );
                    }
                }
                sync_destination_parents(&record.files);
                plan.store.rollback_pending_publication(
                    plan.job_id,
                    &publication_id,
                    Some(rollback_status),
                )?;
                let _ = fs::remove_dir_all(&stage_dir);
                return Err(error);
            }
            maybe_inject_crash(&format!("after_promote:{index}"));
        }
        sync_destination_parents(&record.files);

        maybe_inject_crash("before_finalize");
        // Phase 3: atomically commit final job status/paths and clear the journal.
        plan.store
            .finalize_pending_publication(plan.job_id, &publication_id)?;
        maybe_inject_crash("after_finalize");

        let _ = fs::remove_dir_all(&stage_dir);
        Ok(DurablePublishOutcome::Published(reports))
    }
}

/// Idempotently recover any interrupted publication journal for `job_id`.
///
/// Must be called while holding [`lock_job`] for `job_id`.
/// - If every destination already matches `expected_sha256`, finishes Phase 3.
/// - Else if every staged file matches `expected_sha256`, promotes the
///   remaining files idempotently and finishes Phase 3 (roll-forward).
/// - Else if every pre-existing backup matches `backup_sha256`, restores the
///   previous coherent file set and records `interrupted` (rollback).
/// - Otherwise fails closed without marking the job succeeded.
pub(crate) fn recover_pending_publication(
    store: &JobStore,
    job_id: &str,
) -> Result<PublicationRecovery> {
    let Some(pending) = store.get_pending_publication(job_id)? else {
        return Ok(PublicationRecovery::None);
    };

    let all_destinations_match = pending
        .files
        .iter()
        .all(|entry| file_matches_sha256(&entry.destination_path, &entry.expected_sha256));
    if all_destinations_match {
        maybe_inject_crash("recover_before_finalize");
        store.finalize_pending_publication(&pending.job_id, &pending.publication_id)?;
        let _ = fs::remove_dir_all(&pending.stage_dir);
        return Ok(PublicationRecovery::RolledForward {
            kind: pending.kind,
            target_status: pending.target_status,
            output_path: pending.output_path,
            report_json_path: pending.report_json_path,
            report_markdown_path: pending.report_markdown_path,
        });
    }

    let all_staged_valid = pending
        .files
        .iter()
        .all(|entry| file_matches_sha256(&entry.staged_path, &entry.expected_sha256));
    if all_staged_valid {
        for (index, entry) in pending.files.iter().enumerate() {
            if file_matches_sha256(&entry.destination_path, &entry.expected_sha256) {
                continue;
            }
            promote_staged_file(&pending.stage_dir, index, entry)?;
            maybe_inject_crash(&format!("recover_after_promote:{index}"));
        }
        sync_destination_parents(&pending.files);
        maybe_inject_crash("recover_before_finalize");
        store.finalize_pending_publication(&pending.job_id, &pending.publication_id)?;
        let _ = fs::remove_dir_all(&pending.stage_dir);
        return Ok(PublicationRecovery::RolledForward {
            kind: pending.kind,
            target_status: pending.target_status,
            output_path: pending.output_path,
            report_json_path: pending.report_json_path,
            report_markdown_path: pending.report_markdown_path,
        });
    }

    let all_backups_valid =
        pending
            .files
            .iter()
            .all(|entry| match (&entry.backup_path, &entry.backup_sha256) {
                (None, _) => true,
                (Some(backup), Some(digest)) => {
                    file_matches_sha256(&entry.destination_path, digest)
                        || file_matches_sha256(backup, digest)
                }
                (Some(backup), None) => backup.is_file(),
            });
    if all_backups_valid {
        for (index, entry) in pending.files.iter().enumerate().rev() {
            if let Some(digest) = entry.backup_sha256.as_deref()
                && file_matches_sha256(&entry.destination_path, digest)
            {
                continue;
            }
            restore_backup_file(&pending.stage_dir, index, entry)?;
        }
        sync_destination_parents(&pending.files);
        store.rollback_pending_publication(
            &pending.job_id,
            &pending.publication_id,
            Some(JobStatus::Interrupted),
        )?;
        let _ = fs::remove_dir_all(&pending.stage_dir);
        return Ok(PublicationRecovery::RolledBack { kind: pending.kind });
    }

    bail!(
        "job '{}' has an interrupted {} publication ('{}') whose staged artifacts in {} \
         and pre-existing backups are incomplete. Refusing to mark the job succeeded; \
         inspect {} before retrying.",
        pending.job_id,
        pending.kind,
        pending.publication_id,
        pending.stage_dir.display(),
        pending.stage_dir.display()
    );
}

fn new_publication_id() -> String {
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let seq = PROMOTE_COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("pub-{}-{nonce}-{seq}", std::process::id())
}

fn copy_or_link_durable(src: &Path, dst: &Path) -> Result<()> {
    let _ = fs::remove_file(dst);
    match fs::hard_link(src, dst) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(src, dst).with_context(|| {
                format!("copying artifact {} to {}", src.display(), dst.display())
            })?;
            sync_file(dst)
        }
    }
}

fn promote_staged_file(
    stage_dir: &Path,
    index: usize,
    entry: &PendingPublicationFile,
) -> Result<()> {
    if file_matches_sha256(&entry.destination_path, &entry.expected_sha256) {
        return Ok(());
    }
    if !entry.staged_path.is_file() {
        bail!("missing staged artifact {}", entry.staged_path.display());
    }
    let temp = stage_dir.join(format!(
        ".promote-{index}-{}-{}",
        std::process::id(),
        PROMOTE_COUNTER.fetch_add(1, Ordering::Relaxed)
    ));
    copy_or_link_durable(&entry.staged_path, &temp)?;
    let result = publish(&temp, &entry.destination_path);
    if result.is_err() {
        let _ = fs::remove_file(&temp);
    }
    result
}

fn restore_backup_file(
    stage_dir: &Path,
    index: usize,
    entry: &PendingPublicationFile,
) -> Result<()> {
    match &entry.backup_path {
        Some(backup) => {
            if !backup.is_file() {
                bail!("missing backup artifact {}", backup.display());
            }
            let temp = stage_dir.join(format!(
                ".restore-{index}-{}-{}",
                std::process::id(),
                PROMOTE_COUNTER.fetch_add(1, Ordering::Relaxed)
            ));
            copy_or_link_durable(backup, &temp)?;
            let result = publish(&temp, &entry.destination_path);
            if result.is_err() {
                let _ = fs::remove_file(&temp);
            }
            result
        }
        None => match fs::remove_file(&entry.destination_path) {
            Ok(()) => Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
            Err(error) => Err(error.into()),
        },
    }
}

fn file_sha256(path: &Path) -> Result<String> {
    let mut file =
        File::open(path).with_context(|| format!("opening {} to hash", path.display()))?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 64 * 1024];
    loop {
        let read = match file.read(&mut buf) {
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            result => result?,
        };
        if read == 0 {
            break;
        }
        hasher.update(&buf[..read]);
    }
    Ok(hasher
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect())
}

fn file_matches_sha256(path: &Path, expected: &str) -> bool {
    path.is_file()
        && file_sha256(path)
            .map(|actual| actual == expected)
            .unwrap_or(false)
}

fn sync_file(path: &Path) -> Result<()> {
    File::open(path)
        .with_context(|| format!("opening {} to sync", path.display()))?
        .sync_all()
        .with_context(|| format!("syncing {}", path.display()))
}

fn sync_destination_parents(files: &[PendingPublicationFile]) {
    let mut parents = BTreeSet::new();
    for entry in files {
        let parent = entry
            .destination_path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or(Path::new("."));
        parents.insert(parent.to_path_buf());
    }
    for parent in parents {
        sync_dir(&parent);
    }
}

fn sync_dir(dir: &Path) {
    #[cfg(unix)]
    {
        if let Ok(handle) = File::open(dir) {
            let _ = handle.sync_all();
        }
    }
    #[cfg(not(unix))]
    {
        let _ = dir;
    }
}

/// Check the entire write set before opening even the progress log.
/// An explicit log is opened with truncation on a new translation.
pub(crate) fn preflight_paths<'a>(
    sources: impl IntoIterator<Item = &'a Path>,
    db: &Path,
    output: &Path,
    log: Option<&Path>,
) -> Result<()> {
    let reports = crate::report::report_paths(output);
    // Runtime controls can enable validation while the worker is running.
    let validation = super::validate::default_report_path(output);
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
    }
    // Probe only after all comparisons. Never open an existing book or
    // report for writing. The reporter appends or truncates the log itself.
    for &(name, path) in &writes {
        if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            fs::create_dir_all(parent)
                .with_context(|| format!("creating {name} directory {}", parent.display()))?;
        }
    }
    for &(name, path) in &writes {
        if path.try_exists()? {
            if !path.is_file() {
                bail!("{name} path '{}' is not a regular file", path.display());
            }
            if Some(path) == log {
                OpenOptions::new()
                    .append(true)
                    .open(path)
                    .with_context(|| format!("checking {name} {}", path.display()))?;
            }
        } else if path.is_symlink() {
            bail!("{name} path '{}' is a dangling symlink", path.display());
        }
        let (probe, file) = create_sibling_file(path, "preflight")
            .with_context(|| format!("checking {name} destination {}", path.display()))?;
        drop(file);
        fs::remove_file(probe)?;
    }
    Ok(())
}

pub(crate) fn preflight_saved_job(
    store: &bookforge_store::JobStore,
    job: &bookforge_store::JobRecord,
    snapshot: &bookforge_core::RunConfigSnapshot,
    output: &Path,
    log: Option<&Path>,
) -> Result<()> {
    let sources = [&job.input_path, &snapshot.input_path]
        .into_iter()
        .chain(job.input_snapshot_path.iter())
        .chain(snapshot.input_snapshot_path.iter())
        .map(PathBuf::as_path);
    preflight_paths(sources, store.path(), output, log)
}

/// Write an artifact away from its final path, then publish it only after the
/// complete byte stream has been produced. Existing good reports remain in
/// place if serialization or writing fails.
pub(crate) fn write_atomic(path: &Path, bytes: &[u8]) -> Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)
            .with_context(|| format!("creating output directory {}", parent.display()))?;
    }
    let (staged, mut file) = create_sibling_file(path, "report")?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)
            .with_context(|| format!("writing temporary report {}", staged.display()))?;
        file.sync_all()
            .with_context(|| format!("flushing temporary report {}", staged.display()))?;
        drop(file);
        publish(&staged, path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

fn create_sibling_file(path: &Path, label: &str) -> Result<(PathBuf, File)> {
    let name = path
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("bookforge-report.json");
    let nonce = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    for attempt in 0..128u32 {
        let candidate = path.with_file_name(format!(
            ".{name}.bookforge-{label}-{}-{nonce}-{attempt}",
            std::process::id()
        ));
        match OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&candidate)
        {
            Ok(file) => return Ok((candidate, file)),
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    }
    bail!(
        "could not reserve a temporary report path beside {}",
        path.display()
    );
}

#[cfg(unix)]
fn publish(staged: &Path, destination: &Path) -> Result<()> {
    // Unix rename replaces the destination atomically. The old report remains
    // untouched until the complete staged byte stream has been flushed.
    fs::rename(staged, destination).with_context(|| {
        format!(
            "publishing temporary artifact {} as {}",
            staged.display(),
            destination.display()
        )
    })?;
    Ok(())
}

#[cfg(not(unix))]
fn publish(staged: &Path, destination: &Path) -> Result<()> {
    if !destination.exists() {
        fs::rename(staged, destination).with_context(|| {
            format!(
                "publishing temporary artifact {} as {}",
                staged.display(),
                destination.display()
            )
        })?;
        return Ok(());
    }

    let backup = destination.with_file_name(format!(
        ".{}.bookforge-report-backup-{}",
        destination
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or("report"),
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_nanos()
    ));
    fs::rename(destination, &backup).with_context(|| {
        format!(
            "staging existing report destination {}",
            destination.display()
        )
    })?;
    match fs::rename(staged, destination) {
        Ok(()) => {
            let _ = fs::remove_file(backup);
            Ok(())
        }
        Err(error) => {
            let _ = fs::rename(&backup, destination);
            Err(error).with_context(|| format!("publishing report {}", destination.display()))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reserve_all_artifacts_before_a_job_is_recorded() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("jobs.sqlite");
        let first = bookforge_store::JobStore::open(&db).unwrap();
        let second = bookforge_store::JobStore::open(&db).unwrap();
        let one = dir.path().join("one.epub");
        let two = dir.path().join("two.epub");
        let log = dir.path().join("shared.jsonl");
        let reports = crate::report::report_paths(&one);
        let lease = reserve_export(&first, None, &one, Some(&log)).unwrap();
        for path in [
            &log,
            &one,
            &reports.json,
            &reports.markdown,
            &super::super::validate::default_report_path(&one),
        ] {
            assert!(
                reserve_export(&second, None, &two, Some(path)).is_err(),
                "{}",
                path.display()
            );
        }
        // Unrelated destinations are independent. Partial failures must
        // release their locks, and creating the log cannot change its key.
        fs::write(&log, "first").unwrap();
        assert!(reserve_export(&second, None, &two, Some(&log)).is_err());
        assert!(reserve_export(&second, None, &two, None).is_ok());
        drop(lease);
        assert!(reserve_export(&second, None, &two, Some(&log)).is_ok());
        assert_eq!(fs::read_to_string(&log).unwrap(), "first");
    }

    #[test]
    fn aliased_existing_logs_share_a_reservation() {
        let dir = tempfile::tempdir().unwrap();
        let store = bookforge_store::JobStore::open(dir.path().join("jobs.sqlite")).unwrap();
        let log = dir.path().join("log");
        let alias = dir.path().join("link");
        fs::write(&log, "original").unwrap();
        fs::hard_link(&log, &alias).unwrap();
        let _lease = reserve_export(&store, None, &dir.path().join("a.epub"), Some(&log)).unwrap();
        assert!(reserve_export(&store, None, &dir.path().join("b.epub"), Some(&alias)).is_err());
        assert_eq!(fs::read_to_string(&log).unwrap(), "original");
    }

    #[test]
    fn report_write_publishes_complete_bytes() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("report.json");
        write_atomic(&path, br#"{"ok":true}"#).expect("report writes");
        assert_eq!(fs::read(&path).expect("report reads"), br#"{"ok":true}"#);
    }

    #[test]
    fn failed_report_publication_restores_existing_file() {
        let dir = tempfile::tempdir().expect("temp dir");
        let destination = dir.path().join("report.json");
        let staged = dir.path().join("missing-stage.json");
        fs::write(&destination, b"known-good").expect("existing report writes");

        let error = publish(&staged, &destination).expect_err("missing stage must fail");

        assert!(!error.to_string().is_empty());
        assert_eq!(
            fs::read(&destination).expect("existing report remains"),
            b"known-good"
        );
    }

    #[cfg(unix)]
    #[test]
    fn aliases_through_symlinks_are_rejected() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.epub");
        let alias = dir.path().join("alias.epub");
        fs::write(&source, b"source").expect("source writes");
        std::os::unix::fs::symlink(&source, &alias).expect("symlink creates");
        let error = ensure_distinct_paths("input/output", &source, &alias)
            .expect_err("symlink aliases must be rejected");
        assert!(error.to_string().contains("must be different"));
    }

    #[cfg(unix)]
    #[test]
    fn hardlink_aliases_are_rejected() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.pdf");
        let hardlink = dir.path().join("alias.pdf");
        fs::write(&source, b"source").expect("source writes");
        fs::hard_link(&source, &hardlink).expect("hardlink creates");
        let error = ensure_distinct_paths("input/output", &source, &hardlink)
            .expect_err("hardlink aliases must be rejected");
        assert!(error.to_string().contains("must be different"));
    }

    #[test]
    fn lexical_dot_aliases_are_rejected() {
        let dir = tempfile::tempdir().expect("temp dir");
        let output = dir.path().join("out.epub");
        let lexical = dir.path().join(".").join("out.epub");
        let error = ensure_distinct_paths("input/output", &output, &lexical)
            .expect_err("lexical aliases must be rejected");
        assert!(error.to_string().contains("must be different"));
    }

    #[test]
    fn missing_source_and_report_path_are_still_rejected_as_aliases() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("missing.epub");

        let error = ensure_distinct_paths("input/report", &source, &source)
            .expect_err("equal missing paths must be rejected");
        assert!(error.to_string().contains("must be different"));
    }

    #[test]
    fn recovery_rolls_back_to_coherent_old_set_when_staged_files_vanish() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("jobs.sqlite");
        let store = JobStore::open(&db).unwrap();
        let input = dir.path().join("source.epub");
        let output = dir.path().join("book.epub");
        let report_json = dir.path().join("book.report.json");
        fs::write(&input, b"source-bytes").unwrap();
        fs::write(&output, b"old-epub-bytes").unwrap();
        fs::write(&report_json, b"old-report-bytes").unwrap();

        let job = store
            .create_job(bookforge_store::CreateJob {
                input: &input,
                output: &output,
                source_lang: Some("en"),
                target_lang: "it",
                provider: "mock",
                model: "mock-prefix",
                base_url: None,
                api_key_env: None,
                book_id: None,
                series_id: None,
            })
            .unwrap();

        let stage_dir = dir.path().join(".bookforge-stage-rollback");
        let old_dir = stage_dir.join("old");
        fs::create_dir_all(&old_dir).unwrap();
        let staged_report = stage_dir.join("book.report.json");
        let staged_epub = stage_dir.join("book.epub");
        let backup_report = old_dir.join("backup-0");
        let backup_epub = old_dir.join("backup-1");
        fs::write(&staged_report, b"new-report-bytes").unwrap();
        fs::write(&staged_epub, b"new-epub-bytes").unwrap();
        fs::write(&backup_report, b"old-report-bytes").unwrap();
        fs::write(&backup_epub, b"old-epub-bytes").unwrap();

        let record = PendingPublicationRecord {
            job_id: job.id.clone(),
            publication_id: "pub-rollback-test".to_owned(),
            kind: "resume".to_owned(),
            stage_dir: stage_dir.clone(),
            target_status: JobStatus::Succeeded.as_db_text().to_owned(),
            output_path: output.clone(),
            report_json_path: Some(report_json.clone()),
            report_markdown_path: None,
            updated_config_json: None,
            files: vec![
                PendingPublicationFile {
                    staged_path: staged_report.clone(),
                    backup_path: Some(backup_report.clone()),
                    destination_path: report_json.clone(),
                    expected_sha256: file_sha256(&staged_report).unwrap(),
                    backup_sha256: Some(file_sha256(&backup_report).unwrap()),
                },
                PendingPublicationFile {
                    staged_path: staged_epub.clone(),
                    backup_path: Some(backup_epub.clone()),
                    destination_path: output.clone(),
                    expected_sha256: file_sha256(&staged_epub).unwrap(),
                    backup_sha256: Some(file_sha256(&backup_epub).unwrap()),
                },
            ],
            created_at: String::new(),
        };
        assert!(store.begin_pending_publication(&record, false).unwrap());
        // Simulate a split promotion: report.json is NEW while book.epub is OLD,
        // and the staged EPUB disappeared before recovery.
        fs::write(&report_json, b"new-report-bytes").unwrap();
        fs::remove_file(&staged_epub).unwrap();

        let recovered = recover_pending_publication(&store, &job.id).unwrap();
        assert_eq!(
            recovered,
            PublicationRecovery::RolledBack {
                kind: "resume".to_owned()
            }
        );
        assert_eq!(fs::read(&report_json).unwrap(), b"old-report-bytes");
        assert_eq!(fs::read(&output).unwrap(), b"old-epub-bytes");
        assert_eq!(
            store.get_job(&job.id).unwrap().unwrap().status,
            "interrupted"
        );
        assert!(store.get_pending_publication(&job.id).unwrap().is_none());
        assert!(!stage_dir.exists());
    }

    #[test]
    fn recovery_fails_closed_when_both_staged_and_backup_files_are_missing() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("jobs.sqlite");
        let store = JobStore::open(&db).unwrap();
        let input = dir.path().join("source.epub");
        let output = dir.path().join("book.epub");
        fs::write(&input, b"source-bytes").unwrap();
        fs::write(&output, b"old-epub-bytes").unwrap();

        let job = store
            .create_job(bookforge_store::CreateJob {
                input: &input,
                output: &output,
                source_lang: Some("en"),
                target_lang: "it",
                provider: "mock",
                model: "mock-prefix",
                base_url: None,
                api_key_env: None,
                book_id: None,
                series_id: None,
            })
            .unwrap();

        let stage_dir = dir.path().join(".bookforge-stage-lost");
        fs::create_dir_all(&stage_dir).unwrap();
        let record = PendingPublicationRecord {
            job_id: job.id.clone(),
            publication_id: "pub-lost-test".to_owned(),
            kind: "translate".to_owned(),
            stage_dir: stage_dir.clone(),
            target_status: JobStatus::Succeeded.as_db_text().to_owned(),
            output_path: output.clone(),
            report_json_path: None,
            report_markdown_path: None,
            updated_config_json: None,
            files: vec![PendingPublicationFile {
                staged_path: stage_dir.join("missing-new.epub"),
                backup_path: Some(stage_dir.join("old/missing-backup")),
                destination_path: output.clone(),
                expected_sha256: "deadbeef".to_owned(),
                backup_sha256: Some("cafebabe".to_owned()),
            }],
            created_at: String::new(),
        };
        assert!(store.begin_pending_publication(&record, false).unwrap());

        let err = recover_pending_publication(&store, &job.id).unwrap_err();
        assert!(
            err.to_string()
                .contains("Refusing to mark the job succeeded")
        );
        assert_ne!(store.get_job(&job.id).unwrap().unwrap().status, "succeeded");
        assert!(store.get_pending_publication(&job.id).unwrap().is_some());
    }
}

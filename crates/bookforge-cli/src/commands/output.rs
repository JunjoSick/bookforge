use std::{
    fs::{self, File, OpenOptions},
    io::Write,
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};

use anyhow::{Context, Result, bail};
use bookforge_core::path::paths_are_aliases;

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
    use sha2::{Digest, Sha256};
    let digest: String = Sha256::digest(job_id.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let name = format!("publish-{digest}.lock");
    let path = store.path().with_file_name("locks").join(name);
    crate::control::ProcessFileLock::acquire(&path, std::time::Duration::from_secs(10))
        .context("waiting to publish changes for this job")
}

/// Serialize claims on the same book and its derived reports. Two different
/// extensions can still have the same report stem. Recheck ownership under
/// the lock, including stopped jobs which have not yet written a file.
pub(crate) fn reserve_export(
    store: &bookforge_store::JobStore,
    owner: Option<&bookforge_store::JobRecord>,
    output: &Path,
    log: Option<&Path>,
) -> Result<crate::control::ProcessFileLock> {
    let reports = crate::report::report_paths(output);
    let validation = super::validate::default_report_path(output);
    let parent = output
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    let key = parent
        .canonicalize()?
        .join(reports.json.file_name().unwrap());
    let guard = lock_job(
        store,
        &format!("destination:{}", key.to_string_lossy().to_lowercase()),
    )?;
    let same_output = owner
        .map(|job| paths_are_aliases(output, &job.output_path))
        .transpose()?
        .unwrap_or(false);
    let destinations = [output, &reports.json, &reports.markdown, &validation];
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
    Ok(guard)
}

/// Stage related files on the destination filesystem. Publish the book
/// last, so validation or serialization errors keep the last good export.
/// A normal rename failure rolls back already-promoted sidecars.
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

    pub fn finish(
        self,
        validation_failed: bool,
        incomplete: bool,
    ) -> Result<crate::report::ReportFiles> {
        let reports = crate::report::report_paths(self.target);
        let validation = super::validate::default_report_path(self.target);
        let staged_validation = super::validate::default_report_path(&self.staged);
        if (validation_failed || incomplete) && self.target.try_exists()? {
            let details = self.dir.keep();
            bail!(
                "new EPUB is incomplete or failed validation. Preserved previous export. Inspect the draft and reports in {}",
                details.display()
            );
        }
        let staged = crate::report::report_paths(&self.staged);
        let mut files: Vec<(PathBuf, &Path)> = vec![
            (staged.json, &reports.json),
            (staged.markdown, &reports.markdown),
        ];
        if staged_validation.try_exists()? {
            files.push((staged_validation, &validation));
        }
        if !validation_failed {
            files.push((self.staged.clone(), self.target));
        }
        let mut backups = Vec::new();
        for (index, (src, dest)) in files.iter().enumerate() {
            if !src.is_file() {
                bail!("missing staged artifact {}", src.display());
            }
            let backup = self.dir.path().join(format!("old-{index}"));
            if dest.try_exists()? {
                if !dest.is_file() {
                    bail!("destination '{}' is not a file", dest.display());
                }
                fs::hard_link(dest, &backup).or_else(|_| fs::copy(dest, &backup).map(|_| ()))?;
                backups.push(Some(backup));
            } else {
                backups.push(None);
            }
        }
        for (i, (src, dest)) in files.iter().enumerate() {
            if let Err(error) = publish(src, dest) {
                for j in (0..i).rev() {
                    let current = files[j].1;
                    let restore = match &backups[j] {
                        Some(old) => publish(old, current),
                        None => fs::remove_file(current).map_err(Into::into),
                    };
                    if let Err(rollback) = restore {
                        let recovery = self.dir.keep();
                        bail!(
                            "publication failed ({error}). Restore failed ({rollback}). Recover from {}",
                            recovery.display()
                        );
                    }
                }
                return Err(error);
            }
        }
        Ok(reports)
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
}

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

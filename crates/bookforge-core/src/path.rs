//! Filesystem alias detection shared by every destructive-write entry point
//! (PDF convert, EPUB reflow/rebuild, CLI report writers).
//!
//! Two names are the "same destination" when they resolve to the same file:
//! identical spelled path, a symlink chain to the same inode, a hardlink, or
//! — for a destination that does not exist yet — a lexical spelling whose
//! canonicalized parent-plus-filename collides with another path. On Windows,
//! comparison is additionally case-folded because the filesystem is
//! case-insensitive even though the spelled paths differ.

use std::{
    fs, io,
    path::{Path, PathBuf},
};

/// Upper bound on symlink hops resolved while comparing two paths, mirroring
/// the kernel's own symlink-following limit so a hostile link chain cannot
/// turn path comparison into unbounded work.
const MAX_SYMLINK_HOPS: usize = 40;

/// Keys to reserve together before writing. A name must stay reserved even
/// when publication replaces its inode. Existing hardlinks also share a key.
/// The caller hashes these keys before using them as lock file names.
pub fn path_lock_keys(path: &Path) -> io::Result<Vec<String>> {
    let compared = comparison_path(path)?;
    let mut keys = vec![format!(
        "destination:{}",
        compared.canonical.to_string_lossy().to_lowercase()
    )];
    if let Some(id) = compared.identity {
        keys.push(format!("file-id:{}:{}", id.volume, id.index));
    }
    Ok(keys)
}

/// Returns `true` when `left` and `right` name the same filesystem
/// destination, so callers can reject destructive alias writes up front.
pub fn paths_are_aliases(left: &Path, right: &Path) -> io::Result<bool> {
    let left = comparison_path(left)?;
    let right = comparison_path(right)?;
    if left.canonical == right.canonical {
        return Ok(true);
    }
    if let (Some(a), Some(b)) = (left.identity, right.identity)
        && a == b
    {
        return Ok(true);
    }
    #[cfg(windows)]
    {
        if case_fold(&left.canonical) == case_fold(&right.canonical) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct FileIdentity {
    volume: u64,
    index: u64,
}

#[derive(Debug)]
struct Comparison {
    canonical: PathBuf,
    identity: Option<FileIdentity>,
}

fn file_identity(path: &Path, metadata: &fs::Metadata) -> Option<FileIdentity> {
    #[cfg(unix)]
    {
        let _ = path;
        use std::os::unix::fs::MetadataExt;
        Some(FileIdentity {
            volume: metadata.dev(),
            index: metadata.ino(),
        })
    }
    #[cfg(windows)]
    {
        let _ = metadata;
        use std::{mem::MaybeUninit, os::windows::io::AsRawHandle};
        use windows_sys::Win32::Storage::FileSystem::{
            BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
        };

        // Some Windows filesystems cannot provide a stable file identity.
        // Preserve that absence: synthesizing zeroes would make every pair of
        // such files compare as the same hardlink.
        let file = fs::File::open(path).ok()?;
        let mut info = MaybeUninit::<BY_HANDLE_FILE_INFORMATION>::zeroed();
        // SAFETY: `file` owns a valid handle for the duration of the call and
        // `info` points to writable storage of the exact Win32 result type.
        if unsafe { GetFileInformationByHandle(file.as_raw_handle() as _, info.as_mut_ptr()) } == 0
        {
            return None;
        }
        // SAFETY: a nonzero return initializes the complete information value.
        let info = unsafe { info.assume_init() };
        Some(FileIdentity {
            volume: u64::from(info.dwVolumeSerialNumber),
            index: (u64::from(info.nFileIndexHigh) << 32) | u64::from(info.nFileIndexLow),
        })
    }
    #[cfg(not(any(unix, windows)))]
    {
        let _ = (path, metadata);
        None
    }
}

/// Resolve a path to its canonical spelling plus, when it exists, the file
/// identity that distinguishes hardlinks from distinct files.
fn comparison_path(path: &Path) -> io::Result<Comparison> {
    let mut current = path.to_path_buf();
    for _ in 0..=MAX_SYMLINK_HOPS {
        match fs::symlink_metadata(&current) {
            Ok(metadata) if metadata.file_type().is_symlink() => {
                let target = fs::read_link(&current)?;
                current = if target.is_absolute() {
                    target
                } else {
                    current
                        .parent()
                        .unwrap_or_else(|| Path::new("."))
                        .join(target)
                };
            }
            Ok(_) => {
                let canonical = fs::canonicalize(&current)?;
                let metadata = fs::metadata(&canonical)?;
                let identity = file_identity(&canonical, &metadata);
                return Ok(Comparison {
                    canonical,
                    identity,
                });
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                // A bare file name's parent is the empty path, which
                // canonicalize rejects: it means the working directory.
                let parent = current
                    .parent()
                    .filter(|parent| !parent.as_os_str().is_empty())
                    .unwrap_or_else(|| Path::new("."));
                let file_name = current.file_name().ok_or_else(|| {
                    io::Error::new(
                        io::ErrorKind::InvalidInput,
                        format!("path has no file name: {}", path.display()),
                    )
                })?;
                // Preflight also runs before the output or database directory
                // exists. Resolve the nearest real ancestor, including any
                // symlink, without creating directories just to compare paths.
                let mut ancestor = parent;
                let mut tail = vec![file_name];
                let mut canonical = loop {
                    match fs::canonicalize(ancestor) {
                        Ok(dir) => break dir,
                        Err(err) if err.kind() == io::ErrorKind::NotFound => {
                            // Fail closed on ambiguous missing/../ paths.
                            tail.push(ancestor.file_name().ok_or(err)?);
                            ancestor = ancestor
                                .parent()
                                .filter(|p| !p.as_os_str().is_empty())
                                .unwrap_or_else(|| Path::new("."));
                        }
                        Err(err) => return Err(err),
                    }
                };
                for part in tail.into_iter().rev() {
                    canonical.push(part);
                }
                return Ok(Comparison {
                    canonical,
                    identity: None,
                });
            }
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::new(
        io::ErrorKind::InvalidInput,
        format!("too many symlinks while resolving {}", path.display()),
    ))
}

#[cfg(windows)]
fn case_fold(path: &Path) -> String {
    path.to_string_lossy().to_lowercase()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn identical_path_is_an_alias() {
        let dir = tempfile::tempdir().expect("temp dir");
        let path = dir.path().join("source.pdf");
        fs::write(&path, b"data").expect("source writes");
        assert!(paths_are_aliases(&path, &path).expect("compare"));
    }

    #[test]
    fn distinct_paths_are_not_aliases() {
        let dir = tempfile::tempdir().expect("temp dir");
        let a = dir.path().join("a.pdf");
        let b = dir.path().join("b.pdf");
        fs::write(&a, b"a").expect("a writes");
        fs::write(&b, b"b").expect("b writes");
        assert!(!paths_are_aliases(&a, &b).expect("compare"));
    }

    #[test]
    fn missing_path_and_spelled_same_path_are_aliases() {
        let dir = tempfile::tempdir().expect("temp dir");
        let missing = dir.path().join("not-yet.epub");
        assert!(paths_are_aliases(&missing, &missing).expect("compare"));
    }

    #[test]
    fn lexical_dot_aliases_are_detected_for_missing_paths() {
        let dir = tempfile::tempdir().expect("temp dir");
        let plain = dir.path().join("out.epub");
        let dotted = dir.path().join(".").join("out.epub");
        assert!(paths_are_aliases(&plain, &dotted).expect("compare"));
    }

    #[test]
    fn missing_bare_file_names_resolve_against_the_working_directory() {
        // `translate --out book.it.epub --validate-output` compared the
        // output with its `book.it.validation.json` report; both bare names
        // have an empty parent, and resolving it failed the whole run.
        let report = Path::new("bookforge-missing-report-7f3a.json");
        let output = Path::new("bookforge-missing-output-7f3a.epub");
        assert!(!paths_are_aliases(output, report).expect("compare"));
        assert!(paths_are_aliases(report, &Path::new(".").join(report)).expect("compare"));
    }

    #[cfg(unix)]
    #[test]
    fn symlink_to_missing_target_is_an_alias() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.epub");
        let alias = dir.path().join("alias.epub");
        fs::write(&source, b"source").expect("source writes");
        std::os::unix::fs::symlink(&source, &alias).expect("symlink creates");
        assert!(paths_are_aliases(&source, &alias).expect("compare"));
    }

    #[cfg(unix)]
    #[test]
    fn hardlink_aliases_are_detected() {
        let dir = tempfile::tempdir().expect("temp dir");
        let source = dir.path().join("source.pdf");
        let hardlink = dir.path().join("hardlink.pdf");
        fs::write(&source, b"data").expect("source writes");
        fs::hard_link(&source, &hardlink).expect("hardlink creates");
        assert!(paths_are_aliases(&source, &hardlink).expect("compare"));
    }

    #[cfg(unix)]
    #[test]
    fn dangling_symlink_and_its_spelled_target_are_aliases() {
        let dir = tempfile::tempdir().expect("temp dir");
        let target = dir.path().join("missing-target.epub");
        let link = dir.path().join("link.epub");
        std::os::unix::fs::symlink(&target, &link).expect("symlink creates");
        assert!(paths_are_aliases(&link, &target).expect("compare"));
    }

    #[cfg(unix)]
    #[test]
    fn alias_through_a_symlinked_parent_directory_is_detected() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::create_dir(dir.path().join("real")).expect("real dir creates");
        let plain = dir.path().join("real").join("out.epub");
        fs::write(&plain, b"source").expect("source writes");
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("alias"))
            .expect("alias dir symlink creates");

        let through_link = dir.path().join("alias").join("out.epub");
        assert!(paths_are_aliases(&plain, &through_link).expect("compare"));
    }

    #[cfg(unix)]
    #[test]
    fn missing_output_through_a_symlinked_parent_is_an_alias() {
        let dir = tempfile::tempdir().expect("temp dir");
        fs::create_dir(dir.path().join("real")).expect("real dir creates");
        let source = dir.path().join("real").join("source.epub");
        fs::write(&source, b"source").expect("source writes");
        std::os::unix::fs::symlink(dir.path().join("real"), dir.path().join("alias"))
            .expect("alias dir symlink creates");

        // The destination does not exist yet, but its canonicalized parent
        // resolves through the symlink to the directory holding the source.
        let pending_output = dir.path().join("alias").join("out.epub");
        let spelled_source = dir.path().join("real").join("out.epub");
        assert!(paths_are_aliases(&spelled_source, &pending_output).expect("compare"));
    }
}

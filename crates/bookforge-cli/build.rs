// Archive and registry builds may not have a Git checkout. Never attribute
// them to a containing workspace, or fail the build when Git is unavailable.
use std::{path::Path, process::Command};

fn git(args: &[&str]) -> Option<String> {
    let output = Command::new("git").args(args).output().ok()?;
    output
        .status
        .success()
        .then(|| String::from_utf8_lossy(&output.stdout).trim().to_owned())
}

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if !Path::new("../../.git").exists() {
        return;
    }
    for reference in [
        "HEAD".to_owned(),
        git(&["symbolic-ref", "-q", "HEAD"]).unwrap_or_default(),
    ] {
        if !reference.is_empty()
            && let Some(path) = git(&["rev-parse", "--git-path", &reference])
            && Path::new(&path).is_file()
        {
            println!("cargo:rerun-if-changed={path}");
        }
    }
    if let Some(revision) = git(&["rev-parse", "--verify", "HEAD"])
        && revision.len() >= 12
        && revision.bytes().all(|c| c.is_ascii_hexdigit())
    {
        println!("cargo:rustc-env=BOOKFORGE_REVISION={revision}");
        if let Ok(pkg_version) = std::env::var("CARGO_PKG_VERSION") {
            let short = &revision[..7];
            println!("cargo:rustc-env=BOOKFORGE_LONG_VERSION={pkg_version} ({short})");
        }
    }
}

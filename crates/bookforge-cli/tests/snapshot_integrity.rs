//! A job's saved input EPUB is checked against its recorded SHA-256 before
//! `resume`, `review` or `correct` use it. All fixtures are synthetic.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};

use assert_cmd::Command;
use bookforge_store::JobStore;
use serde_json::Value;
use tempfile::TempDir;
use zip::{ZipWriter, write::SimpleFileOptions};

struct Fixture {
    dir: TempDir,
    source: PathBuf,
    output: PathBuf,
    store: JobStore,
    job_id: String,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("source.epub");
        let output = dir.path().join("translated.epub");
        let events = dir.path().join("events.jsonl");
        build_epub(&source, "p { color: black; }");
        command(dir.path())
            .args(["translate", source.to_str().unwrap()])
            .args([
                "--provider",
                "mock",
                "--model",
                "mock-prefix-target",
                "--target",
                "Italian",
                "--qa",
                "off",
                "--ui",
                "quiet",
                "--out",
            ])
            .arg(&output)
            .arg("--progress-jsonl")
            .arg(&events)
            .assert()
            .success();
        let job_id = fs::read_to_string(events)
            .unwrap()
            .lines()
            .filter_map(|line| serde_json::from_str::<Value>(line).ok())
            .find_map(|event| event["JobCreated"]["job_id"].as_str().map(str::to_owned))
            .unwrap();
        let store = JobStore::open(dir.path().join(".bookforge/jobs.sqlite")).unwrap();
        Self {
            dir,
            source,
            output,
            store,
            job_id,
        }
    }

    fn command(&self) -> Command {
        command(self.dir.path())
    }

    fn saved_input(&self) -> PathBuf {
        let snapshot = self
            .store
            .load_job_config_snapshot(&self.job_id)
            .unwrap()
            .unwrap();
        self.dir
            .path()
            .join(snapshot.input_snapshot_path.as_ref().unwrap())
    }
}

fn command(dir: &Path) -> Command {
    let mut command = Command::cargo_bin("bookforge").unwrap();
    command.current_dir(dir).timeout(Duration::from_secs(60));
    command
}

/// A one-chapter EPUB whose text and segment IDs stay the same when only the
/// stylesheet changes.
fn build_epub(path: &Path, css: &str) {
    let mut zip = ZipWriter::new(fs::File::create(path).unwrap());
    let entries = [
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        ),
        (
            "content.opf",
            r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">snapshot-integrity</dc:identifier><dc:title>Integrity Fixture</dc:title><dc:language>en</dc:language></metadata><manifest><item id="chapter" href="chapter.xhtml" media-type="application/xhtml+xml"/><item id="style" href="style.css" media-type="text/css"/></manifest><spine><itemref idref="chapter"/></spine></package>"#,
        ),
        (
            "chapter.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>One</title><link rel="stylesheet" href="style.css"/></head><body><p>The lighthouse keeper counted seven ships before the fog rolled in.</p></body></html>"#,
        ),
        ("style.css", css),
    ];
    for (name, contents) in entries {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(contents.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

#[test]
fn snapshot_is_an_independent_copy_of_the_source() {
    let fixture = Fixture::new();
    let saved = fixture.saved_input();
    let before = fs::read(&saved).unwrap();
    build_epub(&fixture.source, "p { color: red; }");
    assert_eq!(
        fs::read(&saved).unwrap(),
        before,
        "editing the original book must not change the job's saved input"
    );
}

#[test]
fn changed_snapshot_stops_resume_review_and_correction_before_work() {
    let fixture = Fixture::new();
    let saved = fixture.saved_input();
    let original = fs::read(&saved).unwrap();
    let segment_id = fixture.store.segment_records(&fixture.job_id).unwrap()[0]
        .id
        .clone();
    // A valid EPUB with the same text and segment IDs but different assets.
    build_epub(&saved, "p { color: transparent; }");
    fixture
        .store
        .mark_segment_failed(&fixture.job_id, &segment_id, "fixture retry")
        .unwrap();
    fixture.store.mark_job_stopped(&fixture.job_id).unwrap();
    let blocks_before = fixture
        .store
        .load_block_translations(&fixture.job_id)
        .unwrap();
    let output_before = fs::read(&fixture.output).unwrap();
    let rejected_review = fixture.dir.path().join("rejected-review");

    fixture
        .command()
        .args(["review", &fixture.job_id, "--out"])
        .arg(&rejected_review)
        .assert()
        .failure()
        .stderr(predicates::str::contains("input snapshot SHA-256 mismatch"));
    fixture
        .command()
        .args([
            "correct",
            &fixture.job_id,
            "--segment",
            &segment_id,
            "--text",
            "Correzione.",
        ])
        .assert()
        .failure()
        .stderr(predicates::str::contains("input snapshot SHA-256 mismatch"));
    fixture
        .command()
        .args(["resume", &fixture.job_id, "--ui", "quiet"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("input snapshot SHA-256 mismatch"));

    assert!(!rejected_review.exists());
    assert_eq!(fs::read(&fixture.output).unwrap(), output_before);
    assert_eq!(
        fixture
            .store
            .load_block_translations(&fixture.job_id)
            .unwrap(),
        blocks_before
    );
    assert_eq!(
        fixture
            .store
            .get_job(&fixture.job_id)
            .unwrap()
            .unwrap()
            .status,
        "stopped"
    );

    // Restoring the exact saved input makes the checkpoints usable again.
    fs::write(&saved, original).unwrap();
    fixture
        .command()
        .args(["resume", &fixture.job_id, "--ui", "quiet"])
        .assert()
        .success();
}

#[test]
fn job_row_hash_is_checked_when_the_run_snapshot_has_none() {
    let fixture = Fixture::new();
    let mut snapshot = fixture
        .store
        .load_job_config_snapshot(&fixture.job_id)
        .unwrap()
        .unwrap();
    let saved = fixture.saved_input();
    let hash = snapshot.input_sha256.take().unwrap();
    fixture
        .store
        .update_job_config_snapshot(&fixture.job_id, &snapshot)
        .unwrap();
    fixture
        .store
        .update_job_input_snapshot(&fixture.job_id, &saved, &hash)
        .unwrap();
    assert!(
        fixture
            .store
            .get_job(&fixture.job_id)
            .unwrap()
            .unwrap()
            .input_sha256
            .is_some()
    );
    fixture
        .command()
        .args(["review", &fixture.job_id])
        .assert()
        .success();
    build_epub(&saved, "p { color: transparent; }");
    fixture
        .command()
        .args(["review", &fixture.job_id])
        .assert()
        .failure()
        .stderr(predicates::str::contains("input snapshot SHA-256 mismatch"));
}

#[test]
fn translate_rejects_aliases_before_opening_logs_or_creating_a_job() {
    let dir = tempfile::tempdir().unwrap();
    let source = dir.path().join("input.epub");
    build_epub(&source, "");
    let original = fs::read(&source).unwrap();
    fs::hard_link(&source, dir.path().join("linked.epub")).unwrap();
    for (out, log) in [
        ("./input.epub", "new.jsonl"),
        ("out.epub", "input.epub"),
        ("linked.epub", "new.jsonl"),
        ("out.epub", "out.report.json"),
        ("out.epub", "out.validation.json"),
        ("out.epub", "./out.epub"),
        ("out.epub", ".bookforge/jobs.sqlite"),
        ("out.epub", ".bookforge/jobs.sqlite-wal"),
        ("new/book.epub", "new/book.report.md"),
    ] {
        command(dir.path())
            .args([
                "translate",
                "input.epub",
                "--provider",
                "mock",
                "--target",
                "it",
                "--out",
                out,
                "--progress-jsonl",
                log,
                "--ui",
                "quiet",
            ])
            .assert()
            .failure();
        assert_eq!(fs::read(&source).unwrap(), original);
        for unused in [
            "new.jsonl",
            ".bookforge/jobs.sqlite",
            "out.epub",
            "new/book.epub",
        ] {
            assert!(!dir.path().join(unused).exists(), "unexpected {unused}");
        }
    }
}

#[test]
fn resume_protects_the_snapshot_and_original_before_opening_progress() {
    let fixture = Fixture::new();
    let saved = fixture.saved_input();
    let bytes = fs::read(&saved).unwrap();
    let output = fs::read(&fixture.output).unwrap();
    for (option, path) in [
        ("--output", &saved),
        ("--output", &fixture.source),
        ("--progress-jsonl", &saved),
        ("--progress-jsonl", &fixture.output),
    ] {
        fixture
            .command()
            .args(["resume", &fixture.job_id, "--ui", "quiet", option])
            .arg(path)
            .assert()
            .failure();
        assert_eq!(fs::read(&saved).unwrap(), bytes);
        assert_eq!(fs::read(&fixture.source).unwrap(), bytes);
        assert_eq!(fs::read(&fixture.output).unwrap(), output);
        let job = fixture.store.get_job(&fixture.job_id).unwrap().unwrap();
        assert_eq!(job.status, "succeeded");
        assert_eq!(job.output_path, fixture.output);
    }
}

#[test]
#[cfg(unix)]
fn fresh_paths_below_a_symlink_are_checked_without_creating_the_destination() {
    let dir = tempfile::tempdir().unwrap();
    build_epub(&dir.path().join("input.epub"), "");
    std::os::unix::fs::symlink(dir.path(), dir.path().join("alias")).unwrap();
    command(dir.path())
        .args([
            "translate",
            "input.epub",
            "--provider",
            "mock",
            "--target",
            "it",
            "--out",
            "missing/new/book.epub",
            "--progress-jsonl",
            "alias/missing/new/book.report.json",
        ])
        .assert()
        .failure();
    assert!(!dir.path().join("missing").exists());
    assert!(!dir.path().join(".bookforge").exists());
}

#[test]
fn checking_a_job_never_creates_a_store_or_restarts_a_worker() {
    let empty = tempfile::tempdir().unwrap();
    command(empty.path())
        .args(["resume", "unknown", "--check"])
        .assert()
        .failure();
    assert!(!empty.path().join(".bookforge").exists());

    let fixture = Fixture::new();
    let events = fixture.dir.path().join("events.jsonl");
    let before = fs::read(&events).unwrap();
    fixture.store.mark_job_stopped(&fixture.job_id).unwrap();
    fixture
        .command()
        .args(["resume", &fixture.job_id, "--check"])
        .assert()
        .success()
        .stdout(predicates::str::contains("marker schema"));
    assert_eq!(fs::read(events).unwrap(), before);
    assert_eq!(
        fixture
            .store
            .get_job(&fixture.job_id)
            .unwrap()
            .unwrap()
            .status,
        "stopped"
    );
}

#[test]
fn incompatible_jobs_keep_their_errors_edits_and_outputs_across_entry_points() {
    let f = Fixture::new();
    let segment = f.store.segment_records(&f.job_id).unwrap().remove(0).id;
    let mut snapshot = f
        .store
        .load_job_config_snapshot(&f.job_id)
        .unwrap()
        .unwrap();
    snapshot.finalize.producer = None;
    snapshot.cache_namespace = "older-version".to_owned();
    f.store
        .update_job_config_snapshot(&f.job_id, &snapshot)
        .unwrap();
    f.store
        .mark_segment_failed(&f.job_id, &segment, "keep this diagnostic")
        .unwrap();
    f.store.mark_job_stopped(&f.job_id).unwrap();
    let original = fs::read(&f.output).unwrap();
    for args in [
        vec!["resume", &f.job_id, "--check"],
        vec!["resume", &f.job_id],
        vec!["retry", &f.job_id, "--only", "failed"],
        vec![
            "correct",
            &f.job_id,
            "--segment",
            &segment,
            "--text",
            "Changed",
        ],
        vec!["review", &f.job_id, "--out", "rejected"],
    ] {
        f.command()
            .args(args)
            .assert()
            .failure()
            .stderr(predicates::str::contains("cache namespace mismatch"));
        let row = f.store.segment_records(&f.job_id).unwrap().remove(0);
        assert_eq!(row.status, "failed");
        assert_eq!(row.error.as_deref(), Some("keep this diagnostic"));
        assert_eq!(
            f.store.get_job(&f.job_id).unwrap().unwrap().status,
            "stopped"
        );
        assert_eq!(fs::read(&f.output).unwrap(), original);
    }
}

#[test]
fn simultaneous_cli_edits_survive_in_the_same_epub_and_report() {
    use std::{io::Read, sync::Barrier};
    let f = Fixture::new();
    let rows = f.store.segment_records(&f.job_id).unwrap();
    assert_eq!(rows.len(), 2);
    let start = Barrier::new(rows.len());
    std::thread::scope(|scope| {
        for (index, row) in rows.iter().enumerate() {
            let mut cmd = f.command();
            let start = &start;
            let changes = f.store.load_block_translations(&f.job_id).unwrap().into_iter()
                .filter(|block| block.segment_id == row.id)
                .map(|block| serde_json::json!({"block_id": block.block_id, "text": format!("Revised passage {index}")}))
                .collect::<Vec<_>>();
            let path = f.dir.path().join(format!("edit-{index}.json"));
            fs::write(
                &path,
                serde_json::to_vec(&serde_json::json!({"blocks": changes})).unwrap(),
            )
            .unwrap();
            cmd.args(["correct", &f.job_id, "--segment", &row.id, "--from-file"])
                .arg(path);
            scope.spawn(move || {
                start.wait();
                cmd.assert().success();
            });
        }
    });
    let mut zip = zip::ZipArchive::new(fs::File::open(&f.output).unwrap()).unwrap();
    let mut contents = String::new();
    for file in ["content.opf", "chapter.xhtml"] {
        zip.by_name(file)
            .unwrap()
            .read_to_string(&mut contents)
            .unwrap();
    }
    for i in 0..rows.len() {
        assert!(
            contents.contains(&format!("Revised passage {i}")),
            "{contents}"
        );
    }
    let report: Value =
        serde_json::from_slice(&fs::read(f.dir.path().join("translated.report.json")).unwrap())
            .unwrap();
    assert_eq!(report["corrected_segments"], 2);
}

#[test]
fn a_stopped_job_keeps_draft_edits_until_resume() {
    let f = Fixture::new();
    let segment = f.store.segment_records(&f.job_id).unwrap().remove(0).id;
    let original = fs::read(&f.output).unwrap();
    f.store.mark_job_stopped(&f.job_id).unwrap();
    f.command()
        .args([
            "correct",
            &f.job_id,
            "--segment",
            &segment,
            "--text",
            "Draft title",
        ])
        .assert()
        .success()
        .stdout(predicates::str::contains("Draft correction saved"));
    assert_eq!(
        f.store.get_job(&f.job_id).unwrap().unwrap().status,
        "stopped"
    );
    assert!(
        f.store
            .translation_is_human_corrected(&f.job_id, &segment)
            .unwrap()
    );
    assert_eq!(fs::read(&f.output).unwrap(), original);
    f.command()
        .args(["resume", &f.job_id, "--ui", "quiet"])
        .assert()
        .success();
    assert_ne!(fs::read(&f.output).unwrap(), original);
}

#[test]
fn second_job_cannot_claim_a_previous_export_even_if_the_epub_was_moved() {
    let f = Fixture::new();
    let report = f.dir.path().join("translated.report.json");
    let previous = fs::read(&report).unwrap();
    let run = || {
        f.command()
            .args([
                "translate",
                "source.epub",
                "--target",
                "it",
                "--provider",
                "mock",
                "--out",
                "translated.epub",
                "--progress-jsonl",
                "second.log",
            ])
            .assert()
            .failure();
        assert!(!f.dir.path().join("second.log").exists());
        assert_eq!(f.store.list_job_ids().unwrap(), vec![f.job_id.clone()]);
    };
    run();
    assert_eq!(fs::read(&report).unwrap(), previous);
    for filename in [
        "translated.epub",
        "translated.report.json",
        "translated.report.md",
    ] {
        fs::rename(
            f.dir.path().join(filename),
            f.dir.path().join(format!("old-{filename}")),
        )
        .unwrap();
    }
    run();
}

#[test]
fn strict_resume_without_epubcheck_preserves_the_published_generation() {
    let f = Fixture::new();
    let paths = [
        &f.output,
        &f.dir.path().join("translated.report.json"),
        &f.dir.path().join("translated.report.md"),
    ];
    let previous = paths.map(|p| fs::read(p).unwrap());
    f.command()
        .env(
            "BOOKFORGE_EPUBCHECK",
            f.dir.path().join("missing-validator"),
        )
        .args(["resume", &f.job_id, "--ui", "quiet", "--strict-epubcheck"])
        .assert()
        .failure()
        .stderr(predicates::str::contains("failed validation"));
    assert_eq!(paths.map(|p| fs::read(p).unwrap()), previous);
    assert_eq!(
        f.store.get_job(&f.job_id).unwrap().unwrap().status,
        "failed"
    );
}

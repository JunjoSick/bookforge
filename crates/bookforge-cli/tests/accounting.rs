//! End-to-end loopback tests for the durable wire-attempt accounting ledger.
//! All HTTP servers bind to 127.0.0.1 and use dummy non-secret credentials.

use std::{
    fs,
    io::{Read, Write},
    net::{TcpListener, TcpStream},
    path::Path,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::Duration,
};

use assert_cmd::Command;
use bookforge_store::{JobStore, TranslationAttemptPhase};
use serde_json::{Value, json};
use zip::{ZipWriter, write::SimpleFileOptions};

fn command(dir: &Path) -> Command {
    let mut cmd = Command::cargo_bin("bookforge").unwrap();
    cmd.current_dir(dir)
        .env("NO_PROXY", "*")
        .env("BOOKFORGE_EPUBCHECK", "/nonexistent")
        .timeout(Duration::from_secs(60));
    cmd
}

fn build_multi_segment_epub(path: &Path) {
    let mut zip = ZipWriter::new(fs::File::create(path).unwrap());
    let entries = [
        ("mimetype", "application/epub+zip"),
        (
            "META-INF/container.xml",
            r#"<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container"><rootfiles><rootfile full-path="content.opf" media-type="application/oebps-package+xml"/></rootfiles></container>"#,
        ),
        (
            "content.opf",
            r#"<package xmlns="http://www.idpf.org/2007/opf" version="3.0" unique-identifier="uid"><metadata xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:identifier id="uid">ledger-fixture</dc:identifier><dc:title>Ledger Fixture</dc:title><dc:language>en</dc:language></metadata><manifest><item id="ch1" href="ch1.xhtml" media-type="application/xhtml+xml"/><item id="ch2" href="ch2.xhtml" media-type="application/xhtml+xml"/></manifest><spine><itemref idref="ch1"/><itemref idref="ch2"/></spine></package>"#,
        ),
        (
            "ch1.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter One</title></head><body><p>The lantern flickered beside the wooden pier while harbor bells rang.</p><p>A small sailboat drifted past the breakwater under pale silver clouds.</p></body></html>"#,
        ),
        (
            "ch2.xhtml",
            r#"<html xmlns="http://www.w3.org/1999/xhtml"><head><title>Chapter Two</title></head><body><p>At dawn the travelers walked along the sandy path toward the hills.</p></body></html>"#,
        ),
    ];
    for (name, contents) in entries {
        zip.start_file(name, SimpleFileOptions::default()).unwrap();
        zip.write_all(contents.as_bytes()).unwrap();
    }
    zip.finish().unwrap();
}

struct LoopbackServer {
    port: u16,
    calls: Arc<Mutex<Vec<(String, u16)>>>,
    stop: Arc<AtomicBool>,
    handle: Option<thread::JoinHandle<()>>,
}

impl LoopbackServer {
    fn start(rate_limit_first: bool, prompt_tokens: u64, completion_tokens: u64) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let calls = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let calls_bg = calls.clone();
        let stop_bg = stop.clone();

        let handle = thread::spawn(move || {
            while !stop_bg.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((stream, _)) => {
                        handle_connection(
                            stream,
                            &calls_bg,
                            rate_limit_first,
                            prompt_tokens,
                            completion_tokens,
                        );
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::WouldBlock => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    Err(_) => break,
                }
            }
        });

        Self {
            port,
            calls,
            stop,
            handle: Some(handle),
        }
    }

    fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    fn calls(&self) -> Vec<(String, u16)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

fn read_http_request(stream: &mut TcpStream) -> Option<Vec<u8>> {
    stream.set_nonblocking(false).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(5))).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let header_end;
    loop {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            return None;
        }
        buf.extend_from_slice(&chunk[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            header_end = pos + 4;
            break;
        }
    }
    let headers = String::from_utf8_lossy(&buf[..header_end]);
    let content_length = headers
        .lines()
        .find_map(|line| {
            let (name, val) = line.split_once(':')?;
            name.eq_ignore_ascii_case("content-length")
                .then(|| val.trim().parse::<usize>().ok())
                .flatten()
        })
        .unwrap_or(0);
    while buf.len() < header_end + content_length {
        let n = stream.read(&mut chunk).ok()?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&chunk[..n]);
    }
    Some(buf[header_end..header_end + content_length].to_vec())
}

fn extract_items_from_prompt(prompt: &str) -> Vec<Value> {
    for (idx, ch) in prompt.char_indices() {
        if ch != '[' {
            continue;
        }
        let mut deserializer =
            serde_json::Deserializer::from_str(&prompt[idx..]).into_iter::<Value>();
        if let Some(Ok(Value::Array(items))) = deserializer.next()
            && !items.is_empty()
            && items.iter().all(|v| {
                v.as_object().is_some_and(|obj| {
                    obj.contains_key("id")
                        && (obj.contains_key("text") || obj.contains_key("source"))
                })
            })
        {
            return items;
        }
    }
    Vec::new()
}

fn handle_connection(
    mut stream: TcpStream,
    calls: &Arc<Mutex<Vec<(String, u16)>>>,
    rate_limit_first: bool,
    prompt_tokens: u64,
    completion_tokens: u64,
) {
    let Some(body_bytes) = read_http_request(&mut stream) else {
        return;
    };
    let req: Value = serde_json::from_slice(&body_bytes).unwrap();
    let user_msg = req["messages"]
        .as_array()
        .and_then(|arr| arr.last())
        .and_then(|msg| msg["content"].as_str())
        .unwrap_or("");
    let items = extract_items_from_prompt(user_msg);
    let is_review = items
        .first()
        .and_then(|item| item.as_object())
        .is_some_and(|obj| obj.contains_key("source"));
    let kind = if is_review { "review" } else { "primary" }.to_string();

    let status_code = {
        let mut guard = calls.lock().unwrap();
        let code = if rate_limit_first && guard.is_empty() {
            429
        } else {
            200
        };
        guard.push((kind, code));
        code
    };

    let response_body = if status_code == 429 {
        // Deliberately include a canary string in the error body to verify raw
        // provider bodies are never persisted verbatim into translation_attempts.
        json!({"error": {"message": "fixture rate limit canary_body_secret_98765"}}).to_string()
    } else if is_review {
        let reviews: Vec<Value> = items
            .iter()
            .map(|item| {
                json!({
                    "id": item["id"].as_str().unwrap(),
                    "verdict": "pass",
                    "issues": []
                })
            })
            .collect();
        let content = json!({"reviews": reviews, "items": reviews}).to_string();
        json!({
            "choices": [{"message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": completion_tokens, "total_tokens": prompt_tokens + completion_tokens}
        })
        .to_string()
    } else {
        let translations: Vec<Value> = items
            .iter()
            .map(|item| {
                let text = item["text"].as_str().unwrap_or("");
                json!({
                    "id": item["id"].as_str().unwrap(),
                    "translation": format!("[it] {text}")
                })
            })
            .collect();
        let content = json!({"items": translations}).to_string();
        json!({
            "choices": [{"message": {"role": "assistant", "content": content}, "finish_reason": "stop"}],
            "usage": {"prompt_tokens": prompt_tokens, "completion_tokens": completion_tokens, "total_tokens": prompt_tokens + completion_tokens}
        })
        .to_string()
    };

    let status_line = if status_code == 429 {
        "HTTP/1.1 429 Too Many Requests"
    } else {
        "HTTP/1.1 200 OK"
    };
    let retry_header = if status_code == 429 {
        "Retry-After: 0\r\n"
    } else {
        ""
    };
    let http = format!(
        "{status_line}\r\n{retry_header}Content-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
        response_body.len(),
        response_body
    );
    let _ = stream.write_all(http.as_bytes());
}

fn job_id_from_events(events_path: &Path) -> String {
    fs::read_to_string(events_path)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<Value>(line).ok())
        .find_map(|event| event["JobCreated"]["job_id"].as_str().map(str::to_owned))
        .expect("JobCreated event must be recorded")
}

#[test]
fn loopback_ledger_reconciles_retries_qa_pricing_and_zero_charge_cache_hits() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.epub");
    build_multi_segment_epub(&input);

    // Custom pricing catalog so we verify both priced and unpriced accounting.
    let pricing_path = dir.path().join("pricing.json");
    fs::write(
        &pricing_path,
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "updated_at": "2026-12-17",
            "providers": {
                "openai-compatible": {
                    "models": {
                        "priced-model": {
                            "input_per_million_usd": 1.0,
                            "output_per_million_usd": 2.0
                        }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    let server = LoopbackServer::start(true, 100, 50);
    let output1 = dir.path().join("run1.epub");
    let events1 = dir.path().join("run1.jsonl");
    let secret_canary = "sk-test-secret-canary-do-not-persist";

    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", secret_canary)
        .env("BOOKFORGE_PRICING_PATH", &pricing_path)
        .args([
            "translate",
            input.to_str().unwrap(),
            "--source",
            "en",
            "--target",
            "it",
            "--provider",
            "openai-compatible",
            "--base-url",
            &server.base_url(),
            "--model",
            "priced-model",
            "--api-key-env",
            "BOOKFORGE_TEST_API_KEY",
            "--profile",
            "balanced",
            "--compact-prompts=true",
            "--context-window",
            "0",
            "--concurrency",
            "1",
            "--adaptive-concurrency=false",
            "--provider-max-attempts",
            "2",
            "--max-attempts",
            "1",
            "--qa",
            "all",
            "--ui",
            "quiet",
            "--out",
            output1.to_str().unwrap(),
            "--progress-jsonl",
            events1.to_str().unwrap(),
        ])
        .assert()
        .success();

    let http_calls = server.calls();
    assert!(
        http_calls.len() >= 3,
        "expected 429 + primary + review calls, got {http_calls:?}"
    );
    assert_eq!(http_calls[0], ("primary".to_string(), 429));
    let expected_sends = http_calls.len();
    let expected_ok = http_calls.iter().filter(|(_, code)| *code == 200).count();
    let expected_qa = http_calls
        .iter()
        .filter(|(kind, code)| kind == "review" && *code == 200)
        .count();
    assert!(expected_qa >= 1, "expected at least one QA review send");

    let job1_id = job_id_from_events(&events1);
    let store = JobStore::open(dir.path().join(".bookforge/jobs.sqlite")).unwrap();
    let attempts = store.translation_attempts(&job1_id, None, None).unwrap();
    assert_eq!(
        attempts.len(),
        expected_sends,
        "ledger rows must match exact HTTP wire sends"
    );
    assert_eq!(attempts[0].outcome, "failure");
    assert_eq!(attempts[0].http_status, Some(429));
    assert!(!attempts[0].billing_unknown);
    assert_eq!(attempts[1].outcome, "success");
    assert_eq!(attempts[1].http_status, Some(200));
    assert_eq!(attempts[1].retry_reason.as_deref(), Some("rate_limit_429"));
    assert_eq!(
        store
            .translation_attempts(&job1_id, None, Some(TranslationAttemptPhase::Qa))
            .unwrap()
            .len(),
        expected_qa
    );

    // Verify no secret API key, raw error body canary, or book prose leaked into the ledger.
    for row in &attempts {
        let serialized = format!("{row:?}");
        assert!(!serialized.contains(secret_canary));
        assert!(!serialized.contains("canary_body_secret_98765"));
        assert!(!serialized.contains("lantern flickered"));
        assert!(!serialized.contains("sailboat drifted"));
    }

    // Verify ledger summary and JSON report reconciliation.
    let ledger = store.job_attempt_ledger_summary(&job1_id).unwrap();
    assert_eq!(ledger.actual_sends, expected_sends);
    assert_eq!(ledger.completed_calls, expected_ok);
    assert_eq!(ledger.failed_calls, 1);
    assert_eq!(ledger.rate_limited_calls, 1);
    assert_eq!(ledger.input_tokens, expected_ok as u64 * 100);
    assert_eq!(ledger.output_tokens, expected_ok as u64 * 50);
    assert!(!ledger.has_unpriced_or_incomplete_calls);
    // Each 200 call: 100 * $1/1M + 50 * $2/1M = $0.0002.
    let expected_cost = expected_ok as f64 * 0.0002;
    assert!((ledger.known_cost_usd.unwrap() - expected_cost).abs() < 1e-9);

    let report1: Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("run1.report.json")).unwrap())
            .unwrap();
    assert_eq!(
        report1["attempt_ledger"]["actual_sends"].as_u64(),
        Some(expected_sends as u64)
    );
    assert_eq!(
        report1["attempt_ledger"]["completed_calls"].as_u64(),
        Some(expected_ok as u64)
    );
    assert_eq!(
        report1["attempt_ledger"]["rate_limited_calls"].as_u64(),
        Some(1)
    );
    assert_eq!(
        report1["attempt_ledger"]["input_tokens"].as_u64(),
        Some(expected_ok as u64 * 100)
    );
    assert_eq!(
        report1["attempt_ledger"]["has_unknown_billing"].as_bool(),
        Some(false)
    );

    // Second run with the same model and QA off must hit cache with 0 wire sends and 0 ledger rows.
    let calls_before_cache_run = server.calls().len();
    let output2 = dir.path().join("run2.epub");
    let events2 = dir.path().join("run2.jsonl");
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", secret_canary)
        .env("BOOKFORGE_PRICING_PATH", &pricing_path)
        .args([
            "translate",
            input.to_str().unwrap(),
            "--source",
            "en",
            "--target",
            "it",
            "--provider",
            "openai-compatible",
            "--base-url",
            &server.base_url(),
            "--model",
            "priced-model",
            "--api-key-env",
            "BOOKFORGE_TEST_API_KEY",
            "--profile",
            "balanced",
            "--compact-prompts=true",
            "--context-window",
            "0",
            "--concurrency",
            "1",
            "--adaptive-concurrency=false",
            "--qa",
            "off",
            "--ui",
            "quiet",
            "--out",
            output2.to_str().unwrap(),
            "--progress-jsonl",
            events2.to_str().unwrap(),
        ])
        .assert()
        .success();

    assert_eq!(
        server.calls().len(),
        calls_before_cache_run,
        "100% cache hit run must send zero HTTP requests"
    );
    let job2_id = job_id_from_events(&events2);
    assert!(
        store
            .translation_attempts(&job2_id, None, None)
            .unwrap()
            .is_empty(),
        "cache-hit job must record zero ledger rows"
    );
    let report2: Value =
        serde_json::from_str(&fs::read_to_string(dir.path().join("run2.report.json")).unwrap())
            .unwrap();
    assert_eq!(report2["attempt_ledger"]["actual_sends"].as_u64(), Some(0));
    assert!(report2["cached_segments"].as_u64().unwrap() > 0);

    // Third run with an unpriced model preserves cost as unknown (never fabricates $0).
    let output3 = dir.path().join("run3.epub");
    let events3 = dir.path().join("run3.jsonl");
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", secret_canary)
        .env("BOOKFORGE_PRICING_PATH", &pricing_path)
        .args([
            "translate",
            input.to_str().unwrap(),
            "--source",
            "en",
            "--target",
            "it",
            "--provider",
            "openai-compatible",
            "--base-url",
            &server.base_url(),
            "--model",
            "unpriced-custom-model",
            "--api-key-env",
            "BOOKFORGE_TEST_API_KEY",
            "--profile",
            "balanced",
            "--compact-prompts=true",
            "--context-window",
            "0",
            "--concurrency",
            "1",
            "--adaptive-concurrency=false",
            "--qa",
            "off",
            "--ui",
            "quiet",
            "--out",
            output3.to_str().unwrap(),
            "--progress-jsonl",
            events3.to_str().unwrap(),
        ])
        .assert()
        .success();

    let job3_id = job_id_from_events(&events3);
    let ledger3 = store.job_attempt_ledger_summary(&job3_id).unwrap();
    assert!(ledger3.actual_sends > 0);
    assert_eq!(ledger3.known_cost_usd, None);
    assert!(ledger3.has_unpriced_or_incomplete_calls);
    assert_eq!(
        ledger3.unpriced_or_incomplete_calls,
        ledger3.completed_calls
    );

    // Status command prints the attempt ledger section without crashing.
    let status_out = command(dir.path())
        .args(["status", &job1_id])
        .assert()
        .success()
        .get_output()
        .stdout
        .clone();
    let status_text = String::from_utf8_lossy(&status_out);
    assert!(status_text.contains("Attempt ledger (lifetime wire sends):"));
    assert!(status_text.contains("429: 1"));
}

#[test]
fn ledger_records_fallback_double_check_and_resume_invocations() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.epub");
    build_multi_segment_epub(&input);
    let output = dir.path().join("out.epub");
    let events = dir.path().join("events.jsonl");

    // Primary mock-malformed-json fails segments -> fallback mock-prefix-target repairs ->
    // double-check audits -> every phase is attributed in translation_attempts.
    command(dir.path())
        .args([
            "translate",
            input.to_str().unwrap(),
            "--provider",
            "mock",
            "--model",
            "mock-malformed-json",
            "--target",
            "Italian",
            "--profile",
            "balanced",
            "--context-window",
            "0",
            "--max-attempts",
            "1",
            "--fallback-provider",
            "mock",
            "--fallback-model",
            "mock-prefix-target",
            "--fallback-only",
            "failed-and-needs-review",
            "--qa",
            "all",
            "--double-check",
            "full",
            "--double-check-provider",
            "mock",
            "--double-check-model",
            "mock-prefix-target",
            "--ui",
            "quiet",
            "--out",
            output.to_str().unwrap(),
            "--progress-jsonl",
            events.to_str().unwrap(),
        ])
        .assert()
        .success();

    let job_id = job_id_from_events(&events);
    let store = JobStore::open(dir.path().join(".bookforge/jobs.sqlite")).unwrap();
    let primary = store
        .translation_attempts(&job_id, None, Some(TranslationAttemptPhase::Primary))
        .unwrap();
    let fallback = store
        .translation_attempts(&job_id, None, Some(TranslationAttemptPhase::Fallback))
        .unwrap();
    let double_check = store
        .translation_attempts(&job_id, None, Some(TranslationAttemptPhase::DoubleCheck))
        .unwrap();
    let all = store.translation_attempts(&job_id, None, None).unwrap();

    assert!(!primary.is_empty(), "expected primary attempts");
    assert!(!fallback.is_empty(), "expected fallback attempts");
    assert!(!double_check.is_empty(), "expected double-check attempts");
    assert!(
        all.len() >= primary.len() + fallback.len() + double_check.len(),
        "all attempts must cover primary, repair/qa, fallback, and double-check"
    );
    assert!(
        all.iter().all(|row| row.invocation_id.is_some()),
        "every wire attempt must record its invocation_id"
    );
}

#[test]
fn max_job_requests_caps_malformed_json_fanout_and_persists_across_resume() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.epub");
    build_multi_segment_epub(&input);
    let output = dir.path().join("out.epub");
    let events = dir.path().join("events.jsonl");

    // Without a whole-job request cap, mock-malformed-json fans out across
    // batch splits, retries, and repair passes into 20+ calls.
    command(dir.path())
        .args([
            "translate",
            input.to_str().unwrap(),
            "--provider",
            "mock",
            "--model",
            "mock-malformed-json",
            "--target",
            "Italian",
            "--profile",
            "balanced",
            "--context-window",
            "0",
            "--concurrency",
            "2",
            "--adaptive-concurrency=false",
            "--qa",
            "off",
            "--max-job-requests",
            "3",
            "--ui",
            "quiet",
            "--out",
            output.to_str().unwrap(),
            "--progress-jsonl",
            events.to_str().unwrap(),
        ])
        .assert()
        .code(1);

    let job_id = job_id_from_events(&events);
    let store = JobStore::open(dir.path().join(".bookforge/jobs.sqlite")).unwrap();
    let job = store.get_job(&job_id).unwrap().unwrap();
    assert_eq!(job.status, "stopped");
    assert!(
        !output.exists(),
        "budget-stopped run must not publish an incomplete EPUB"
    );
    assert_eq!(
        store
            .translation_attempts(&job_id, None, None)
            .unwrap()
            .len(),
        3,
        "must stop at exact whole-job request ceiling"
    );
    let event_text = fs::read_to_string(&events).unwrap();
    assert!(
        event_text.contains("job_budget_exceeded"),
        "events log must record job_budget_exceeded warning"
    );

    // Resuming without raising the cap must send 0 additional requests.
    command(dir.path())
        .args(["resume", &job_id, "--ui", "quiet"])
        .assert()
        .code(1);
    assert_eq!(
        store
            .translation_attempts(&job_id, None, None)
            .unwrap()
            .len(),
        3,
        "resuming at the same cap must send zero additional requests"
    );
    assert_eq!(store.get_job(&job_id).unwrap().unwrap().status, "stopped");

    // Raising the cap on resume allows at most the incremental headroom (5 total).
    command(dir.path())
        .args([
            "resume",
            &job_id,
            "--max-job-requests",
            "5",
            "--ui",
            "quiet",
        ])
        .assert()
        .code(1);
    assert_eq!(
        store
            .translation_attempts(&job_id, None, None)
            .unwrap()
            .len(),
        5,
        "cumulative request cap across translate + resume must stop at 5"
    );
    assert_eq!(store.get_job(&job_id).unwrap().unwrap().status, "stopped");
}

#[test]
fn max_job_requests_stops_under_concurrency_and_completes_when_raised_on_resume() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.epub");
    build_multi_segment_epub(&input);
    let server = LoopbackServer::start(false, 100, 50);
    let output = dir.path().join("book.epub");
    let events = dir.path().join("events.jsonl");

    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .args([
            "translate",
            input.to_str().unwrap(),
            "--source",
            "en",
            "--target",
            "it",
            "--provider",
            "openai-compatible",
            "--base-url",
            &server.base_url(),
            "--model",
            "test-model",
            "--api-key-env",
            "BOOKFORGE_TEST_API_KEY",
            "--profile",
            "balanced",
            "--compact-prompts=true",
            "--context-window",
            "0",
            "--batch-max-items",
            "1",
            "--concurrency",
            "2",
            "--adaptive-concurrency=false",
            "--qa",
            "off",
            "--max-job-requests",
            "1",
            "--ui",
            "quiet",
            "--out",
            output.to_str().unwrap(),
            "--progress-jsonl",
            events.to_str().unwrap(),
        ])
        .assert()
        .code(1);

    assert_eq!(
        server.calls().len(),
        1,
        "concurrent workers must not exceed --max-job-requests 1"
    );
    let job_id = job_id_from_events(&events);
    let store = JobStore::open(dir.path().join(".bookforge/jobs.sqlite")).unwrap();
    assert_eq!(store.get_job(&job_id).unwrap().unwrap().status, "stopped");
    assert!(!output.exists());

    // Resume without raising cap sends 0 requests.
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .args(["resume", &job_id, "--ui", "quiet"])
        .assert()
        .code(1);
    assert_eq!(server.calls().len(), 1);

    // Resume with raised cap finishes the remaining segments and publishes the EPUB.
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .args([
            "resume",
            &job_id,
            "--max-job-requests",
            "10",
            "--ui",
            "quiet",
        ])
        .assert()
        .success();

    assert!(output.exists(), "resumed job must publish output EPUB");
    assert_eq!(store.get_job(&job_id).unwrap().unwrap().status, "succeeded");
    let total_calls = server.calls().len();
    assert!((3..=10).contains(&total_calls));
    assert_eq!(
        store
            .translation_attempts(&job_id, None, None)
            .unwrap()
            .len(),
        total_calls
    );
    // Distinct invocation IDs recorded across initial translate and resume.
    let invocations: std::collections::BTreeSet<_> = store
        .translation_attempts(&job_id, None, None)
        .unwrap()
        .into_iter()
        .filter_map(|row| row.invocation_id)
        .collect();
    assert!(
        invocations.len() >= 2,
        "expected separate invocation_id per CLI run, got {invocations:?}"
    );
}

#[test]
fn max_job_tokens_and_cost_usd_enforce_caps_and_fail_closed_on_unpriced() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("input.epub");
    build_multi_segment_epub(&input);

    let pricing_path = dir.path().join("pricing.json");
    fs::write(
        &pricing_path,
        serde_json::to_string_pretty(&json!({
            "schema_version": 1,
            "updated_at": "2026-12-17",
            "providers": {
                "openai-compatible": {
                    "models": {
                        "priced-model": {
                            "input_per_million_usd": 1.0,
                            "output_per_million_usd": 2.0
                        }
                    }
                }
            }
        }))
        .unwrap(),
    )
    .unwrap();

    // 1. Invalid CLI values are rejected upfront by clap (exit code 2).
    for bad_args in [
        vec!["--max-job-requests", "0"],
        vec!["--max-job-tokens", "0"],
        vec!["--max-job-cost-usd", "0"],
        vec!["--max-job-cost-usd", "-1.5"],
    ] {
        command(dir.path())
            .args(["translate", input.to_str().unwrap(), "--target", "it"])
            .args(&bad_args)
            .assert()
            .code(2);
    }

    // 2. --max-job-cost-usd fails closed on an unpriced model with ZERO wire sends.
    let unpriced_server = LoopbackServer::start(false, 100, 50);
    let unpriced_out = dir.path().join("unpriced.epub");
    let unpriced_events = dir.path().join("unpriced.jsonl");
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .env("BOOKFORGE_PRICING_PATH", &pricing_path)
        .args([
            "translate",
            input.to_str().unwrap(),
            "--source",
            "en",
            "--target",
            "it",
            "--provider",
            "openai-compatible",
            "--base-url",
            &unpriced_server.base_url(),
            "--model",
            "unpriced-custom-model",
            "--api-key-env",
            "BOOKFORGE_TEST_API_KEY",
            "--profile",
            "balanced",
            "--context-window",
            "0",
            "--qa",
            "off",
            "--max-job-cost-usd",
            "1.00",
            "--ui",
            "quiet",
            "--out",
            unpriced_out.to_str().unwrap(),
            "--progress-jsonl",
            unpriced_events.to_str().unwrap(),
        ])
        .assert()
        .code(1);

    assert_eq!(
        unpriced_server.calls().len(),
        0,
        "--max-job-cost-usd on unpriced model must fail closed before sending"
    );
    let unpriced_job_id = job_id_from_events(&unpriced_events);
    let store = JobStore::open(dir.path().join(".bookforge/jobs.sqlite")).unwrap();
    assert_eq!(
        store.get_job(&unpriced_job_id).unwrap().unwrap().status,
        "stopped"
    );
    assert!(
        fs::read_to_string(&unpriced_events)
            .unwrap()
            .contains("unpriced model")
    );

    // 3. --max-job-cost-usd on a priced model stops after 1 call ($0.0008 <= $0.0009),
    // then finishes cleanly when raised on resume.
    let priced_server = LoopbackServer::start(false, 400, 200);
    let priced_out = dir.path().join("priced.epub");
    let priced_events = dir.path().join("priced.jsonl");
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .env("BOOKFORGE_PRICING_PATH", &pricing_path)
        .args([
            "translate",
            input.to_str().unwrap(),
            "--source",
            "en",
            "--target",
            "it",
            "--provider",
            "openai-compatible",
            "--base-url",
            &priced_server.base_url(),
            "--model",
            "priced-model",
            "--api-key-env",
            "BOOKFORGE_TEST_API_KEY",
            "--profile",
            "balanced",
            "--compact-prompts=true",
            "--context-window",
            "0",
            "--batch-max-items",
            "1",
            "--concurrency",
            "2",
            "--adaptive-concurrency=false",
            "--qa",
            "off",
            "--max-job-cost-usd",
            "0.0009",
            "--ui",
            "quiet",
            "--out",
            priced_out.to_str().unwrap(),
            "--progress-jsonl",
            priced_events.to_str().unwrap(),
        ])
        .assert()
        .code(1);

    let priced_job_id = job_id_from_events(&priced_events);
    assert_eq!(
        priced_server.calls().len(),
        1,
        "priced spend cap $0.0009 with $0.0008/call must stop after 1 call even under concurrency=2"
    );
    assert_eq!(
        store.get_job(&priced_job_id).unwrap().unwrap().status,
        "stopped"
    );
    assert!(!priced_out.exists());

    // Raise spend cap on resume -> completes cleanly.
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .env("BOOKFORGE_PRICING_PATH", &pricing_path)
        .args([
            "resume",
            &priced_job_id,
            "--max-job-cost-usd",
            "0.05",
            "--ui",
            "quiet",
        ])
        .assert()
        .success();
    assert!(priced_out.exists());
    assert_eq!(
        store.get_job(&priced_job_id).unwrap().unwrap().status,
        "succeeded"
    );

    // 4. --max-job-tokens stops before finishing all batches under concurrency=2,
    // then finishes cleanly when raised on resume.
    let token_server = LoopbackServer::start(false, 350, 150);
    let token_out = dir.path().join("tokens.epub");
    let token_events = dir.path().join("tokens.jsonl");
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .args([
            "translate",
            input.to_str().unwrap(),
            "--source",
            "en",
            "--target",
            "it",
            "--provider",
            "openai-compatible",
            "--base-url",
            &token_server.base_url(),
            "--model",
            "token-model",
            "--api-key-env",
            "BOOKFORGE_TEST_API_KEY",
            "--profile",
            "balanced",
            "--compact-prompts=true",
            "--context-window",
            "0",
            "--batch-max-items",
            "1",
            "--concurrency",
            "2",
            "--adaptive-concurrency=false",
            "--qa",
            "off",
            "--max-job-tokens",
            "650",
            "--ui",
            "quiet",
            "--out",
            token_out.to_str().unwrap(),
            "--progress-jsonl",
            token_events.to_str().unwrap(),
        ])
        .assert()
        .code(1);

    let token_job_id = job_id_from_events(&token_events);
    let first_calls = token_server.calls().len();
    assert_eq!(
        first_calls, 1,
        "token cap 650 (500 tokens/call) must stop after 1 call under concurrency=2, got {first_calls} calls"
    );
    assert_eq!(
        store.get_job(&token_job_id).unwrap().unwrap().status,
        "stopped"
    );
    assert!(!token_out.exists());

    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .args([
            "resume",
            &token_job_id,
            "--max-job-tokens",
            "5000",
            "--ui",
            "quiet",
        ])
        .assert()
        .success();
    assert!(token_out.exists());
    assert_eq!(
        store.get_job(&token_job_id).unwrap().unwrap().status,
        "succeeded"
    );
}

#[test]
fn no_cache_and_model_revision_control_cross_job_cache_reuse() {
    let dir = tempfile::tempdir().unwrap();
    let input = dir.path().join("book.epub");
    build_multi_segment_epub(&input);

    let server = LoopbackServer::start(false, 100, 40);
    let base_url = server.base_url();

    let run = |out_name: &str, events_name: &str, extra: &[&str]| {
        let out = dir.path().join(out_name);
        let events = dir.path().join(events_name);
        let mut args = vec![
            "translate",
            input.to_str().unwrap(),
            "--source",
            "en",
            "--target",
            "it",
            "--provider",
            "openai-compatible",
            "--base-url",
            base_url.as_str(),
            "--model",
            "shared-model",
            "--api-key-env",
            "BOOKFORGE_TEST_API_KEY",
            "--profile",
            "balanced",
            "--context-window",
            "0",
            "--qa",
            "off",
            "--ui",
            "quiet",
            "--out",
            out.to_str().unwrap(),
            "--progress-jsonl",
            events.to_str().unwrap(),
        ];
        args.extend_from_slice(extra);
        command(dir.path())
            .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
            .args(&args)
            .assert()
            .success();
        job_id_from_events(&events)
    };

    // 1. Baseline run with revision "rev-1" populates cache.
    let job_r1 = run("r1.epub", "r1.jsonl", &["--model-revision", "rev-1"]);
    let after_r1 = server.calls().len();
    assert!(after_r1 >= 1, "first run must call provider");

    // 2. Identical revision "rev-1" reuses cache with zero new provider calls.
    let job_r1_cached = run(
        "r1_cached.epub",
        "r1_cached.jsonl",
        &["--model-revision", "rev-1"],
    );
    assert_eq!(
        server.calls().len(),
        after_r1,
        "matching model_revision must hit cache without calling provider"
    );
    let store = JobStore::open(dir.path().join(".bookforge/jobs.sqlite")).unwrap();
    assert!(store.summary(&job_r1_cached).unwrap().unwrap().cached >= 1);
    assert_eq!(
        store
            .job_attempt_ledger_summary(&job_r1_cached)
            .unwrap()
            .actual_sends,
        0
    );

    // 3. Explicit --fresh / --no-cache with same revision bypasses cache and calls provider.
    let job_fresh = run(
        "r1_fresh.epub",
        "r1_fresh.jsonl",
        &["--model-revision", "rev-1", "--fresh"],
    );
    let after_fresh = server.calls().len();
    assert!(
        after_fresh > after_r1,
        "--fresh must bypass cache and contact the provider"
    );
    assert_eq!(store.summary(&job_fresh).unwrap().unwrap().cached, 0);
    assert!(
        store
            .job_attempt_ledger_summary(&job_fresh)
            .unwrap()
            .actual_sends
            >= 1
    );

    // 4. Different revision "rev-2" on the exact same endpoint + model misses cache.
    let job_r2 = run("r2.epub", "r2.jsonl", &["--model-revision", "rev-2"]);
    let after_r2 = server.calls().len();
    assert!(
        after_r2 > after_fresh,
        "different --model-revision must not reuse rev-1 cache rows"
    );
    assert_eq!(store.summary(&job_r2).unwrap().unwrap().cached, 0);
    assert_ne!(job_r1, job_r2);

    // 5. Blank --model-revision is rejected by preflight before any provider call.
    command(dir.path())
        .env("BOOKFORGE_TEST_API_KEY", "dummy-local-key")
        .args([
            "translate",
            input.to_str().unwrap(),
            "--target",
            "it",
            "--provider",
            "mock",
            "--model-revision",
            "   ",
        ])
        .assert()
        .failure();
}

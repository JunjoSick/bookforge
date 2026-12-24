use super::*;
use crate::commands::workflow::{self, JobAction};

/// Shared SERVE-4 guard: reject job ids that cannot legitimately name a store
/// record or run directory before anything derives a filesystem path from
/// them. Axum percent-decodes path segments, so `..%2f..` arrives here as a
/// traversal attempt and must die at this boundary.
fn reject_invalid_job_id(id: &str) -> Option<Response> {
    (!valid_job_id(id)).then(invalid_job_id_response)
}

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/jobs", get(list_jobs))
        .route("/api/jobs/{id}", get(job_detail))
        .route(
            "/api/jobs/{id}/reconfigure",
            get(job_reconfigure).post(update_job_reconfigure),
        )
        .route("/api/jobs/{id}/events", get(job_events))
        .route("/api/jobs/{id}/epub", get(download_job_epub))
        .route("/api/jobs/{id}/review", get(job_review))
        .route(
            "/api/jobs/{id}/editorial-review",
            get(get_editorial_review_status).post(start_editorial_review),
        )
        .route(
            "/api/jobs/{id}/editorial-review/cancel",
            post(cancel_editorial_review),
        )
        .route(
            "/api/jobs/{id}/editorial-review/apply-high",
            post(apply_high_editorial_suggestions),
        )
        .route(
            "/api/jobs/{id}/editorial-review/apply-batch",
            post(apply_batch_editorial_suggestions),
        )
        .route(
            "/api/jobs/{id}/editorial-review/promote-rules",
            post(promote_editorial_rules),
        )
        .route(
            "/api/jobs/{id}/findings/{finding_id}/apply",
            post(apply_finding_suggestion),
        )
        .route(
            "/api/jobs/{id}/findings/{finding_id}/dismiss",
            post(dismiss_finding),
        )
        .route(
            "/api/jobs/{id}/segments/{segment_id}/translation",
            post(save_manual_translation),
        )
        .route(
            "/api/jobs/{id}/segments/{segment_id}/revert",
            post(revert_segment_translation),
        )
        .route(
            "/api/jobs/{id}/segments/{segment_id}/flag",
            post(set_segment_flag),
        )
        .route(
            "/api/jobs/{id}/segments/{segment_id}/retry",
            post(retry_segment_with_guidance),
        )
        .route("/api/jobs/{id}/validate", post(job_validate))
        .route("/api/jobs/{id}/retry", post(retry_job))
        .route("/api/jobs/{id}/pause", post(pause_job))
        .route("/api/jobs/{id}/resume", post(resume_job))
        .route("/api/jobs/{id}/stop", post(stop_job))
}

async fn list_jobs(State(state): State<AppState>) -> Result<Json<Vec<JobListItem>>, AppError> {
    let store_path = state.store_path.clone();
    let items = tokio::task::spawn_blocking(move || -> Result<Vec<JobListItem>> {
        let store = JobStore::open(store_path)?;
        Ok(store
            .list_job_summaries()?
            .into_iter()
            .map(|(job, summary)| JobListItem::new(&job, &summary))
            .collect())
    })
    .await??;
    Ok(Json(items))
}

async fn job_detail(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    let lookup = id.clone();
    let store_path = state.store_path.clone();
    let detail = tokio::task::spawn_blocking(move || -> Result<Option<JobDetail>> {
        let store = JobStore::open(store_path)?;
        let job = store.get_job(&lookup)?;
        let summary = if job.is_some() {
            store.summary(&lookup)?
        } else {
            None
        };
        let events_path = events_path_for(job.as_ref(), &lookup);
        if job.is_none() && !events_path.exists() {
            return Ok(None);
        }
        let mut tailer = EventLogTailer::new(events_path);
        // Canonical presentation view (UI-31); the detail payload serializes
        // the plain RunState exactly as before.
        let mut run = crate::presentation::RunView::new();
        for event in tailer.poll()? {
            run.fold(&event);
        }
        Ok(Some(JobDetail::new(lookup, job, summary, run.into_state())))
    })
    .await??;

    match detail {
        Some(detail) => Ok(Json(detail).into_response()),
        None => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("no job '{id}'") })),
        )
            .into_response()),
    }
}

async fn job_reconfigure(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    let store_path = state.store_path.clone();
    let lease_stale_after = state.runtime_lease_stale_after;
    let outcome = tokio::task::spawn_blocking(move || {
        runtime_settings_view(&store_path, &id, lease_stale_after)
    })
    .await?;
    match outcome {
        Ok(Some(view)) => Ok(Json(view).into_response()),
        Ok(None) => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such job or run snapshot" })),
        )
            .into_response()),
        Err(error) => Ok(bad_request(&error.to_string())),
    }
}

async fn update_job_reconfigure(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(incoming): Json<super::reconfigure::RunConfigOverrides>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if incoming.is_empty() {
        return Ok(bad_request("select at least one runtime setting"));
    }
    let store_path = state.store_path.clone();
    let lease_stale_after = state.runtime_lease_stale_after;
    let outcome = tokio::task::spawn_blocking(move || -> Result<RuntimeSettingsView> {
        let store = JobStore::open(&store_path)?;
        let Some(job) = store.get_job(&id)? else {
            anyhow::bail!("no such job");
        };
        workflow::ensure_transition(&id, &job.job_status(), JobAction::RuntimeReconfigure)?;
        if store.load_job_config_snapshot(&id)?.is_none() {
            anyhow::bail!("job '{}' has no resumable run snapshot", id);
        }
        let (_path, written) = super::reconfigure::write_merged_overrides_for_job(&id, incoming)?;
        let mut view = runtime_settings_view(&store_path, &id, lease_stale_after)?
            .ok_or_else(|| anyhow::anyhow!("job disappeared after reconfiguration"))?;
        view.revision = written.revision;
        Ok(view)
    })
    .await?;

    match outcome {
        Ok(view) => Ok(Json(view).into_response()),
        Err(error) => Ok(bad_request(&error.to_string())),
    }
}

async fn job_events(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
) -> Sse<impl futures_core::Stream<Item = Result<Event, Infallible>>> {
    // Guarded here because the fallback below joins the id into an events
    // path; `resolve_events_path` stays safe regardless.
    let valid_id = valid_job_id(&id);
    let refresh = state.refresh;
    let path = resolve_events_path(id, state.store_path.clone()).await;

    let stream = async_stream::stream! {
        if !valid_id {
            yield Ok(Event::default().event("done").data("done"));
            return;
        }
        let mut tailer = EventLogTailer::new(path);
        // Canonical presentation view (UI-31): same RunState+EpochTracker
        // fold as the TUI/bars/tail; the SSE payload serializes the plain
        // RunState so the wave-1 frame contract is unchanged.
        let mut run = crate::presentation::RunView::new();
        let mut ticker = tokio::time::interval(refresh);
        ticker.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
        let mut last = String::new();

        loop {
            ticker.tick().await;
            if let Ok(events) = tailer.poll() {
                for event in events {
                    run.fold(&event);
                }
            }
            if let Ok(payload) = serde_json::to_string(&*run)
                && payload != last
            {
                last = payload.clone();
                yield Ok(Event::default().event("state").data(payload));
            }
            if run.finished {
                yield Ok(Event::default().event("done").data("done"));
                break;
            }
        }
    };

    Sse::new(stream).keep_alive(KeepAlive::default())
}

/// Serve a job's side-by-side review as JSON. Shares
/// [`generate_review_document`](super::review::generate_review_document) with the
/// CLI `review` command; the browser renders it into the Review screen. Errors
/// (unknown job, or a job that predates run-config snapshots) become 404s.
async fn job_review(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    let store_path = state.store_path.clone();
    let outcome = tokio::task::spawn_blocking(move || {
        let store = JobStore::open(store_path)?;
        super::review::generate_review_document(&store, &id)
    })
    .await?;

    match outcome {
        Ok(document) => Ok(Json(document).into_response()),
        Err(err) => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": err.to_string() })),
        )
            .into_response()),
    }
}

#[derive(Debug, Deserialize)]
struct ManualCorrectionRequest {
    blocks: Vec<super::correct::CorrectionBlock>,
}

#[derive(Debug, Serialize)]
struct ManualCorrectionResponse {
    #[serde(flatten)]
    outcome: super::correct::CorrectionOutcome,
    output_path: Option<String>,
    output_exists: bool,
    output_is_draft: bool,
    download_url: Option<String>,
    download_filename: Option<String>,
    output_sha256: Option<String>,
}

async fn save_manual_translation(
    AxumPath((id, segment_id)): AxumPath<(String, String)>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<ManualCorrectionRequest>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if !valid_segment_id(&segment_id) {
        return Ok(bad_request("invalid segment id"));
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    if request.blocks.is_empty() {
        return Ok(bad_request("at least one corrected block is required"));
    }

    let store_path = state.store_path.clone();
    // Held across the whole read-modify-write so a second tab cannot stage a
    // rebuilt EPUB from a snapshot taken before this correction lands.
    let lock = job_correction_lock(&state, &id)?;
    let evict_job_id = id.clone();
    let outcome = {
        let _guard = lock.lock().await;
        tokio::task::spawn_blocking(move || -> Result<ManualCorrectionResponse> {
            let store = JobStore::open(store_path)?;
            let outcome = super::correct::correct_job_segment(
                &store,
                &id,
                &segment_id,
                super::correct::CorrectionPayload::Blocks(request.blocks),
            )?;
            let job = store.get_job(&id)?;
            let export = job.as_ref().map(|j| export_info_for_job(j, true));
            Ok(ManualCorrectionResponse {
                outcome,
                output_path: job.map(|j| j.output_path.display().to_string()),
                output_exists: export.as_ref().is_some_and(|e| e.exists),
                output_is_draft: export.as_ref().is_some_and(|e| e.is_draft),
                download_url: export.as_ref().and_then(|e| e.download_url.clone()),
                download_filename: export.as_ref().map(|e| e.download_filename.clone()),
                output_sha256: export.and_then(|e| e.sha256),
            })
        })
        .await?
    };
    // Quality fix: release the registry entry once the job's corrections are
    // done contending, so long-lived servers don't accumulate one entry per
    // book ever edited. Contended or still-held locks are never evicted.
    if outcome.is_ok() {
        evict_idle_correction_lock(&state, &evict_job_id);
    }

    match outcome {
        Ok(outcome) => Ok(Json(outcome).into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

#[derive(Debug, Deserialize)]
struct SegmentFlagRequest {
    flagged: bool,
}

async fn set_segment_flag(
    AxumPath((id, segment_id)): AxumPath<(String, String)>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SegmentFlagRequest>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if !valid_segment_id(&segment_id) {
        return Ok(bad_request("invalid segment id"));
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    let store_path = state.store_path.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<()> {
        let store = JobStore::open(store_path)?;
        store.set_dashboard_segment_flag(&id, &segment_id, request.flagged)?;
        Ok(())
    })
    .await?;
    match outcome {
        Ok(()) => Ok(Json(json!({ "flagged": request.flagged })).into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

#[derive(Debug, Deserialize)]
struct SegmentRetryRequest {
    #[serde(default)]
    guidance: Option<String>,
}

async fn retry_segment_with_guidance(
    AxumPath((id, segment_id)): AxumPath<(String, String)>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(request): Json<SegmentRetryRequest>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if !valid_segment_id(&segment_id) {
        return Ok(bad_request("invalid segment id"));
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    let store_path = state.store_path.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<(usize, usize, String)> {
        let store = JobStore::open(store_path)?;
        let Some(job) = store.get_job(&id)? else {
            anyhow::bail!("job '{id}' was not found");
        };
        workflow::ensure_transition(&id, &job.job_status(), JobAction::QueueRetry)?;
        workflow::preflight_saved_job_readonly(&store, &id)?;
        store.request_segment_retry(&id, &segment_id, request.guidance.as_deref())?;
        let summary = store.summary(&id)?.unwrap_or_default();
        let unresolved = summary.failed + summary.needs_review + summary.retry_pending;
        Ok((summary.retry_pending, unresolved, summary.status))
    })
    .await?;
    match outcome {
        Ok((queued_count, unresolved, job_status)) => Ok(Json(json!({
            "retry_pending": true,
            "queued_count": queued_count,
            "unresolved": unresolved,
            "job_status": job_status,
        }))
        .into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

/// Validate a job's translated EPUB (BookForge structural validators + EPUBCheck)
/// and return the report. Shares [`validate_path`](super::validate::validate_path)
/// with the CLI `validate` command. EPUBCheck may be `unavailable` (no external
/// tool) — that's reported, not an error. POST + CSRF because it runs an external
/// process and is triggered explicitly ("Re-run check").
async fn job_validate(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }

    let store_path = state.store_path.clone();
    let outcome =
        tokio::task::spawn_blocking(move || -> Result<Option<ValidationEndpointPayload>> {
            let store = JobStore::open(store_path)?;
            let Some(job) = store.get_job(&id)? else {
                return Ok(None);
            };
            if !job.output_path.exists() {
                anyhow::bail!(
                    "translated EPUB not found at {} — finish the run first",
                    job.output_path.display()
                );
            }
            let source_baseline = job
                .input_snapshot_path
                .as_deref()
                .filter(|path| path.is_file())
                .or_else(|| job.input_path.is_file().then_some(job.input_path.as_path()));
            let report = super::validate::validate_path_against_source(
                &job.output_path,
                source_baseline,
                false,
            )
            .report;
            let export = export_info_for_job(&job, true);
            Ok(Some(ValidationEndpointPayload {
                report,
                output_path: job.output_path.display().to_string(),
                output_sha256: export.sha256,
                output_is_draft: export.is_draft,
                download_url: export.download_url,
                download_filename: export.download_filename,
                validated_at_ms: now_ms(),
            }))
        })
        .await?;

    match outcome {
        Ok(Some(payload)) => Ok(Json(payload).into_response()),
        Ok(None) => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such job" })),
        )
            .into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

#[derive(Debug, Serialize)]
struct ValidationEndpointPayload {
    #[serde(flatten)]
    report: super::validate::ValidationReport,
    output_path: String,
    output_sha256: Option<String>,
    output_is_draft: bool,
    download_url: Option<String>,
    download_filename: String,
    validated_at_ms: u64,
}

async fn download_job_epub(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    let store_path = state.store_path.clone();
    let job_id = id.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<Option<(String, Vec<u8>)>> {
        let store = JobStore::open(store_path)?;
        let Some(job) = store.get_job(&job_id)? else {
            return Ok(None);
        };
        let meta = match std::fs::symlink_metadata(&job.output_path) {
            Ok(meta) => meta,
            Err(_) => return Ok(None),
        };
        if meta.file_type().is_symlink() || !meta.is_file() {
            anyhow::bail!("translated EPUB path is not a regular file");
        }
        let bytes = std::fs::read(&job.output_path)?;
        let filename = readable_export_filename(&job);
        Ok(Some((filename, bytes)))
    })
    .await?;

    match outcome {
        Ok(Some((filename, bytes))) => {
            let disposition = format!("attachment; filename=\"{filename}\"");
            let mut response = (
                StatusCode::OK,
                [
                    (
                        axum::http::header::CONTENT_TYPE,
                        "application/epub+zip".to_string(),
                    ),
                    (axum::http::header::CONTENT_DISPOSITION, disposition),
                    (
                        axum::http::header::X_CONTENT_TYPE_OPTIONS,
                        "nosniff".to_string(),
                    ),
                    (axum::http::header::CACHE_CONTROL, "no-store".to_string()),
                ],
                bytes,
            )
                .into_response();
            response.headers_mut().insert(
                axum::http::header::CONTENT_TYPE,
                axum::http::HeaderValue::from_static("application/epub+zip"),
            );
            Ok(response)
        }
        Ok(None) => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("translated EPUB for job '{id}' is not available") })),
        )
            .into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

struct ExportFileInfo {
    exists: bool,
    is_draft: bool,
    download_url: Option<String>,
    download_filename: String,
    sha256: Option<String>,
}

fn export_info_for_job(job: &JobRecord, include_sha256: bool) -> ExportFileInfo {
    let download_filename = readable_export_filename(job);
    let is_draft = job.status != "succeeded";
    let (exists, sha256) = match std::fs::symlink_metadata(&job.output_path) {
        Ok(meta) if !meta.file_type().is_symlink() && meta.is_file() => (
            true,
            if include_sha256 {
                file_sha256_hex(&job.output_path).ok()
            } else {
                None
            },
        ),
        _ => (false, None),
    };
    let download_url = exists.then(|| format!("/api/jobs/{}/epub", job.id));
    ExportFileInfo {
        exists,
        is_draft,
        download_url,
        download_filename,
        sha256,
    }
}

pub(super) fn readable_export_filename(job: &JobRecord) -> String {
    let raw_stem = job
        .input_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("book");
    // Strip the `<epoch_ms>-<seq>-` prefix generated by dashboard uploads so
    // downloaded books carry a readable name instead of raw timestamps.
    let cleaned_stem = strip_upload_timestamp_prefix(raw_stem);
    let safe_stem = sanitize_component(if cleaned_stem.is_empty() {
        "book"
    } else {
        cleaned_stem
    });
    let safe_lang = sanitize_component(&job.target_lang);
    let suffix = if job.status == "succeeded" {
        ""
    } else {
        ".draft"
    };
    format!("{safe_stem}.{safe_lang}{suffix}.epub")
}

fn strip_upload_timestamp_prefix(stem: &str) -> &str {
    let Some((first, rest)) = stem.split_once('-') else {
        return stem;
    };
    if first.len() >= 10 && first.chars().all(|c| c.is_ascii_digit()) {
        if let Some((second, tail)) = rest.split_once('-')
            && !second.is_empty()
            && second.chars().all(|c| c.is_ascii_digit())
            && !tail.is_empty()
        {
            return tail;
        }
        if !rest.is_empty() {
            return rest;
        }
    }
    stem
}

fn file_sha256_hex(path: &Path) -> Result<String> {
    use sha2::{Digest, Sha256};
    use std::io::Read;
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = [0u8; 16 * 1024];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
    }
    let digest = hasher.finalize();
    let mut hex = String::with_capacity(digest.len() * 2);
    for byte in digest {
        hex.push_str(&format!("{byte:02x}"));
    }
    Ok(hex)
}

async fn retry_job(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    let store_path = state.store_path.clone();
    let outcome =
        tokio::task::spawn_blocking(move || -> Result<Option<(usize, usize, usize, String)>> {
            let store = JobStore::open(store_path)?;
            let Some(job) = store.get_job(&id)? else {
                return Ok(None);
            };
            workflow::ensure_transition(&id, &job.job_status(), JobAction::QueueRetry)?;
            workflow::preflight_saved_job_readonly(&store, &id)?;
            let retried = store.retry_segments(&id, RetryScope::All)?;
            let summary = store.summary(&id)?.unwrap_or_default();
            let unresolved = summary.failed + summary.needs_review + summary.retry_pending;
            Ok(Some((
                retried,
                unresolved,
                summary.retry_pending,
                summary.status,
            )))
        })
        .await?;
    match outcome {
        Ok(Some((retried, unresolved, retry_pending, job_status))) => Ok(Json(json!({
            "retried": retried,
            "unresolved": unresolved,
            "retry_pending": retry_pending,
            "job_status": job_status,
        }))
        .into_response()),
        Ok(None) => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such job" })),
        )
            .into_response()),
        Err(error) => Ok(bad_request(&error.to_string())),
    }
}

async fn pause_job(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    control_job(id, state, headers, ControlCommand::Pause).await
}

async fn resume_job(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Option<Json<ResumeJobRequest>>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    // Like every other job route: the id reaches the store, control files
    // and a child process's command line.
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    let request = request.map(|Json(request)| request).unwrap_or_default();
    let store_path = state.store_path.clone();
    let lease_stale_after = state.runtime_lease_stale_after;
    let lookup = id.clone();
    let action = tokio::task::spawn_blocking(move || -> Result<Option<ResumeJobAction>> {
        let store = JobStore::open(&store_path)?;
        let Some(job) = store.get_job(&lookup)? else {
            return Ok(None);
        };
        let snapshot = store.load_job_config_snapshot(&lookup)?;
        let live = matches!(
            crate::control::runtime_lease_state(&lookup, lease_stale_after),
            crate::control::RuntimeLeaseState::Fresh(_)
        );
        let job_status = job.job_status();
        let resumable = workflow::can_resume_without_live_worker(
            &job_status,
            !store.resumable_segment_ids(&lookup)?.is_empty(),
            snapshot.is_some(),
        );
        let force = workflow::requires_forced_resume_when_not_live(&job_status, live);
        Ok(Some(ResumeJobAction {
            job_id: job.id,
            live,
            resumable,
            force,
            provider: job.provider,
            api_key_env: snapshot.and_then(|snapshot| snapshot.api_key_env),
        }))
    })
    .await??;
    let Some(action) = action else {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such job" })),
        )
            .into_response());
    };
    if action.live {
        let path = crate::control::request_job_control(&id, ControlCommand::Resume)?;
        return Ok(Json(json!({
            "command": "resume",
            "mode": "signaled",
            "control_path": path,
        }))
        .into_response());
    }
    if !action.resumable {
        return Ok(bad_request(
            "the worker is not alive and this job has no resumable work",
        ));
    }

    let api_key_env = if action.provider == "mock" {
        None
    } else {
        action
            .api_key_env
            .or_else(|| provider_key_env(&action.provider).map(str::to_string))
    };
    let key = resolve_dashboard_provider_key(
        &state,
        &action.provider,
        request.api_key,
        api_key_env.as_deref(),
    )?;
    if action.provider != "mock" && key.is_none() {
        return Ok(missing_resume_key(&action.provider, api_key_env.as_deref()));
    }

    // SERVE-6: launching a replacement worker is a dashboard launch too.
    let slot = match try_acquire_launch_slot(&state)? {
        LaunchSlot::Acquired(slot) => slot,
        LaunchSlot::Exhausted => return Ok(launch_slot_exhausted()),
    };
    // Claim handoff (retry-supervisor audit): the parent ACQUIRES the launch
    // claim and hands its identity (job, nonce, owner pid) to the child via the
    // environment, and the child ADOPTS the very same claim instead of racing
    // for a fresh one. A parent that released the claim before the child
    // acquired it would open a window for a concurrent resume to slip in and
    // double-run the job. The cfg(test) hook below never spawns a child, so it
    // persists the claim instead (exactly-once dedupe without processes).
    let Some(mut launch_claim) = crate::control::RuntimeLaunchClaim::acquire(&id)? else {
        return Ok(Json(json!({
            "command": "resume",
            "mode": "launching",
        }))
        .into_response());
    };
    let executable =
        std::env::current_exe().context("failed to locate the BookForge executable")?;
    let mut command = tokio::process::Command::new(executable);
    command
        .arg("resume")
        .arg("--ui")
        .arg("quiet")
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null());
    for (name, value) in launch_claim.handoff_to_child_env() {
        command.env(name, value);
    }
    if action.force {
        // A paused job normally expects to signal its original process. A
        // missing/stale lease proves that process is unavailable, so the
        // replacement must use the CLI's explicit dead-worker escape hatch.
        command.arg("--force");
    }
    // The child gets the id the store returned, last and after `--`: the
    // allowlist admits a leading `-`, and an id must never be read as an
    // option of the child command.
    command.arg("--").arg(&action.job_id);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.as_std_mut().creation_flags(0x0800_0000);
    }
    configure_dashboard_child_environment(&mut command, api_key_env.as_deref().zip(key.as_deref()));
    // The scrubber above clears the child's environment, so the claim identity
    // is declared AFTER it: the child must adopt — not re-acquire — our claim.
    for (name, value) in launch_claim.handoff_to_child_env() {
        command.env(name, value);
    }
    #[cfg(test)]
    if let Some(launches) = &state.resume_launches {
        launches.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if let Some(environments) = &state.resume_child_environments {
            let environment = command
                .as_std()
                .get_envs()
                .map(|(name, value)| (name.to_os_string(), value.map(ToOwned::to_owned)))
                .collect();
            environments
                .lock()
                .map_err(|_| anyhow::anyhow!("resume environment recorder is unavailable"))?
                .push(environment);
        }
        // The hook path never spawns a real child, so the claim stays
        // persisted: a second concurrent request must see "launching", which
        // is how the exactly-once semantics stay testable without processes.
        launch_claim.persist_until_worker();
        return Ok(Json(json!({
            "command": "resume",
            "mode": "spawned",
            "pid": 0,
            "forced": action.force,
        }))
        .into_response());
    }
    // Hand the claim to the child BEFORE spawning: the child adopts the very
    // same claim from its environment (verified against the on-disk file) and
    // clears it once its control watcher establishes the runtime lease. The
    // parent must never remove or overwrite it afterwards. Stopping our own
    // heartbeat first guarantees the child's adoption rewrite (claim pid ->
    // child) cannot race our heartbeat back onto our pid.
    launch_claim.handoff_to_child();
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            // No child exists to adopt the claim; reclaim it so the job is
            // not blocked by an orphaned claim whose owner pid (ours) is
            // still alive.
            launch_claim.clear();
            return Err(anyhow::anyhow!("failed to launch resume worker: {error}").into());
        }
    };
    let pid = child.id();
    if let Some(status) = child_exit_status_after(&mut child, CHILD_STARTUP_CHECK).await?
        && !status.success()
    {
        // The child died before it could adopt/clear the claim. Reclaim it so
        // the job is not permanently blocked by a claim whose owner pid (ours)
        // is still alive — the late-Drop safety net for the handoff.
        launch_claim.clear();
        return Ok(bad_request(&format!(
            "resume worker exited immediately with {status}"
        )));
    }
    drop(slot);
    Ok(Json(json!({
        "command": "resume",
        "mode": "spawned",
        "pid": pid,
        "forced": action.force,
    }))
    .into_response())
}

#[derive(Default, Deserialize)]
struct ResumeJobRequest {
    api_key: Option<String>,
}

struct ResumeJobAction {
    /// The job's id as stored, used for the child's command line instead of
    /// the request path it was looked up by.
    job_id: String,
    live: bool,
    resumable: bool,
    force: bool,
    provider: String,
    api_key_env: Option<String>,
}

fn missing_resume_key(provider: &str, api_key_env: Option<&str>) -> Response {
    let env_note = api_key_env
        .map(|env| format!(" ({env})"))
        .unwrap_or_default();
    (
        StatusCode::BAD_REQUEST,
        Json(json!({
            "error": format!(
                "API key for provider '{provider}'{env_note} is unavailable; supply it to resume this job"
            ),
            "requires_api_key": true,
            "provider": provider,
            "api_key_env": api_key_env,
        })),
    )
        .into_response()
}

async fn stop_job(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    control_job(id, state, headers, ControlCommand::Stop).await
}

async fn control_job(
    id: String,
    state: AppState,
    headers: HeaderMap,
    command: ControlCommand,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    let store_path = state.store_path.clone();
    let lease_stale_after = state.runtime_lease_stale_after;
    let outcome = tokio::task::spawn_blocking(move || -> Result<Option<String>> {
        let store = JobStore::open(store_path)?;
        let Some(job) = store.get_job(&id)? else {
            return Ok(None);
        };
        if !matches!(
            crate::control::runtime_lease_state(&id, lease_stale_after),
            crate::control::RuntimeLeaseState::Fresh(_)
        ) {
            anyhow::bail!(
                "no live worker is available for {}; refresh the job and use Resume to launch one",
                command.as_str()
            );
        }
        workflow::ensure_transition(&id, &job.job_status(), JobAction::ControlSignal)?;
        let path = crate::control::request_job_control(&id, command)?;
        Ok(Some(path.display().to_string()))
    })
    .await?;

    match outcome {
        Ok(Some(path)) => Ok(Json(json!({
            "command": command.as_str(),
            "control_path": path,
        }))
        .into_response()),
        Ok(None) => Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "no such job" })),
        )
            .into_response()),
        Err(error) => Ok(bad_request(&error.to_string())),
    }
}

/// Lock serializing manual corrections for one job.
///
/// Applying a correction is a read-modify-write across the whole book, so two
/// concurrent requests can both read the same pre-correction snapshot and the
/// later rename publishes an EPUB missing the earlier edit. The registry is
/// keyed by job id, so corrections to different books still run in parallel.
pub(super) fn job_correction_lock(
    state: &AppState,
    job_id: &str,
) -> Result<Arc<tokio::sync::Mutex<()>>> {
    let mut locks = state
        .correction_locks
        .lock()
        .map_err(|_| anyhow::anyhow!("correction lock registry is unavailable"))?;
    Ok(locks.entry(job_id.to_string()).or_default().clone())
}

/// Remove a job's correction lock from the registry when it is genuinely
/// idle: nobody holds a clone mid-`lock()` and the mutex is not locked.
/// Synchronous and lock-order-safe (the registry guard is the only one held).
pub(super) fn evict_idle_correction_lock(state: &AppState, job_id: &str) {
    let Ok(mut locks) = state.correction_locks.lock() else {
        return;
    };
    if locks
        .get(job_id)
        .is_some_and(|lock| lock.try_lock().is_ok())
    {
        locks.remove(job_id);
    }
}

/// Resolve a job's event-log path off the async runtime (sqlite is blocking).
async fn resolve_events_path(id: String, store_path: PathBuf) -> PathBuf {
    // Defense in depth for SERVE-4: job_events validates first; this keeps
    // the fallback join safe even if a future caller forgets.
    let fallback = if valid_job_id(&id) {
        PathBuf::from(format!(".bookforge/runs/{id}/events.jsonl"))
    } else {
        PathBuf::from(".bookforge/runs/invalid-job-id/events.jsonl")
    };
    let lookup = id.clone();
    tokio::task::spawn_blocking(move || {
        let job = JobStore::open(store_path)
            .ok()
            .and_then(|store| store.get_job(&lookup).ok().flatten());
        events_path_for(job.as_ref(), &lookup)
    })
    .await
    .unwrap_or(fallback)
}

// ---------------------------------------------------------------------------
// Wire types
// ---------------------------------------------------------------------------

#[derive(Clone, Eq, Hash, PartialEq)]
struct BookTitleCacheEntry {
    path: PathBuf,
    len: u64,
    modified: Option<std::time::SystemTime>,
}

static BOOK_TITLE_CACHE: std::sync::LazyLock<Mutex<HashMap<BookTitleCacheEntry, Option<String>>>> =
    std::sync::LazyLock::new(|| Mutex::new(HashMap::new()));

/// Lightweight, cached EPUB metadata title lookup for library and progress
/// cards. Reads only container.xml + package OPF via `inspect_epub` and skips
/// non-file/symlink paths so polling `/api/jobs` stays fast and safe.
fn book_title_for_job(job: &JobRecord) -> Option<String> {
    let source_path = job
        .input_snapshot_path
        .as_deref()
        .filter(|path| path.is_file())
        .unwrap_or(job.input_path.as_path());
    let meta = std::fs::symlink_metadata(source_path).ok()?;
    if meta.file_type().is_symlink() || !meta.is_file() {
        return None;
    }
    let cache_entry = BookTitleCacheEntry {
        path: source_path.to_path_buf(),
        len: meta.len(),
        modified: meta.modified().ok(),
    };
    if let Ok(cache) = BOOK_TITLE_CACHE.lock()
        && let Some(cached) = cache.get(&cache_entry)
    {
        return cached.clone();
    }
    let title = bookforge_epub::inspect_epub(source_path)
        .ok()
        .and_then(|info| info.title)
        .map(|value| value.trim().to_string())
        .filter(|value| !value.is_empty());
    if let Ok(mut cache) = BOOK_TITLE_CACHE.lock() {
        if cache.len() >= 512 {
            cache.clear();
        }
        cache.insert(cache_entry, title.clone());
    }
    title
}

#[derive(Serialize)]
struct JobListItem {
    id: String,
    status: String,
    provider: String,
    model: String,
    source_lang: Option<String>,
    target_lang: String,
    book_title: Option<String>,
    input_path: String,
    output_path: String,
    output_exists: bool,
    output_is_draft: bool,
    download_url: Option<String>,
    download_filename: String,
    total_segments: usize,
    done: usize,
    succeeded: usize,
    cached: usize,
    needs_review: usize,
    failed: usize,
    retry_pending: usize,
    usage_scope: &'static str,
    input_tokens: u64,
    output_tokens: u64,
}

impl JobListItem {
    fn new(job: &JobRecord, summary: &JobSummary) -> Self {
        let done = summary.succeeded + summary.cached + summary.needs_review + summary.failed;
        let export = export_info_for_job(job, false);
        Self {
            id: job.id.clone(),
            status: summary.status.clone(),
            provider: job.provider.clone(),
            model: job.model.clone(),
            source_lang: job.source_lang.clone(),
            target_lang: job.target_lang.clone(),
            book_title: book_title_for_job(job),
            input_path: job.input_path.display().to_string(),
            output_path: job.output_path.display().to_string(),
            output_exists: export.exists,
            output_is_draft: export.is_draft,
            download_url: export.download_url,
            download_filename: export.download_filename,
            total_segments: summary.total_segments,
            done,
            succeeded: summary.succeeded,
            cached: summary.cached,
            needs_review: summary.needs_review,
            failed: summary.failed,
            retry_pending: summary.retry_pending,
            usage_scope: crate::report::SAVED_CHECKPOINT_USAGE_SCOPE,
            input_tokens: summary.input_tokens,
            output_tokens: summary.output_tokens,
        }
    }
}

#[derive(Serialize)]
struct JobDetailSummary {
    total_segments: usize,
    done: usize,
    succeeded: usize,
    cached: usize,
    needs_review: usize,
    failed: usize,
    retry_pending: usize,
}

#[derive(Serialize)]
struct JobDetail {
    id: String,
    book_title: Option<String>,
    input_path: String,
    output_path: String,
    output_exists: bool,
    output_is_draft: bool,
    download_url: Option<String>,
    download_filename: Option<String>,
    output_sha256: Option<String>,
    provider: String,
    model: String,
    source_lang: Option<String>,
    target_lang: String,
    status: String,
    summary: Option<JobDetailSummary>,
    state: RunState,
}

#[derive(Debug, Serialize)]
struct RuntimeMutableSettings {
    batch_max_output_tokens: Option<u32>,
    batch_max_items: usize,
    batch_target_tokens: usize,
    concurrency: usize,
    qa: crate::QaMode,
    double_check: bookforge_core::DoubleCheckMode,
    validate_output: bool,
    provider_max_attempts: usize,
    adaptive_concurrency: bool,
    adaptive_batch_sizing: bool,
}

#[derive(Debug, Serialize)]
struct RuntimeIdentity {
    provider: String,
    model: String,
    source_language: Option<String>,
    target_language: String,
    profile: String,
    prompt_version: String,
    reasoning: String,
}

#[derive(Debug, Serialize)]
struct RuntimeLeaseView {
    state: &'static str,
    pid: Option<u32>,
    instance_id: Option<String>,
    heartbeat_at_ms: Option<u64>,
    last_loaded_revision: Option<u64>,
    last_applied_revision: Option<u64>,
    error: Option<String>,
}

#[derive(Debug, Serialize)]
struct RuntimeSettingsView {
    effective: RuntimeMutableSettings,
    overrides: super::reconfigure::RunConfigOverrides,
    revision: u64,
    applied_revision: u64,
    changed_fields: Vec<String>,
    next_boundary: Vec<String>,
    application_state: &'static str,
    live: bool,
    editable: bool,
    resumable_work: bool,
    lease: RuntimeLeaseView,
    identity: RuntimeIdentity,
}

fn runtime_settings_view(
    store_path: &std::path::Path,
    id: &str,
    lease_stale_after: Duration,
) -> Result<Option<RuntimeSettingsView>> {
    let store = JobStore::open(store_path)?;
    let Some(job) = store.get_job(id)? else {
        return Ok(None);
    };
    let Some(snapshot) = store.load_job_config_snapshot(id)? else {
        return Ok(None);
    };
    let mut settings = snapshot.settings.to_settings();
    let loaded = super::reconfigure::load_overrides_document_for_job(id)?;
    let (revision, overrides) = loaded
        .map(|loaded| (loaded.revision, loaded.overrides))
        .unwrap_or_default();
    super::reconfigure::apply_overrides_to_settings(&mut settings, &overrides);
    let qa = overrides
        .qa
        .unwrap_or_else(|| crate::QaMode::from_snapshot(&snapshot.qa_mode));
    let validate_output = overrides
        .validate_output
        .unwrap_or(snapshot.validate_output);
    let changed_fields = overrides.changed_fields();
    let next_boundary = overrides.application_boundaries();
    let lease_state = crate::control::runtime_lease_state(id, lease_stale_after);
    let (lease, live, applied_revision) = match lease_state {
        crate::control::RuntimeLeaseState::Fresh(lease) => (
            RuntimeLeaseView {
                state: "fresh",
                pid: Some(lease.pid),
                instance_id: Some(lease.instance_id.clone()),
                heartbeat_at_ms: Some(lease.heartbeat_at_ms),
                last_loaded_revision: Some(lease.last_loaded_revision),
                last_applied_revision: Some(lease.last_applied_revision),
                error: None,
            },
            true,
            lease.last_applied_revision,
        ),
        crate::control::RuntimeLeaseState::Stale(lease) => (
            RuntimeLeaseView {
                state: "stale",
                pid: Some(lease.pid),
                instance_id: Some(lease.instance_id.clone()),
                heartbeat_at_ms: Some(lease.heartbeat_at_ms),
                last_loaded_revision: Some(lease.last_loaded_revision),
                last_applied_revision: Some(lease.last_applied_revision),
                error: None,
            },
            false,
            lease.last_applied_revision,
        ),
        crate::control::RuntimeLeaseState::Missing => (
            RuntimeLeaseView {
                state: "missing",
                pid: None,
                instance_id: None,
                heartbeat_at_ms: None,
                last_loaded_revision: None,
                last_applied_revision: None,
                error: None,
            },
            false,
            0,
        ),
        crate::control::RuntimeLeaseState::Invalid(error) => (
            RuntimeLeaseView {
                state: "invalid",
                pid: None,
                instance_id: None,
                heartbeat_at_ms: None,
                last_loaded_revision: None,
                last_applied_revision: None,
                error: Some(error),
            },
            false,
            0,
        ),
    };
    // Translation is only one part of the resumable pipeline. A stopped,
    // paused, or orphaned-running job may have no pending segments while QA,
    // double-check, rebuild, validation, or reporting still remains.
    let job_status = job.job_status();
    let resumable_work = !store.resumable_segment_ids(id)?.is_empty()
        || workflow::job_status_has_unfinished_pipeline_work(&job_status);
    let editable = workflow::job_status_has_unfinished_pipeline_work(&job_status) && resumable_work;
    let application_state = if !live {
        "resume_required"
    } else if revision > applied_revision {
        "next_boundary"
    } else {
        "live"
    };
    Ok(Some(RuntimeSettingsView {
        effective: RuntimeMutableSettings {
            batch_max_output_tokens: settings.provider.batch_max_output_tokens,
            batch_max_items: settings.batch.max_items,
            batch_target_tokens: settings.batch.target_tokens,
            concurrency: settings.scheduler.concurrency,
            qa,
            double_check: settings.double_check.mode,
            validate_output,
            provider_max_attempts: settings.provider.provider_max_attempts,
            adaptive_concurrency: settings.adaptive_concurrency,
            adaptive_batch_sizing: settings.batch.adaptive_sizing,
        },
        overrides,
        revision,
        applied_revision,
        changed_fields,
        next_boundary,
        application_state,
        live,
        editable,
        resumable_work,
        lease,
        identity: RuntimeIdentity {
            provider: snapshot.provider,
            model: snapshot.model,
            source_language: snapshot.source_language,
            target_language: snapshot.target_language,
            profile: format!("{:?}", snapshot.profile),
            prompt_version: snapshot.prompt_version,
            reasoning: snapshot
                .settings
                .provider
                .effective_reasoning_mode()
                .as_str()
                .to_string(),
        },
    }))
}

impl JobDetail {
    fn new(
        id: String,
        job: Option<JobRecord>,
        summary: Option<JobSummary>,
        state: RunState,
    ) -> Self {
        let provider = job
            .as_ref()
            .map(|j| j.provider.clone())
            .or_else(|| state.provider.clone())
            .unwrap_or_default();
        let model = job
            .as_ref()
            .map(|j| j.model.clone())
            .or_else(|| state.model.clone())
            .unwrap_or_default();
        let input_path = job
            .as_ref()
            .map(|j| j.input_path.display().to_string())
            .or_else(|| state.input_path.clone())
            .unwrap_or_default();
        let output_path = job
            .as_ref()
            .map(|j| j.output_path.display().to_string())
            .or_else(|| state.output_path.clone())
            .unwrap_or_default();
        let book_title = job.as_ref().and_then(book_title_for_job);
        let export = job.as_ref().map(|j| export_info_for_job(j, true));
        let detail_summary = summary.map(|s| {
            let done = s.succeeded + s.cached + s.needs_review + s.failed;
            JobDetailSummary {
                total_segments: s.total_segments,
                done,
                succeeded: s.succeeded,
                cached: s.cached,
                needs_review: s.needs_review,
                failed: s.failed,
                retry_pending: s.retry_pending,
            }
        });
        Self {
            id,
            book_title,
            input_path,
            output_path,
            output_exists: export.as_ref().is_some_and(|e| e.exists),
            output_is_draft: export.as_ref().is_some_and(|e| e.is_draft),
            download_url: export.as_ref().and_then(|e| e.download_url.clone()),
            download_filename: export.as_ref().map(|e| e.download_filename.clone()),
            output_sha256: export.and_then(|e| e.sha256),
            provider,
            model,
            source_lang: job.as_ref().and_then(|j| j.source_lang.clone()),
            target_lang: job
                .as_ref()
                .map(|j| j.target_lang.clone())
                .unwrap_or_default(),
            status: job.as_ref().map(|j| j.status.clone()).unwrap_or_else(|| {
                if state.finished {
                    "done".into()
                } else if state.paused {
                    "paused".into()
                } else {
                    "running".into()
                }
            }),
            summary: detail_summary,
            state,
        }
    }
}

fn valid_finding_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 96
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

#[derive(Debug, Deserialize)]
struct StartEditorialReviewRequest {
    #[serde(default)]
    provider: Option<String>,
    #[serde(default)]
    model: Option<String>,
    #[serde(default)]
    base_url: Option<String>,
    #[serde(default)]
    api_key: Option<String>,
    #[serde(default)]
    reasoning: Option<String>,
    #[serde(default)]
    auto_fix: Option<String>,
    #[serde(default = "default_editorial_consistency_pass")]
    consistency_pass: bool,
    #[serde(default)]
    review_language: Option<String>,
    #[serde(default)]
    concurrency: Option<usize>,
}

fn default_editorial_consistency_pass() -> bool {
    true
}

#[derive(Debug, Serialize)]
struct EditorialLiveView {
    status: String,
    stage: String,
    completed_chunks: usize,
    total_chunks: usize,
    findings_so_far: usize,
    provider: String,
    model: String,
    reasoning: String,
    auto_fix: String,
    started_at_ms: u64,
    finished_at_ms: Option<u64>,
    error: Option<String>,
    outcome: Option<super::editorial_review::EditorialReviewRunOutcome>,
}

impl From<&EditorialReviewLiveState> for EditorialLiveView {
    fn from(s: &EditorialReviewLiveState) -> Self {
        Self {
            status: s.status.clone(),
            stage: s.stage.clone(),
            completed_chunks: s.completed_chunks,
            total_chunks: s.total_chunks,
            findings_so_far: s.findings_so_far,
            provider: s.provider.clone(),
            model: s.model.clone(),
            reasoning: s.reasoning.clone(),
            auto_fix: s.auto_fix.clone(),
            started_at_ms: s.started_at_ms,
            finished_at_ms: s.finished_at_ms,
            error: s.error.clone(),
            outcome: s.outcome.clone(),
        }
    }
}

async fn get_editorial_review_status(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    let live = state
        .editorial_runs
        .lock()
        .ok()
        .and_then(|runs| runs.get(&id).map(EditorialLiveView::from));

    let store_path = state.store_path.clone();
    let job_id = id.clone();
    let persisted = tokio::task::spawn_blocking(move || -> Result<Option<serde_json::Value>> {
        let store = JobStore::open(store_path)?;
        let Some(review) = store.load_editorial_review(&job_id)? else {
            return Ok(None);
        };
        let rules: serde_json::Value =
            serde_json::from_str(&review.consistency_rules_json).unwrap_or_else(|_| json!([]));
        let remaining = store
            .segment_qa_findings(&job_id)?
            .into_iter()
            .filter(|f| f.kind.starts_with("editorial_"))
            .count();
        Ok(Some(json!({
            "provider": review.provider,
            "model": review.model,
            "reasoning_mode": review.reasoning_mode,
            "summary": review.summary,
            "consistency_rules": rules,
            "findings_count": review.findings_count,
            "high_severity_count": review.high_severity_count,
            "auto_fixed_count": review.auto_fixed_count,
            "remaining_findings_count": remaining,
            "input_tokens": review.input_tokens,
            "input_cached_tokens": review.input_cached_tokens,
            "output_tokens": review.output_tokens,
            "cost_estimate": review.cost_estimate,
            "reviewed_at": review.reviewed_at,
        })))
    })
    .await??;

    Ok(Json(json!({
        "job_id": id,
        "live": live,
        "persisted": persisted,
    }))
    .into_response())
}

async fn start_editorial_review(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<StartEditorialReviewRequest>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }

    let reasoning = match body
        .reasoning
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match super::translation::parse_dashboard_reasoning(raw) {
            Some(mode) => mode,
            None => return Ok(bad_request("unsupported reasoning mode")),
        },
        None => bookforge_core::ReasoningMode::Auto,
    };

    let auto_fix = match body
        .auto_fix
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) => match super::editorial_review::AutoFixMode::parse_str(raw) {
            Some(mode) => mode,
            None => {
                return Ok(bad_request(
                    "unsupported auto_fix mode (expected off, high, or all)",
                ));
            }
        },
        None => super::editorial_review::AutoFixMode::Off,
    };

    let concurrency = match body.concurrency {
        Some(v) if (1..=16).contains(&v) => v,
        Some(_) => return Ok(bad_request("concurrency must be between 1 and 16")),
        None => 4,
    };

    let store_path_check = state.store_path.clone();
    let job_id_check = id.clone();
    let job_info = tokio::task::spawn_blocking(move || -> Result<Option<(JobRecord, usize)>> {
        let store = JobStore::open(store_path_check)?;
        let Some(job) = store.get_job(&job_id_check)? else {
            return Ok(None);
        };
        let terminal_count = store
            .load_terminal_segment_translations(&job_id_check)?
            .len();
        Ok(Some((job, terminal_count)))
    })
    .await??;

    let Some((job, terminal_count)) = job_info else {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "error": format!("no job '{id}'") })),
        )
            .into_response());
    };
    if matches!(
        job.job_status(),
        bookforge_store::JobStatus::Running | bookforge_store::JobStatus::Paused
    ) {
        return Ok(bad_request(
            "wait for translation to finish or stop it before running editorial review",
        ));
    }
    if terminal_count == 0 {
        return Ok(bad_request("job has no translated segments to review yet"));
    }

    let provider = body
        .provider
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(&job.provider)
        .to_string();
    if !super::translation::supported_provider(&provider) {
        return Ok(bad_request("unsupported reviewer provider"));
    }
    let model = body
        .model
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .or_else(|| {
            if provider == job.provider {
                Some(job.model.clone())
            } else {
                None
            }
        });
    let base_url = body
        .base_url
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    if provider == "openai-compatible" {
        let url_to_check = base_url.as_deref().or_else(|| {
            if provider == job.provider {
                job.base_url.as_deref()
            } else {
                None
            }
        });
        let Some(url_to_check) = url_to_check else {
            return Ok(bad_request("base URL is required for openai-compatible"));
        };
        if !super::translation::dashboard_base_url_uses_https(url_to_check) {
            return Ok(bad_request("reviewer base URL must use https://"));
        }
        if model.is_none() {
            return Ok(bad_request("model is required for openai-compatible"));
        }
    } else if let Some(ref custom_url) = base_url
        && !super::translation::dashboard_base_url_uses_https(custom_url)
    {
        return Ok(bad_request("reviewer base URL must use https://"));
    }

    let key_env = provider_key_env(&provider);
    let resolved_credential = if provider != "mock" {
        resolve_dashboard_provider_key(&state, &provider, body.api_key, key_env)?
    } else {
        None
    };
    if provider != "mock" && resolved_credential.is_none() {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("API key required for reviewer provider '{provider}'"),
                "requires_api_key": true,
                "provider": provider,
                "api_key_env": key_env,
            })),
        )
            .into_response());
    }

    // Refuse overlapping editorial reviews for the same job.
    let cancel_token = tokio_util::sync::CancellationToken::new();
    let display_model = model
        .clone()
        .or_else(|| {
            bookforge_core::providers::provider_defaults(&provider)
                .and_then(|d| d.default_model.map(str::to_string))
        })
        .unwrap_or_else(|| "default".to_string());
    let auto_fix_label = match auto_fix {
        super::editorial_review::AutoFixMode::Off => "off",
        super::editorial_review::AutoFixMode::High => "high",
        super::editorial_review::AutoFixMode::All => "all",
    }
    .to_string();

    {
        let mut runs = state
            .editorial_runs
            .lock()
            .map_err(|_| anyhow::anyhow!("editorial review state lock poisoned"))?;
        if let Some(existing) = runs.get(&id)
            && existing.status == "running"
        {
            return Ok((
                StatusCode::CONFLICT,
                Json(json!({ "error": "an editorial review is already running for this job" })),
            )
                .into_response());
        }
        runs.insert(
            id.clone(),
            EditorialReviewLiveState {
                status: "running".to_string(),
                stage: if body.consistency_pass {
                    "consistency".to_string()
                } else {
                    "audit".to_string()
                },
                completed_chunks: 0,
                total_chunks: 1,
                findings_so_far: 0,
                provider: provider.clone(),
                model: display_model.clone(),
                reasoning: reasoning.as_str().to_string(),
                auto_fix: auto_fix_label.clone(),
                started_at_ms: now_ms(),
                finished_at_ms: None,
                error: None,
                outcome: None,
                cancel: cancel_token.clone(),
            },
        );
    }

    let slot = match try_acquire_launch_slot(&state)? {
        LaunchSlot::Acquired(slot) => slot,
        LaunchSlot::Exhausted => {
            if let Ok(mut runs) = state.editorial_runs.lock() {
                runs.remove(&id);
            }
            return Ok(launch_slot_exhausted());
        }
    };

    let runs_map = state.editorial_runs.clone();
    let store_path = state.store_path.clone();
    let job_id_task = id.clone();
    let review_language = body
        .review_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(|s| s.chars().take(64).collect::<String>())
        .unwrap_or_else(|| "English".to_string());

    let request = super::editorial_review::EditorialReviewRequest {
        job_id: id.clone(),
        provider: Some(provider.clone()),
        model: model.clone(),
        base_url,
        api_key_env: key_env.map(str::to_string),
        bearer_credential: resolved_credential,
        reasoning: Some(reasoning),
        auto_fix,
        consistency_pass: body.consistency_pass,
        review_language,
        concurrency,
        batch_target_tokens: 6_000,
    };

    let progress_runs = runs_map.clone();
    let progress_job_id = id.clone();
    let progress_cb: bookforge_llm::EditorialProgressCallback =
        Arc::new(move |evt: bookforge_llm::EditorialReviewProgress| {
            if let Ok(mut runs) = progress_runs.lock()
                && let Some(entry) = runs.get_mut(&progress_job_id)
            {
                entry.stage = evt.stage;
                entry.completed_chunks = evt.completed_chunks;
                entry.total_chunks = evt.total_chunks;
                entry.findings_so_far = evt.findings_so_far;
            }
        });

    let task_cancel = cancel_token.clone();
    tokio::spawn(async move {
        let _slot = slot;
        let result = super::editorial_review::execute_editorial_review(
            &store_path,
            request,
            task_cancel.clone(),
            Some(progress_cb),
        )
        .await;
        if let Ok(mut runs) = runs_map.lock()
            && let Some(entry) = runs.get_mut(&job_id_task)
        {
            entry.finished_at_ms = Some(now_ms());
            match result {
                Ok(outcome) => {
                    entry.status = "completed".to_string();
                    entry.stage = "done".to_string();
                    entry.findings_so_far = outcome.findings_count;
                    entry.model = outcome.model.clone();
                    entry.outcome = Some(outcome);
                }
                Err(err) => {
                    if task_cancel.is_cancelled() {
                        entry.status = "cancelled".to_string();
                        entry.error = Some("editorial review cancelled".to_string());
                    } else {
                        entry.status = "failed".to_string();
                        entry.error = Some(err.to_string());
                    }
                }
            }
        }
    });

    Ok((
        StatusCode::ACCEPTED,
        Json(json!({
            "ok": true,
            "job_id": id,
            "status": "running",
            "provider": provider,
            "model": display_model,
            "reasoning": reasoning.as_str(),
            "auto_fix": auto_fix_label,
        })),
    )
        .into_response())
}

async fn cancel_editorial_review(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    let cancelled = if let Ok(runs) = state.editorial_runs.lock() {
        if let Some(entry) = runs.get(&id)
            && entry.status == "running"
        {
            entry.cancel.cancel();
            true
        } else {
            false
        }
    } else {
        false
    };
    Ok(Json(json!({ "ok": true, "cancelled": cancelled })).into_response())
}

#[derive(Debug, Serialize)]
struct BatchEditorialApplyResponse {
    #[serde(flatten)]
    outcome: super::correct::BatchCorrectionOutcome,
    remaining_editorial_findings: usize,
    output_path: Option<String>,
    output_exists: bool,
    output_is_draft: bool,
    download_url: Option<String>,
    download_filename: Option<String>,
    output_sha256: Option<String>,
}

async fn apply_finding_suggestion(
    AxumPath((id, finding_id)): AxumPath<(String, String)>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if !valid_finding_id(&finding_id) {
        return Ok(bad_request("invalid finding id"));
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }

    let store_path = state.store_path.clone();
    let lock = job_correction_lock(&state, &id)?;
    let evict_job_id = id.clone();
    let outcome = {
        let _guard = lock.lock().await;
        tokio::task::spawn_blocking(move || -> Result<BatchEditorialApplyResponse> {
            let store = JobStore::open(store_path)?;
            let Some(finding) = store.get_qa_finding(&id, &finding_id)? else {
                anyhow::bail!("finding '{finding_id}' was not found in job '{id}'");
            };
            let Some(block_id) = finding.block_id else {
                anyhow::bail!("finding '{finding_id}' is not pinned to a block");
            };
            let Some(suggested) = finding
                .suggested_translation
                .filter(|s| !s.trim().is_empty())
            else {
                anyhow::bail!("finding '{finding_id}' does not have an applicable suggestion");
            };
            let outcome = super::correct::correct_job_blocks_batch(
                &store,
                &id,
                &[super::correct::EditorialBlockEdit {
                    segment_id: finding.segment_id,
                    block_id,
                    text: suggested,
                    finding_id: Some(finding.id),
                }],
            )?;
            let remaining = store
                .segment_qa_findings(&id)?
                .into_iter()
                .filter(|f| f.kind.starts_with("editorial_"))
                .count();
            let job = store.get_job(&id)?;
            let export = job.as_ref().map(|j| export_info_for_job(j, true));
            Ok(BatchEditorialApplyResponse {
                outcome,
                remaining_editorial_findings: remaining,
                output_path: job.map(|j| j.output_path.display().to_string()),
                output_exists: export.as_ref().is_some_and(|e| e.exists),
                output_is_draft: export.as_ref().is_some_and(|e| e.is_draft),
                download_url: export.as_ref().and_then(|e| e.download_url.clone()),
                download_filename: export.as_ref().map(|e| e.download_filename.clone()),
                output_sha256: export.and_then(|e| e.sha256),
            })
        })
        .await?
    };
    if outcome.is_ok() {
        evict_idle_correction_lock(&state, &evict_job_id);
    }

    match outcome {
        Ok(resp) => Ok(Json(resp).into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

#[derive(Debug, Default, Deserialize)]
struct ApplyBatchEditorialRequest {
    #[serde(default)]
    severity: Option<String>,
    #[serde(default)]
    kinds: Option<Vec<String>>,
}

async fn apply_high_editorial_suggestions(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    apply_filtered_editorial_suggestions(
        id,
        state,
        headers,
        ApplyBatchEditorialRequest {
            severity: Some("high".to_string()),
            kinds: None,
        },
    )
    .await
}

async fn apply_batch_editorial_suggestions(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Option<Json<ApplyBatchEditorialRequest>>,
) -> Result<Response, AppError> {
    let body = request.map(|Json(b)| b).unwrap_or_default();
    apply_filtered_editorial_suggestions(id, state, headers, body).await
}

async fn apply_filtered_editorial_suggestions(
    id: String,
    state: AppState,
    headers: HeaderMap,
    body: ApplyBatchEditorialRequest,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }

    let kind_filter: Option<std::collections::HashSet<String>> = body.kinds.and_then(|list| {
        let normalized: std::collections::HashSet<String> = list
            .into_iter()
            .map(|raw| raw.trim().to_ascii_lowercase())
            .filter(|s| !s.is_empty())
            .map(|s| {
                if s.starts_with("editorial_") {
                    s
                } else {
                    format!("editorial_{s}")
                }
            })
            .collect();
        (!normalized.is_empty()).then_some(normalized)
    });

    let high_only = match body
        .severity
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        Some(raw) if raw.eq_ignore_ascii_case("high") || raw.eq_ignore_ascii_case("error") => true,
        Some(raw) if raw.eq_ignore_ascii_case("all") => false,
        Some(_) => {
            return Ok(bad_request(
                "unsupported severity filter (expected 'high' or 'all')",
            ));
        }
        None => kind_filter.is_none(),
    };

    let store_path = state.store_path.clone();
    let lock = job_correction_lock(&state, &id)?;
    let evict_job_id = id.clone();
    let outcome = {
        let _guard = lock.lock().await;
        tokio::task::spawn_blocking(move || -> Result<BatchEditorialApplyResponse> {
            let store = JobStore::open(store_path)?;
            let findings = store.segment_qa_findings(&id)?;
            let mut seen_blocks = std::collections::HashSet::new();
            let mut edits = Vec::new();
            for finding in findings {
                if !finding.kind.starts_with("editorial_") {
                    continue;
                }
                if high_only && finding.severity != "error" && finding.severity != "high" {
                    continue;
                }
                if let Some(ref allowed) = kind_filter
                    && !allowed.contains(&finding.kind.to_ascii_lowercase())
                {
                    continue;
                }
                let (Some(block_id), Some(suggested)) = (
                    finding.block_id,
                    finding
                        .suggested_translation
                        .filter(|s| !s.trim().is_empty()),
                ) else {
                    continue;
                };
                if seen_blocks.insert((finding.segment_id.clone(), block_id.clone())) {
                    edits.push(super::correct::EditorialBlockEdit {
                        segment_id: finding.segment_id,
                        block_id,
                        text: suggested,
                        finding_id: Some(finding.id),
                    });
                }
            }
            if edits.is_empty() {
                anyhow::bail!("no matching editorial suggestions are available to apply");
            }
            let outcome = super::correct::correct_job_blocks_batch(&store, &id, &edits)?;
            let remaining = store
                .segment_qa_findings(&id)?
                .into_iter()
                .filter(|f| f.kind.starts_with("editorial_"))
                .count();
            let job = store.get_job(&id)?;
            let export = job.as_ref().map(|j| export_info_for_job(j, true));
            Ok(BatchEditorialApplyResponse {
                outcome,
                remaining_editorial_findings: remaining,
                output_path: job.map(|j| j.output_path.display().to_string()),
                output_exists: export.as_ref().is_some_and(|e| e.exists),
                output_is_draft: export.as_ref().is_some_and(|e| e.is_draft),
                download_url: export.as_ref().and_then(|e| e.download_url.clone()),
                download_filename: export.as_ref().map(|e| e.download_filename.clone()),
                output_sha256: export.and_then(|e| e.sha256),
            })
        })
        .await?
    };
    if outcome.is_ok() {
        evict_idle_correction_lock(&state, &evict_job_id);
    }

    match outcome {
        Ok(resp) => Ok(Json(resp).into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

#[derive(Debug, Default, Deserialize)]
struct RevertSegmentRequest {
    #[serde(default)]
    to_original: bool,
}

#[derive(Debug, Serialize)]
struct RevertSegmentResponse {
    #[serde(flatten)]
    outcome: super::correct::RevertOutcome,
    output_path: Option<String>,
    output_exists: bool,
    output_is_draft: bool,
    download_url: Option<String>,
    download_filename: Option<String>,
    output_sha256: Option<String>,
}

async fn revert_segment_translation(
    AxumPath((id, segment_id)): AxumPath<(String, String)>,
    State(state): State<AppState>,
    headers: HeaderMap,
    request: Option<Json<RevertSegmentRequest>>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if !valid_segment_id(&segment_id) {
        return Ok(bad_request("invalid segment id"));
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    let to_original = request.map(|Json(r)| r.to_original).unwrap_or(false);
    let store_path = state.store_path.clone();
    let lock = job_correction_lock(&state, &id)?;
    let evict_job_id = id.clone();
    let outcome = {
        let _guard = lock.lock().await;
        tokio::task::spawn_blocking(move || -> Result<RevertSegmentResponse> {
            let store = JobStore::open(store_path)?;
            let outcome =
                super::correct::revert_job_segment(&store, &id, &segment_id, to_original)?;
            let job = store.get_job(&id)?;
            let export = job.as_ref().map(|j| export_info_for_job(j, true));
            Ok(RevertSegmentResponse {
                outcome,
                output_path: job.map(|j| j.output_path.display().to_string()),
                output_exists: export.as_ref().is_some_and(|e| e.exists),
                output_is_draft: export.as_ref().is_some_and(|e| e.is_draft),
                download_url: export.as_ref().and_then(|e| e.download_url.clone()),
                download_filename: export.as_ref().map(|e| e.download_filename.clone()),
                output_sha256: export.and_then(|e| e.sha256),
            })
        })
        .await?
    };
    if outcome.is_ok() {
        evict_idle_correction_lock(&state, &evict_job_id);
    }

    match outcome {
        Ok(resp) => Ok(Json(resp).into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

#[derive(Debug, Deserialize)]
struct PromoteRulesRequest {
    #[serde(default)]
    scope_kind: Option<String>,
    items: Vec<PromoteRuleItem>,
}

#[derive(Debug, Deserialize)]
struct PromoteRuleItem {
    #[serde(default)]
    target_type: Option<String>,
    source_text: String,
    target_text: String,
    #[serde(default)]
    category: Option<String>,
    #[serde(default)]
    notes: Option<String>,
    #[serde(default)]
    gender_target: Option<String>,
    #[serde(default)]
    role: Option<String>,
}

async fn promote_editorial_rules(
    AxumPath(id): AxumPath<String>,
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<PromoteRulesRequest>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    if body.items.is_empty() {
        return Ok(bad_request(
            "select at least one consistency rule to promote",
        ));
    }

    let scope_kind_raw = body
        .scope_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("book");
    let scope_kind = match scope_kind_raw.to_ascii_lowercase().as_str() {
        "book" => bookforge_core::glossary::GlossaryScopeKind::Book,
        "global" => bookforge_core::glossary::GlossaryScopeKind::Global,
        _ => return Ok(bad_request("scope_kind must be 'book' or 'global'")),
    };

    let store_path = state.store_path.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<serde_json::Value> {
        let store = JobStore::open(store_path)?;
        let Some(job) = store.get_job(&id)? else {
            anyhow::bail!("job '{id}' was not found");
        };
        let scope_id = if scope_kind == bookforge_core::glossary::GlossaryScopeKind::Global {
            None
        } else {
            Some(
                job.book_id
                    .clone()
                    .or_else(|| {
                        job.input_sha256
                            .as_deref()
                            .filter(|h| h.len() >= 12)
                            .map(|h| format!("book_{}", &h[..12]))
                    })
                    .unwrap_or_else(|| job.id.clone()),
            )
        };
        let source_language = job
            .source_lang
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("auto")
            .to_string();
        let target_language = job.target_lang.clone();

        let mut seen_glossary = std::collections::HashSet::new();
        let mut glossary_terms = Vec::new();
        struct OwnedEntity {
            source_name: String,
            target_name: String,
            gender_target: Option<bookforge_core::entity::EntityGender>,
            role: Option<String>,
            notes: Option<String>,
        }
        let mut seen_entities = std::collections::HashSet::new();
        let mut owned_entities = Vec::new();

        for item in body.items {
            let source = item.source_text.trim().to_string();
            let target = item.target_text.trim().to_string();
            if source.is_empty() || target.is_empty() {
                continue;
            }
            let target_type = item
                .target_type
                .as_deref()
                .map(str::trim)
                .unwrap_or("glossary");
            let notes = item
                .notes
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            if target_type.eq_ignore_ascii_case("entity") {
                if seen_entities.insert(source.to_lowercase()) {
                    let gender_target = item.gender_target.as_deref().and_then(|g| {
                        match g.trim().to_ascii_lowercase().as_str() {
                            "m" | "masculine" => {
                                Some(bookforge_core::entity::EntityGender::Masculine)
                            }
                            "f" | "feminine" => {
                                Some(bookforge_core::entity::EntityGender::Feminine)
                            }
                            "n" | "neuter" => Some(bookforge_core::entity::EntityGender::Neuter),
                            _ => None,
                        }
                    });
                    let role = item
                        .role
                        .as_deref()
                        .map(str::trim)
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    owned_entities.push(OwnedEntity {
                        source_name: source,
                        target_name: target,
                        gender_target,
                        role,
                        notes,
                    });
                }
            } else if seen_glossary.insert(source.to_lowercase()) {
                let category = item
                    .category
                    .as_deref()
                    .map(super::glossary::parse_glossary_category)
                    .unwrap_or(bookforge_core::glossary::GlossaryCategory::Other);
                glossary_terms.push(bookforge_core::GlossaryTerm {
                    id: None,
                    scope_kind,
                    scope_id: scope_id.clone(),
                    source_text: source,
                    target_text: target,
                    category,
                    notes,
                    case_sensitive: false,
                    always_active: false,
                    status: bookforge_core::glossary::GlossaryStatus::UserSeeded,
                    source_language: source_language.clone(),
                    target_language: target_language.clone(),
                    source_count: 1,
                });
            }
        }

        if glossary_terms.is_empty() && owned_entities.is_empty() {
            anyhow::bail!("no non-empty consistency rules to save");
        }

        let glossary_saved = store.upsert_glossary_terms(&glossary_terms)?;
        let entity_rows: Vec<bookforge_store::NewEntity<'_>> = owned_entities
            .iter()
            .map(|e| bookforge_store::NewEntity {
                scope_kind,
                scope_id: scope_id.as_deref(),
                source_name: &e.source_name,
                target_name: &e.target_name,
                gender_target: e.gender_target,
                role: e.role.as_deref(),
                notes: e.notes.as_deref(),
                source_language: &source_language,
                target_language: &target_language,
            })
            .collect();
        let entities_saved = store.upsert_entities(&entity_rows)?;

        Ok(json!({
            "ok": true,
            "scope_kind": scope_kind.as_str(),
            "scope_id": scope_id,
            "source_language": source_language,
            "target_language": target_language,
            "glossary_saved": glossary_saved,
            "entities_saved": entities_saved,
            "total_saved": glossary_saved + entities_saved,
        }))
    })
    .await?;

    match outcome {
        Ok(payload) => Ok(Json(payload).into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

async fn dismiss_finding(
    AxumPath((id, finding_id)): AxumPath<(String, String)>,
    State(state): State<AppState>,
    headers: HeaderMap,
) -> Result<Response, AppError> {
    if let Some(response) = reject_invalid_job_id(&id) {
        return Ok(response);
    }
    if !valid_finding_id(&finding_id) {
        return Ok(bad_request("invalid finding id"));
    }
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    let store_path = state.store_path.clone();
    let deleted = tokio::task::spawn_blocking(move || -> Result<bool> {
        let store = JobStore::open(store_path)?;
        Ok(store.delete_qa_finding(&id, &finding_id)?)
    })
    .await??;
    Ok(Json(json!({ "ok": true, "deleted": deleted })).into_response())
}

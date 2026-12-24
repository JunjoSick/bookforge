use super::*;

pub(super) fn routes() -> Router<AppState> {
    Router::new()
        .route("/api/upload/convert-pdf", post(convert_pdf_upload_route))
        .route("/api/estimate", post(estimate_translate))
        .route("/api/translate", post(launch_translate))
        .route("/api/bible/generate", post(generate_book_bible_route))
        .route("/api/bible/apply", post(apply_book_bible_route))
}

async fn convert_pdf_upload_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }

    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name = "upload.pdf".to_string();
    let mut fields: HashMap<String, String> = HashMap::new();
    while let Some(field) = multipart.next_field().await? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            if let Some(fname) = field.file_name()
                && !fname.is_empty()
            {
                file_name = fname.to_string();
            }
            file_bytes = Some(field.bytes().await?.to_vec());
        } else {
            fields.insert(name, field.text().await?);
        }
    }

    let Some(bytes) = file_bytes.filter(|b| !b.is_empty()) else {
        return Ok(bad_request("upload a PDF file"));
    };
    if !pdf_ingest::is_pdf_upload(&file_name, &bytes) {
        return Ok(bad_request("expected a PDF file (.pdf)"));
    }

    let source = field_value(&fields, "source");
    let book_id = crate::commands::bible::deterministic_book_id_from_bytes(&bytes);
    let upload_dir = state.upload_dir.clone();
    let converted = tokio::task::spawn_blocking(move || {
        ensure_private_dir_under(Path::new(".bookforge"), &upload_dir)?;
        pdf_ingest::convert_or_load_cached_pdf(
            &upload_dir,
            &bytes,
            &file_name,
            source.as_deref(),
            None,
        )
    })
    .await?;

    match converted {
        Ok(summary) => Ok(Json(json!({
            "ok": true,
            "book_id": book_id,
            "converted_from_pdf": summary.converted_from_pdf,
            "cache_hit": summary.cache_hit,
            "pdf_sha16": summary.pdf_sha16,
            "epub_filename": summary.epub_filename,
            "pages": summary.pages,
            "chapters": summary.chapters,
            "blocks": summary.blocks,
            "coverage_percent": summary.coverage_percent,
            "text_coverage_available": summary.text_coverage_available,
            "low_confidence_pages": summary.low_confidence_pages,
            "reflow_merges": summary.reflow_merges,
            "removed_furniture": summary.removed_furniture,
            "warnings": summary.warnings,
        }))
        .into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

fn valid_book_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && !id.starts_with('-')
        && !id.contains("..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-' || b == b'.')
}

async fn launch_translate(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }

    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name = "upload.epub".to_string();
    let mut fields: HashMap<String, String> = HashMap::new();

    while let Some(field) = multipart.next_field().await? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            if let Some(fname) = field.file_name()
                && !fname.is_empty()
            {
                file_name = fname.to_string();
            }
            file_bytes = Some(field.bytes().await?.to_vec());
        } else {
            fields.insert(name, field.text().await?);
        }
    }

    let Some(bytes) = file_bytes.filter(|b| !b.is_empty()) else {
        return Ok(bad_request("upload an EPUB or PDF file"));
    };
    let Some(target) = field_value(&fields, "target") else {
        return Ok(bad_request("target language is required"));
    };
    let provider = field_value(&fields, "provider").unwrap_or_else(|| "mock".to_string());
    if !supported_provider(&provider) {
        return Ok(bad_request("unsupported provider"));
    }
    let openai_base_url = if provider == "openai-compatible" {
        let Some(base_url) = field_value(&fields, "base_url") else {
            return Ok(bad_request("base URL is required for openai-compatible"));
        };
        if !dashboard_base_url_uses_https(&base_url) {
            return Ok(bad_request(
                "base URL must use https:// for openai-compatible",
            ));
        }
        if field_value(&fields, "model").is_none() {
            return Ok(bad_request("model is required for openai-compatible"));
        }
        Some(base_url)
    } else {
        None
    };

    let profile = match field_value(&fields, "profile") {
        Some(raw) => match parse_dashboard_profile(&raw) {
            Some(_) => Some(raw),
            None => return Ok(bad_request("unsupported profile")),
        },
        None => None,
    };
    let concurrency = match field_value(&fields, "concurrency") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(value) if (1..=64).contains(&value) => Some(value),
            _ => {
                return Ok(bad_request(
                    "concurrency must be an integer between 1 and 64",
                ));
            }
        },
        None => None,
    };
    let context_window = match field_value(&fields, "context_window") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(value) if value <= 16 => Some(value),
            _ => {
                return Ok(bad_request(
                    "context_window must be an integer between 0 and 16",
                ));
            }
        },
        None => None,
    };
    let qa = match field_value(&fields, "qa") {
        Some(raw) => match parse_dashboard_qa(&raw) {
            Some(_) => Some(raw),
            None => return Ok(bad_request("unsupported qa mode")),
        },
        None => None,
    };
    let double_check = match field_value(&fields, "double_check") {
        Some(raw) => match parse_dashboard_double_check(&raw) {
            Some(_) => Some(raw),
            None => return Ok(bad_request("unsupported double_check mode")),
        },
        None => None,
    };
    let double_check_provider = match field_value(&fields, "double_check_provider") {
        Some(raw) => {
            if !supported_provider(&raw) {
                return Ok(bad_request("unsupported reviewer provider"));
            }
            Some(raw)
        }
        None => None,
    };
    let double_check_model = field_value(&fields, "double_check_model");
    let double_check_base_url = match field_value(&fields, "double_check_base_url") {
        Some(raw) => {
            if !dashboard_base_url_uses_https(&raw) {
                return Ok(bad_request("reviewer base URL must use https://"));
            }
            Some(raw)
        }
        None => None,
    };
    let double_check_reasoning = match field_value(&fields, "double_check_reasoning") {
        Some(raw) => match parse_dashboard_reasoning(&raw) {
            Some(mode) => Some(mode),
            None => return Ok(bad_request("unsupported reviewer reasoning mode")),
        },
        None => None,
    };
    let double_check_auto_correct = field_value(&fields, "double_check_auto_correct")
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "on"));
    let reasoning = match field_value(&fields, "reasoning") {
        Some(raw) => match parse_dashboard_reasoning(&raw) {
            Some(mode) => Some(mode),
            None => return Ok(bad_request("unsupported reasoning mode")),
        },
        None => None,
    };
    let no_cache = match field_value(&fields, "no_cache") {
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "true" | "1" | "on" => true,
            "false" | "0" | "off" => false,
            _ => return Ok(bad_request("invalid no_cache value")),
        },
        None => false,
    };
    let model_revision = field_value(&fields, "model_revision");
    let book_id = match field_value(&fields, "book_id") {
        Some(raw) if valid_book_id(&raw) => Some(raw),
        Some(_) => return Ok(bad_request("invalid book_id")),
        None => None,
    };
    let auto_bible = field_value(&fields, "auto_bible")
        .is_some_and(|value| matches!(value.to_ascii_lowercase().as_str(), "true" | "1" | "on"));
    let bilingual_mode = match field_value(&fields, "bilingual_mode") {
        Some(raw) => match parse_dashboard_bilingual_mode(&raw) {
            Some(mode) => Some(mode),
            None => return Ok(bad_request("unsupported bilingual_mode")),
        },
        None => None,
    };
    let bilingual_style = match field_value(&fields, "bilingual_style") {
        Some(raw) => match parse_dashboard_bilingual_style(&raw) {
            Some(style) => Some(style),
            None => return Ok(bad_request("unsupported bilingual_style")),
        },
        None => None,
    };
    let bilingual_separator = match parse_dashboard_bilingual_separator(&fields) {
        Ok(sep) => sep,
        Err(message) => return Ok(bad_request(message)),
    };

    let supplied_key = (provider != "mock")
        .then(|| field_value(&fields, "api_key"))
        .flatten();
    let key = resolve_dashboard_provider_key(
        &state,
        &provider,
        supplied_key,
        provider_key_env(&provider),
    )?;
    if provider != "mock" && key.is_none() {
        return Ok(bad_request("provider API key is required"));
    }
    let reviewer_key_env = double_check_provider
        .as_deref()
        .filter(|p| *p != "mock")
        .and_then(provider_key_env);
    let reviewer_key = if let Some(ref dc_prov) = double_check_provider
        && dc_prov != "mock"
    {
        let supplied_dc = field_value(&fields, "double_check_api_key");
        let resolved =
            resolve_dashboard_provider_key(&state, dc_prov, supplied_dc, reviewer_key_env)?;
        if double_check.as_deref().is_some_and(|m| m != "off") && resolved.is_none() {
            return Ok(bad_request("reviewer provider API key is required"));
        }
        resolved
    } else {
        None
    };

    // SERVE-6: bound simultaneous launches so a stray tab or looping script
    // cannot start unbounded billable runs against remembered keys.
    let slot = match try_acquire_launch_slot(&state)? {
        LaunchSlot::Acquired(slot) => slot,
        LaunchSlot::Exhausted => return Ok(launch_slot_exhausted()),
    };

    // The monotonic sequence disambiguates two uploads of the same file name
    // landing within one millisecond (launch-filename-collision quality fix);
    // the run directory itself stays job-id keyed once the child registers.
    let stem = sanitize_component(strip_book_suffix(&file_name));
    let tag = format!("{}-{}-{stem}", now_ms(), next_launch_seq());
    let upload_dir = state.upload_dir.clone();
    let input_path = upload_dir.join(format!("{tag}.epub"));
    let out_path = upload_dir.join(format!("{tag}.{}.epub", sanitize_component(&target)));
    let write_input_path = input_path.clone();
    let upload_file_name = file_name.clone();
    let upload_source = field_value(&fields, "source");
    // A 64 MB EPUB (or PDF converted via poppler + reflow) must not run on an
    // async worker thread.
    let pdf_summary = match tokio::task::spawn_blocking(move || -> Result<_> {
        ensure_private_dir_under(Path::new(".bookforge"), &upload_dir)?;
        pdf_ingest::prepare_uploaded_epub(
            &upload_dir,
            &bytes,
            &upload_file_name,
            upload_source.as_deref(),
            &write_input_path,
        )
    })
    .await?
    {
        Ok(summary) => summary,
        Err(err) => return Ok(bad_request(&err.to_string())),
    };

    let exe = std::env::current_exe()?;
    let mut command = tokio::process::Command::new(exe);
    command
        .arg("translate")
        .arg(&input_path)
        .arg("--target")
        .arg(&target)
        .arg("--provider")
        .arg(&provider)
        .arg("--ui")
        .arg("quiet")
        .arg("--out")
        .arg(&out_path);
    if let Some(source) = field_value(&fields, "source") {
        command.arg("--source").arg(source);
    }
    // Offline mock runs are identity translations unless told otherwise.
    let model = field_value(&fields, "model")
        .or_else(|| (provider == "mock").then(|| "mock-identity".to_string()));
    if let Some(model) = model {
        command.arg("--model").arg(model);
    }
    if let Some(profile) = profile {
        command.arg("--profile").arg(profile);
    }
    if let Some(reasoning) = reasoning {
        command.arg("--reasoning").arg(reasoning.as_str());
    }
    // Advanced tuning from the wizard, each validated before forwarding so the
    // child never receives arbitrary argv from the browser.
    if let Some(concurrency) = concurrency {
        command.arg("--concurrency").arg(concurrency.to_string());
    }
    if let Some(context) = context_window {
        command.arg("--context-window").arg(context.to_string());
    }
    if let Some(qa) = qa {
        command.arg("--qa").arg(qa);
    }
    if let Some(double_check) = double_check {
        command.arg("--double-check").arg(&double_check);
        if double_check != "off" {
            if let Some(dc_provider) = double_check_provider.as_deref() {
                command.arg("--double-check-provider").arg(dc_provider);
            }
            if let Some(dc_model) = double_check_model.as_deref() {
                command.arg("--double-check-model").arg(dc_model);
            }
            if let Some(dc_url) = double_check_base_url.as_deref() {
                command.arg("--double-check-base-url").arg(dc_url);
            }
            if let Some(dc_reasoning) = double_check_reasoning {
                command
                    .arg("--double-check-reasoning")
                    .arg(dc_reasoning.as_str());
            }
            if let Some(env_name) = reviewer_key_env
                && reviewer_key.is_some()
            {
                command.arg("--double-check-api-key-env").arg(env_name);
            }
            if double_check_auto_correct {
                command.arg("--auto-correct");
            }
        }
    }
    if no_cache {
        command.arg("--no-cache");
    }
    if let Some(revision) = model_revision {
        command.arg("--model-revision").arg(revision);
    }
    if let Some(book_id) = book_id {
        command.arg("--book-id").arg(book_id);
    }
    if auto_bible {
        command.arg("--auto-bible");
    }
    if let Some(mode) = bilingual_mode {
        command.arg("--mode").arg(bilingual_mode_arg(mode));
        if mode != bookforge_core::config::BilingualMode::Replace {
            if let Some(style) = bilingual_style {
                command
                    .arg("--bilingual-style")
                    .arg(bilingual_style_arg(style));
            }
            if mode == bookforge_core::config::BilingualMode::AppendText
                && let Some(ref sep) = bilingual_separator
            {
                command.arg("--bilingual-separator").arg(sep);
            }
        }
    }
    if field_value(&fields, "validate_output")
        .is_some_and(|value| matches!(value.as_str(), "true" | "on" | "1"))
    {
        command.arg("--validate-output");
    }
    if let Some(base_url) = openai_base_url {
        command.arg("--base-url").arg(base_url);
    }
    let api_key_env = (provider != "mock" && key.is_some())
        .then(|| provider_key_env(&provider).expect("provider was validated"));
    configure_dashboard_child_environment(&mut command, api_key_env.zip(key.as_deref()));
    if let Some((env_name, val)) = reviewer_key_env.zip(reviewer_key.as_deref()) {
        command.env(env_name, val);
    }

    // Point the run at the one canonical provider key copied into its otherwise
    // scrubbed environment. The child records the env-var name in its job
    // snapshot, so `bookforge resume` can use the same name later.
    if let Some(env) = api_key_env {
        command.arg("--api-key-env").arg(env);
    }

    // Detached: the run outlives this request. The short startup check catches
    // immediate argv/binary failures before the dashboard reports success.
    // Either failure mode below cleans up the freshly written upload so a
    // dead launch does not leave an orphaned book on disk.
    let mut child = match command.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = std::fs::remove_file(&input_path);
            let _ = std::fs::remove_file(&out_path);
            return Err(anyhow::Error::from(error)
                .context("failed to spawn translation process")
                .into());
        }
    };
    let pid = child.id();
    let (completed_immediately, completed_with_failures) = match classify_startup_exit(
        child_exit_status_after(&mut child, CHILD_STARTUP_CHECK).await?,
    ) {
        StartupExitOutcome::StillRunning => (false, false),
        StartupExitOutcome::Succeeded => (true, false),
        StartupExitOutcome::CompletedWithFailures => (true, true),
        StartupExitOutcome::Failed(status) => {
            // Only remove freshly written upload/output if no job record was
            // created yet; once registered, keep the job's artifacts intact.
            let registered = lookup_registered_job_id(&state.store_path, &input_path).await;
            if registered.is_none() {
                let _ = std::fs::remove_file(&input_path);
                let _ = std::fs::remove_file(&out_path);
            }
            return Err(anyhow::anyhow!(
                    "translation process exited immediately with {status}; check the serve console for details"
                )
                .into());
        }
    };
    let job_id = lookup_registered_job_id(&state.store_path, &input_path).await;
    drop(slot);

    Ok(Json(json!({
        "ok": true,
        "job_id": job_id,
        "input_path": input_path.display().to_string(),
        "output_path": out_path.display().to_string(),
        "provider": provider,
        "bilingual_mode": bilingual_mode.map(bilingual_mode_arg).unwrap_or("replace"),
        "converted_from_pdf": pdf_summary.is_some(),
        "pdf_conversion": pdf_summary,
        "pid": pid,
        "completed_immediately": completed_immediately,
        "completed_with_failures": completed_with_failures,
    }))
    .into_response())
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum StartupExitOutcome {
    StillRunning,
    Succeeded,
    CompletedWithFailures,
    Failed(std::process::ExitStatus),
}

pub(super) fn classify_startup_exit(
    status: Option<std::process::ExitStatus>,
) -> StartupExitOutcome {
    match status {
        None => StartupExitOutcome::StillRunning,
        Some(status) if status.success() => StartupExitOutcome::Succeeded,
        Some(status) if status.code() == Some(crate::exit_code::COMPLETED_WITH_FAILURES) => {
            StartupExitOutcome::CompletedWithFailures
        }
        Some(status) => StartupExitOutcome::Failed(status),
    }
}

pub(super) async fn lookup_registered_job_id(
    store_path: &Path,
    input_path: &Path,
) -> Option<String> {
    let store_path = store_path.to_path_buf();
    let target_input = input_path.to_path_buf();
    tokio::task::spawn_blocking(move || {
        let store = JobStore::open(store_path).ok()?;
        let summaries = store.list_job_summaries().ok()?;
        summaries
            .into_iter()
            .find(|(job, _)| job.input_path == target_input)
            .map(|(job, _)| job.id)
    })
    .await
    .ok()
    .flatten()
}

/// Estimate tokens and cost for an uploaded EPUB before the user commits to a
/// run. Shares [`estimate_epub_with_options`](super::estimate::estimate_epub_with_options)
/// with the CLI `estimate` command so profile, context, prompt rendering, and
/// review settings match the launched translation run. The upload lives only
/// inside a per-request private temp directory (SERVE-5): 0700 on Unix,
/// unpredictable name, deleted on drop whether parsing succeeds, fails, or panics.
async fn estimate_translate(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }

    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name = "upload.epub".to_string();
    let mut fields: HashMap<String, String> = HashMap::new();
    while let Some(field) = multipart.next_field().await? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            if let Some(fname) = field.file_name()
                && !fname.is_empty()
            {
                file_name = fname.to_string();
            }
            file_bytes = Some(field.bytes().await?.to_vec());
        } else {
            fields.insert(name, field.text().await?);
        }
    }

    let Some(bytes) = file_bytes.filter(|b| !b.is_empty()) else {
        return Ok(bad_request("upload an EPUB or PDF file"));
    };
    let provider = field_value(&fields, "provider").unwrap_or_else(|| "mock".to_string());
    if !supported_provider(&provider) {
        return Ok(bad_request("unsupported provider"));
    }
    let model = field_value(&fields, "model");
    let source = field_value(&fields, "source");
    let target = if fields.contains_key("target") {
        let Some(target) = field_value(&fields, "target") else {
            return Ok(bad_request("target language is required"));
        };
        target
    } else {
        "Italian".to_string()
    };
    let profile = match field_value(&fields, "profile") {
        Some(raw) => match parse_dashboard_profile(&raw) {
            Some(profile) => profile,
            None => return Ok(bad_request("unsupported profile")),
        },
        None => bookforge_core::TranslationProfile::V1Fast,
    };
    let context_window = match field_value(&fields, "context_window") {
        Some(raw) => match raw.parse::<usize>() {
            Ok(value) if value <= 16 => value,
            _ => {
                return Ok(bad_request(
                    "context_window must be an integer between 0 and 16",
                ));
            }
        },
        None => 3,
    };
    let qa = match field_value(&fields, "qa") {
        Some(raw) => match parse_dashboard_qa(&raw) {
            Some(mode) => Some(mode),
            None => return Ok(bad_request("unsupported qa mode")),
        },
        None => None,
    };
    let double_check = match field_value(&fields, "double_check") {
        Some(raw) => match parse_dashboard_double_check(&raw) {
            Some(mode) => Some(mode),
            None => return Ok(bad_request("unsupported double_check mode")),
        },
        None => None,
    };
    let reasoning = match field_value(&fields, "reasoning") {
        Some(raw) => match parse_dashboard_reasoning(&raw) {
            Some(mode) => Some(mode),
            None => return Ok(bad_request("unsupported reasoning mode")),
        },
        None => None,
    };
    let compact_prompts = match field_value(&fields, "compact_prompts") {
        Some(raw) => match raw.to_ascii_lowercase().as_str() {
            "true" | "1" | "on" => Some(true),
            "false" | "0" | "off" => Some(false),
            _ => return Ok(bad_request("invalid compact_prompts value")),
        },
        None => None,
    };
    let book_id = match field_value(&fields, "book_id") {
        Some(raw) if valid_book_id(&raw) => Some(raw),
        Some(_) => return Ok(bad_request("invalid book_id")),
        None => None,
    };
    let store_path_for_est = state.store_path.clone();
    let upload_dir_for_est = state.upload_dir.clone();
    let provider_for_passes = provider.clone();
    let provider_for_json = provider.clone();

    let result = tokio::task::spawn_blocking(move || {
        let temp = PrivateTempDir::create().context("failed to create a private temp directory")?;
        let path = temp.path.join("book.epub");
        let pdf_summary = pdf_ingest::prepare_uploaded_epub(
            &upload_dir_for_est,
            &bytes,
            &file_name,
            source.as_deref(),
            &path,
        )?;
        let options = super::estimate::EstimateOptions {
            source_language: source.as_deref(),
            target_language: &target,
            provider: &provider,
            model: model.as_deref(),
            pricing_path: None,
            profile,
            provider_preset: None,
            timeout_seconds: None,
            max_segment_tokens: None,
            context_tokens: None,
            context_window,
            context_budget_tokens: 1200,
            context_scope: bookforge_core::config::ContextScope::Chapter,
            compact_prompts,
            reasoning_mode: reasoning,
            qa_reasoning_mode: None,
            qa,
            double_check,
            glossary: &[],
            glossary_budget_tokens: 800,
            glossary_format: bookforge_core::GlossaryFormat::Json,
            style: &[],
            entities: &[],
            book_id: book_id.as_deref(),
            store_path: Some(&store_path_for_est),
        };
        let est = super::estimate::estimate_epub_with_options(&path, &options)?;
        Ok::<_, anyhow::Error>((est, pdf_summary))
    })
    .await?;

    let (est, pdf_summary) = match result {
        Ok(pair) => pair,
        Err(err) => return Ok(bad_request(&format!("could not estimate: {err}"))),
    };
    // Pass-cost planning surcharges (same heuristics and catalog as
    // `estimate --pass-costs`): one JSON entry per pass plus a REAL total
    // (primary + surcharges). Existing keys stay unchanged.
    let (passes, surcharge_total) =
        super::estimate::pass_cost_surcharges(&provider_for_passes, &est, None)?;
    let est_cost_usd_passes = passes
        .iter()
        .map(|(label, usd)| ((*label).to_string(), serde_json::Value::from(*usd)))
        .collect::<serde_json::Map<String, serde_json::Value>>();
    let est_cost_usd_total = match (est.cost_usd, surcharge_total) {
        (Some(primary), Some(surcharges)) => Some(primary + surcharges),
        _ => None,
    };
    let cost_usd_range = match (est.cost_low_usd, est.cost_high_usd) {
        (Some(low), Some(high)) => Some(json!({ "low": low, "high": high })),
        _ => None,
    };
    let deepseek_pricing_window = if provider_for_json == "deepseek" {
        let win = bookforge_core::providers::deepseek_off_peak_window_now(&est.model);
        let standard_usd = est_cost_usd_total.or(est.cost_usd);
        let off_peak_usd = standard_usd.map(|c| c * win.discount_multiplier);
        let effective_usd = if win.is_off_peak {
            off_peak_usd
        } else {
            standard_usd
        };
        Some(json!({
            "is_off_peak": win.is_off_peak,
            "window_utc": win.window_utc,
            "multiplier": win.discount_multiplier,
            "discount_percent": win.discount_percent,
            "standard_cost_usd": standard_usd,
            "off_peak_cost_usd": off_peak_usd,
            "effective_cost_usd": effective_usd,
            "minutes_until_change": win.minutes_until_change,
            "next_off_peak_start_ms": win.next_off_peak_start_ms,
        }))
    } else {
        None
    };
    Ok(Json(json!({
        "segments": est.segments,
        "primary_requests": est.primary_requests,
        "source_tokens": est.source_tokens,
        "prompt_overhead_tokens": est.prompt_overhead_tokens,
        "input_tokens": est.input_tokens,
        "output_tokens": est.output_tokens,
        "output_tokens_low": est.output_tokens_low,
        "output_tokens_high": est.output_tokens_high,
        "provider": provider_for_json,
        "model": est.model,
        "profile": est.profile.namespace_str(),
        "reasoning": est.reasoning_mode.as_str(),
        "reasoning_multiplier": est.reasoning_output_multiplier,
        "qa_reasoning": est.qa_reasoning_mode.as_str(),
        "context_window": est.context_window,
        "compact_prompts": est.compact_prompts,
        "qa": est.qa_mode.map(|mode| mode.as_str()).unwrap_or("all"),
        "pricing_source": est.pricing_label,
        "pricing_updated_at": est.pricing_updated_at,
        "cost_usd": est.cost_usd,
        "cost_usd_primary": est.cost_usd,
        "cost_usd_range": cost_usd_range,
        "est_cost_usd_passes": est_cost_usd_passes,
        "est_cost_usd_optional_passes": surcharge_total,
        "est_cost_usd_total": est_cost_usd_total,
        "deepseek_pricing_window": deepseek_pricing_window,
        "converted_from_pdf": pdf_summary.is_some(),
        "pdf_conversion": pdf_summary,
    }))
    .into_response())
}

fn parse_dashboard_profile(raw: &str) -> Option<bookforge_core::TranslationProfile> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "safe" => Some(bookforge_core::TranslationProfile::Safe),
        "balanced" => Some(bookforge_core::TranslationProfile::Balanced),
        "fastest" => Some(bookforge_core::TranslationProfile::Fastest),
        "free-tier" | "free_tier" => Some(bookforge_core::TranslationProfile::FreeTier),
        "turbo-text-only" | "turbo_text_only" => {
            Some(bookforge_core::TranslationProfile::TurboTextOnly)
        }
        "v1-fast" | "v1_fast" => Some(bookforge_core::TranslationProfile::V1Fast),
        _ => None,
    }
}

fn parse_dashboard_qa(raw: &str) -> Option<crate::QaMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Some(crate::QaMode::Off),
        "suspicious" => Some(crate::QaMode::Suspicious),
        "all" => Some(crate::QaMode::All),
        _ => None,
    }
}

fn parse_dashboard_double_check(raw: &str) -> Option<bookforge_core::DoubleCheckMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "off" => Some(bookforge_core::DoubleCheckMode::Off),
        "formatting" => Some(bookforge_core::DoubleCheckMode::Formatting),
        "semantic" => Some(bookforge_core::DoubleCheckMode::Semantic),
        "full" => Some(bookforge_core::DoubleCheckMode::Full),
        _ => None,
    }
}

pub(super) fn parse_dashboard_reasoning(raw: &str) -> Option<bookforge_core::ReasoningMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "auto" => Some(bookforge_core::ReasoningMode::Auto),
        "off" => Some(bookforge_core::ReasoningMode::Off),
        "on" => Some(bookforge_core::ReasoningMode::On),
        "low" => Some(bookforge_core::ReasoningMode::Low),
        "medium" => Some(bookforge_core::ReasoningMode::Medium),
        "high" => Some(bookforge_core::ReasoningMode::High),
        _ => None,
    }
}

fn parse_dashboard_bilingual_mode(raw: &str) -> Option<bookforge_core::config::BilingualMode> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "replace" => Some(bookforge_core::config::BilingualMode::Replace),
        "append-block" | "append_block" => Some(bookforge_core::config::BilingualMode::AppendBlock),
        "append-text" | "append_text" => Some(bookforge_core::config::BilingualMode::AppendText),
        _ => None,
    }
}

fn bilingual_mode_arg(mode: bookforge_core::config::BilingualMode) -> &'static str {
    match mode {
        bookforge_core::config::BilingualMode::Replace => "replace",
        bookforge_core::config::BilingualMode::AppendBlock => "append-block",
        bookforge_core::config::BilingualMode::AppendText => "append-text",
    }
}

fn parse_dashboard_bilingual_style(raw: &str) -> Option<bookforge_core::config::BilingualStyle> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "minimal" => Some(bookforge_core::config::BilingualStyle::Minimal),
        "prominent" => Some(bookforge_core::config::BilingualStyle::Prominent),
        "inline-only" | "inline_only" => Some(bookforge_core::config::BilingualStyle::InlineOnly),
        _ => None,
    }
}

fn bilingual_style_arg(style: bookforge_core::config::BilingualStyle) -> &'static str {
    match style {
        bookforge_core::config::BilingualStyle::Minimal => "minimal",
        bookforge_core::config::BilingualStyle::Prominent => "prominent",
        bookforge_core::config::BilingualStyle::InlineOnly => "inline-only",
    }
}

fn parse_dashboard_bilingual_separator(
    fields: &HashMap<String, String>,
) -> std::result::Result<Option<String>, &'static str> {
    let Some(raw) = fields.get("bilingual_separator") else {
        return Ok(None);
    };
    if raw.is_empty() {
        return Ok(None);
    }
    if raw.chars().count() > 32 || raw.chars().any(|c| c.is_control()) {
        return Err("bilingual_separator must be 1-32 printable characters");
    }
    Ok(Some(raw.clone()))
}

pub(super) fn supported_provider(provider: &str) -> bool {
    provider == "mock" || provider_key_env(provider).is_some()
}

pub(super) fn dashboard_base_url_uses_https(base_url: &str) -> bool {
    reqwest::Url::parse(base_url).is_ok_and(|url| url.scheme() == "https" && url.host().is_some())
}

pub(super) fn provider_key_env(provider: &str) -> Option<&'static str> {
    PROVIDER_KEY_ENVS
        .iter()
        .find_map(|(known, env)| (*known == provider).then_some(*env))
}

/// Resolve a translation provider key without persisting it.
///
/// A key supplied by the browser replaces the session's remembered key for that
/// provider. Otherwise the session key wins over the one expected in the serve
/// process's environment. Callers still choose the env-var name injected into
/// the scrubbed child, which lets resume honor the run snapshot.
pub(super) fn resolve_dashboard_provider_key(
    state: &AppState,
    provider: &str,
    supplied_key: Option<String>,
    expected_env: Option<&str>,
) -> Result<Option<String>> {
    let supplied_key = supplied_key.and_then(|key| {
        let key = key.trim();
        (!key.is_empty()).then(|| key.to_string())
    });
    if let Some(supplied_key) = supplied_key {
        lock_keys(state)?.insert(provider.to_string(), supplied_key.clone());
        return Ok(Some(supplied_key));
    }
    if let Some(remembered_key) = lock_keys(state)?.get(provider).cloned() {
        return Ok(Some(remembered_key));
    }
    Ok(expected_env
        .and_then(|env| std::env::var(env).ok())
        .filter(|value| !value.is_empty()))
}

pub(super) fn configure_dashboard_child_environment(
    command: &mut tokio::process::Command,
    provider_key: Option<(&str, &str)>,
) {
    configure_dashboard_child_environment_from(command, std::env::vars_os(), provider_key);
}

pub(super) fn configure_dashboard_child_environment_from(
    command: &mut tokio::process::Command,
    parent_environment: impl IntoIterator<Item = (OsString, OsString)>,
    provider_key: Option<(&str, &str)>,
) {
    command.env_clear();
    for (name, value) in parent_environment {
        if dashboard_child_environment_variable_allowed(&name) {
            command.env(name, value);
        }
    }

    if let Some((name, value)) = provider_key {
        command.env(name, value);
    }
}

/// Variables every platform must forward to a spawned job.
///
/// Unlike poppler or ffmpeg, this child is BookForge itself doing the actual
/// provider calls, so withholding network configuration does not harden
/// anything — it just breaks the run. `reqwest` reads the proxy variables
/// (in both cases) and some distributions rely on the `SSL_CERT_*` pair to
/// locate a trust store; drop them and a dashboard-launched job fails to
/// reach the provider on exactly the machines where the CLI works, which is
/// a miserable thing to debug. `RUST_LOG` is kept so a job launched from the
/// dashboard can be traced like any other.
const DASHBOARD_CHILD_NETWORK_VARIABLES: &[&str] = &[
    "HTTP_PROXY",
    "HTTPS_PROXY",
    "ALL_PROXY",
    "NO_PROXY",
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "RUST_LOG",
];

fn dashboard_child_environment_variable_allowed(name: &std::ffi::OsStr) -> bool {
    let name = name.to_string_lossy();

    // Proxy variables are conventionally read in either case, so match both.
    if DASHBOARD_CHILD_NETWORK_VARIABLES
        .iter()
        .any(|allowed| name.eq_ignore_ascii_case(allowed))
    {
        return true;
    }

    // Exactly one of the following blocks compiles, so each is written as the
    // function's trailing expression rather than an early return.
    #[cfg(windows)]
    {
        [
            "PATH",
            "SYSTEMROOT",
            "TEMP",
            "TMP",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
        ]
        .iter()
        .any(|allowed| name.eq_ignore_ascii_case(allowed))
    }

    #[cfg(unix)]
    {
        matches!(
            name.as_ref(),
            "PATH" | "HOME" | "LANG" | "LANGUAGE" | "TMPDIR"
        ) || name.starts_with("LC_")
    }

    #[cfg(not(any(windows, unix)))]
    {
        name == "PATH"
    }
}

async fn generate_book_bible_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    mut multipart: Multipart,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }

    let mut file_bytes: Option<Vec<u8>> = None;
    let mut file_name = "upload.epub".to_string();
    let mut fields: HashMap<String, String> = HashMap::new();
    while let Some(field) = multipart.next_field().await? {
        let name = field.name().unwrap_or_default().to_string();
        if name == "file" {
            if let Some(fname) = field.file_name()
                && !fname.is_empty()
            {
                file_name = fname.to_string();
            }
            file_bytes = Some(field.bytes().await?.to_vec());
        } else {
            fields.insert(name, field.text().await?);
        }
    }

    let Some(bytes) = file_bytes.filter(|b| !b.is_empty()) else {
        return Ok(bad_request("upload an EPUB or PDF file first"));
    };
    let Some(target) = field_value(&fields, "target") else {
        return Ok(bad_request("target language is required"));
    };
    let source = field_value(&fields, "source");
    let provider = field_value(&fields, "provider").unwrap_or_else(|| "mock".to_string());
    if !supported_provider(&provider) {
        return Ok(bad_request("unsupported provider"));
    }
    let model = field_value(&fields, "model")
        .or_else(|| (provider == "mock").then(|| "mock-identity".to_string()));
    let base_url = field_value(&fields, "base_url");
    if provider == "openai-compatible" {
        let Some(ref url) = base_url else {
            return Ok(bad_request("base URL is required for openai-compatible"));
        };
        if !dashboard_base_url_uses_https(url) {
            return Ok(bad_request("base URL must use https://"));
        }
        if model.is_none() {
            return Ok(bad_request("model is required for openai-compatible"));
        }
    } else if let Some(ref url) = base_url
        && !dashboard_base_url_uses_https(url)
    {
        return Ok(bad_request("base URL must use https://"));
    }

    let reasoning = match field_value(&fields, "reasoning") {
        Some(raw) => match parse_dashboard_reasoning(&raw) {
            Some(mode) => Some(mode),
            None => return Ok(bad_request("unsupported reasoning mode")),
        },
        None => Some(bookforge_core::ReasoningMode::Auto),
    };

    let key_env = provider_key_env(&provider);
    let supplied_key = (provider != "mock")
        .then(|| field_value(&fields, "api_key"))
        .flatten();
    let resolved_credential = if provider != "mock" {
        resolve_dashboard_provider_key(&state, &provider, supplied_key, key_env)?
    } else {
        None
    };
    if provider != "mock" && resolved_credential.is_none() {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({
                "error": format!("API key required for provider '{provider}'"),
                "requires_api_key": true,
                "provider": provider,
                "api_key_env": key_env,
            })),
        )
            .into_response());
    }

    let book_id = crate::commands::bible::deterministic_book_id_from_bytes(&bytes);
    let upload_dir_for_bible = state.upload_dir.clone();
    let source_for_pdf = source.clone();
    let (temp, epub_path) = match tokio::task::spawn_blocking(move || -> Result<_> {
        let temp = PrivateTempDir::create().context("failed to create a private temp directory")?;
        let path = temp.path.join("book.epub");
        let _ = pdf_ingest::prepare_uploaded_epub(
            &upload_dir_for_bible,
            &bytes,
            &file_name,
            source_for_pdf.as_deref(),
            &path,
        )?;
        Ok((temp, path))
    })
    .await?
    {
        Ok(pair) => pair,
        Err(err) => return Ok(bad_request(&err.to_string())),
    };

    let request = crate::commands::bible::BookBibleRequest {
        input_path: epub_path,
        source_language: source,
        target_language: target,
        provider,
        model,
        base_url,
        api_key_env: key_env.map(str::to_string),
        bearer_credential: resolved_credential,
        reasoning,
        book_id: Some(book_id),
        max_entities: 35,
        max_glossary_terms: 40,
    };

    let outcome = crate::commands::bible::execute_book_bible(
        request,
        tokio_util::sync::CancellationToken::new(),
    )
    .await;
    drop(temp);

    match outcome {
        Ok(report) => Ok(Json(report).into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

#[derive(Debug, Deserialize)]
struct ApplyBookBibleRequest {
    book_id: String,
    #[serde(default)]
    scope_kind: Option<String>,
    #[serde(default)]
    source_language: Option<String>,
    target_language: String,
    #[serde(default)]
    summary: Option<String>,
    #[serde(default)]
    entities: Vec<bookforge_llm::BookBibleEntity>,
    #[serde(default)]
    glossary_terms: Vec<bookforge_llm::BookBibleGlossaryTerm>,
    #[serde(default)]
    style: bookforge_llm::BookBibleStyle,
}

async fn apply_book_bible_route(
    State(state): State<AppState>,
    headers: HeaderMap,
    Json(body): Json<ApplyBookBibleRequest>,
) -> Result<Response, AppError> {
    if let Some(response) = reject_mutation(&headers, &state) {
        return Ok(response);
    }
    let book_id = body.book_id.trim().to_string();
    if !valid_book_id(&book_id) {
        return Ok(bad_request("invalid book_id"));
    }
    let target_language = body.target_language.trim().to_string();
    if target_language.is_empty() {
        return Ok(bad_request("target_language is required"));
    }
    let scope_kind_raw = body
        .scope_kind
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("book");
    let scope_kind = match scope_kind_raw.to_ascii_lowercase().as_str() {
        "book" => bookforge_core::GlossaryScopeKind::Book,
        "global" => bookforge_core::GlossaryScopeKind::Global,
        _ => return Ok(bad_request("scope_kind must be 'book' or 'global'")),
    };
    let source_language = body
        .source_language
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("auto")
        .to_string();

    let proposal = bookforge_llm::BookBibleProposal {
        summary: body.summary,
        entities: body.entities,
        glossary_terms: body.glossary_terms,
        style: body.style,
    };
    let store_path = state.store_path.clone();
    let book_id_for_store = book_id.clone();
    let outcome = tokio::task::spawn_blocking(move || -> Result<_> {
        let store = JobStore::open(store_path)?;
        let scope_id = if scope_kind == bookforge_core::GlossaryScopeKind::Global {
            None
        } else {
            Some(book_id_for_store.as_str())
        };
        crate::commands::bible::apply_book_bible_to_store(
            &store,
            scope_kind,
            scope_id,
            &source_language,
            &target_language,
            &proposal,
        )
    })
    .await?;

    match outcome {
        Ok(saved) => Ok(Json(json!({
            "ok": true,
            "book_id": book_id,
            "scope_kind": saved.scope_kind,
            "scope_id": saved.scope_id,
            "glossary_saved": saved.glossary_saved,
            "entities_saved": saved.entities_saved,
            "style_saved": saved.style_saved,
        }))
        .into_response()),
        Err(err) => Ok(bad_request(&err.to_string())),
    }
}

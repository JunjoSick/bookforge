use super::*;

/// Shared post-translation pipeline: QA, fallback, double-check, finish, report.
/// Both batch and non-batch paths call this after translation completes.
#[allow(clippy::too_many_arguments)]
pub(super) async fn finish_translation_pipeline<P>(
    provider: &P,
    ledger: &crate::accounting::JobLedgerHandle,
    cancel_token: &tokio_util::sync::CancellationToken,
    cli_args: &TranslateArgs,
    segments: &[Segment],
    translations: &mut Vec<SegmentTranslation>,
    store: &JobStore,
    job: &JobRecord,
    run_prompt_version: &str,
    settings: &ResolvedRunSettings,
    run_config: &TranslationRunConfig,
    config: &TranslationConfig,
    rebuild_options: &bookforge_epub::RebuildOptions,
    book: &bookforge_core::ir::Book,
    progress: Arc<dyn bookforge_core::ProgressSink>,
    started: std::time::Instant,
    snapshot: &mut RunConfigSnapshot,
    job_runtime_settings: &tokio::sync::watch::Receiver<crate::control::JobRuntimeSettings>,
    telemetry: &TelemetryLog,
    glossary_rules: &std::collections::HashMap<
        String,
        Vec<bookforge_core::glossary::GlossarySelectionRule>,
    >,
) -> Result<()>
where
    P: LlmProvider + Clone,
{
    translations.sort_by_key(|t| t.ordinal);

    let pause_signal = run_config.pause_signal.clone().unwrap_or_default();
    let mut controlled_run_config = run_config.clone();
    controlled_run_config.pause_signal = Some(pause_signal.clone());
    let mut control_poller = crate::control::ControlFilePoller::new_with_stop_cancel(
        store,
        &job.id,
        progress.clone(),
        cancel_token.clone(),
    );

    if !wait_for_finalize_stage_control(&mut control_poller, &pause_signal).await? {
        print_stopped_resume_hint(&job.id, human_stdout_enabled(cli_args.ui));
        return Ok(());
    }
    let qa_runtime = job_runtime_settings.borrow().clone();
    let qa_run_config =
        crate::control::freeze_run_config_for_stage(&controlled_run_config, &qa_runtime);
    // QA honors its own provider/model/endpoint/key/reasoning overrides.
    // By default QA runs with reasoning disabled (`Off`) so JSON verdicts do
    // not burn primary-pass chain-of-thought tokens unless `--qa-reasoning`
    // opts in. Mock runs always reuse the primary mock provider.
    let qa_endpoint = ReviewEndpoint::qa(&qa_runtime.settings.qa);
    let qa_reasoning = qa_runtime.settings.qa.effective_reasoning_mode();
    let needs_dedicated_qa_provider = qa_endpoint.is_overridden()
        || (snapshot.provider != "mock"
            && qa_reasoning != qa_runtime.settings.provider.reasoning_mode);
    let qa_reviews = if qa_runtime.qa == QaMode::Off {
        Vec::new()
    } else if needs_dedicated_qa_provider {
        let (qa_provider, qa_run_config) = configured_review_provider::<P>(
            snapshot,
            &qa_runtime.settings,
            &qa_run_config,
            qa_endpoint,
            qa_reasoning,
            cancel_token.clone(),
            ledger.observer(bookforge_llm::AttemptPhase::Qa),
        )?;
        qa_reviews_for_mode_with_max_output_tokens(
            ProgressRequestProvider::new(qa_provider, progress.clone()),
            segments,
            translations,
            &qa_run_config,
            &qa_runtime.settings.qa,
            qa_runtime.qa,
            cli_args.qa_max_output_tokens,
        )
        .await
    } else {
        qa_reviews_for_mode_with_max_output_tokens(
            ProgressRequestProvider::new(provider.clone(), progress.clone()),
            segments,
            translations,
            &qa_run_config,
            &qa_runtime.settings.qa,
            qa_runtime.qa,
            cli_args.qa_max_output_tokens,
        )
        .await
    };

    if let Some(reason) = ledger.budget_exceeded_reason() {
        crate::accounting::finalize_budget_exceeded_stop(
            store,
            &job.id,
            &reason,
            human_stdout_enabled(cli_args.ui),
        )?;
        return Ok(());
    }
    if !wait_for_finalize_stage_control(&mut control_poller, &pause_signal).await? {
        print_stopped_resume_hint(&job.id, human_stdout_enabled(cli_args.ui));
        return Ok(());
    }
    if qa_runtime.qa != QaMode::Off {
        crate::report::persist_qa_reviews_best_effort(store, &job.id, &qa_reviews);
    }
    let fallback_config = FallbackPassConfig::from_snapshot(snapshot.fallback.as_ref());
    let fallback_translations = run_fallback_pass_instrumented(
        cancel_token,
        fallback_config.as_ref(),
        segments,
        std::mem::take(translations),
        store,
        &job.id,
        run_prompt_version,
        settings,
        &controlled_run_config,
        Some(&mut control_poller),
        progress.clone(),
        telemetry,
        glossary_rules,
        Some(ledger),
        human_stdout_enabled(cli_args.ui),
    )
    .await?;
    *translations = fallback_translations;
    if let Some(reason) = ledger.budget_exceeded_reason() {
        crate::accounting::finalize_budget_exceeded_stop(
            store,
            &job.id,
            &reason,
            human_stdout_enabled(cli_args.ui),
        )?;
        return Ok(());
    }
    if job_was_stopped(store, &job.id)? {
        print_stopped_resume_hint(&job.id, human_stdout_enabled(cli_args.ui));
        return Ok(());
    }

    if !wait_for_finalize_stage_control(&mut control_poller, &pause_signal).await? {
        print_stopped_resume_hint(&job.id, human_stdout_enabled(cli_args.ui));
        return Ok(());
    }
    let double_check_runtime = job_runtime_settings.borrow().clone();
    let double_check_run_config =
        crate::control::freeze_run_config_for_stage(&controlled_run_config, &double_check_runtime);
    if !snapshot.finalize.double_check_complete
        && run_double_check_pass(DoubleCheckPass {
            provider,
            ledger,
            cancel_token,
            cli_args,
            segments,
            translations,
            store,
            job_id: &job.id,
            config: &double_check_run_config,
            settings: &double_check_runtime.settings,
            snapshot,
            progress: progress.clone(),
        })
        .await?
    {
        snapshot.finalize.double_check_complete = true;
        store.update_job_config_snapshot(&job.id, snapshot)?;
    }
    if let Some(reason) = ledger.budget_exceeded_reason() {
        crate::accounting::finalize_budget_exceeded_stop(
            store,
            &job.id,
            &reason,
            human_stdout_enabled(cli_args.ui),
        )?;
        return Ok(());
    }
    if job_was_stopped(store, &job.id)? {
        print_stopped_resume_hint(&job.id, human_stdout_enabled(cli_args.ui));
        return Ok(());
    }

    // The performance report reads the JSONL log while the reporter is still running.
    progress.flush().await?;
    let _publication = crate::commands::output::lock_job(store, &job.id)?;
    let validation_runtime = job_runtime_settings.borrow().clone();
    loop {
        if !wait_for_finalize_stage_control(&mut control_poller, &pause_signal).await? {
            print_stopped_resume_hint(&job.id, human_stdout_enabled(cli_args.ui));
            return Ok(());
        }
        let published = print_summary_rebuild_and_report(
            store,
            job,
            book,
            segments,
            translations,
            &qa_reviews,
            config,
            rebuild_options,
            validation_runtime.validate_output,
            cli_args.strict_epubcheck,
            human_stdout_enabled(cli_args.ui),
        )
        .inspect_err(|_| {
            let _ = store.mark_job_failed(&job.id);
        })?;
        if published {
            break;
        }
        if job_was_stopped(store, &job.id)? {
            print_stopped_resume_hint(&job.id, human_stdout_enabled(cli_args.ui));
            return Ok(());
        }
    }
    let summary = store
        .summary(&job.id)?
        .ok_or_else(|| anyhow::anyhow!("job '{}' summary unavailable", job.id))?;
    reconfigure::clear_overrides_for_job(&job.id)?;
    progress.emit(bookforge_core::ProgressEvent::ArtifactWritten {
        path: config.output.display().to_string(),
        timestamp_ms: bookforge_core::progress::now_ms(),
    });
    progress.emit(bookforge_core::ProgressEvent::TranslationFinished {
        succeeded: summary.succeeded,
        cached: summary.cached,
        needs_review: summary.needs_review,
        failed: summary.failed,
        input_tokens: summary.input_tokens,
        output_tokens: summary.output_tokens,
        elapsed_ms: started.elapsed().as_millis() as u64,
        timestamp_ms: bookforge_core::progress::now_ms(),
    });

    // UI-21: finishing with unresolved segments is not a clean success. The
    // artifacts are written, but scripts can distinguish this outcome from 0.
    if summary.failed > 0 || summary.needs_review > 0 {
        crate::exit_code::request(crate::exit_code::COMPLETED_WITH_FAILURES);
    }

    Ok(())
}

pub(super) async fn wait_for_finalize_stage_control(
    control: &mut crate::control::ControlFilePoller<'_>,
    signal: &bookforge_llm::PauseSignal,
) -> Result<bool> {
    // Test-only timing hook: release builds must not honor undocumented
    // environment-controlled delays (CLI-18); the test suite keeps working
    // because dev/test builds compile with debug assertions enabled.
    #[cfg(any(test, debug_assertions))]
    {
        if let Some(delay_ms) = std::env::var("BOOKFORGE_TEST_FINALIZE_BOUNDARY_DELAY_MS")
            .ok()
            .and_then(|value| value.parse::<u64>().ok())
        {
            tokio::time::sleep(std::time::Duration::from_millis(delay_ms)).await;
        }
    }
    Ok(!matches!(
        control.wait_until_running_or_stopped(signal).await?,
        bookforge_llm::PauseState::Stopped
    ))
}

struct DoubleCheckPass<'a, P> {
    provider: &'a P,
    ledger: &'a crate::accounting::JobLedgerHandle,
    cancel_token: &'a tokio_util::sync::CancellationToken,
    cli_args: &'a TranslateArgs,
    segments: &'a [Segment],
    translations: &'a mut [SegmentTranslation],
    store: &'a JobStore,
    job_id: &'a str,
    config: &'a TranslationRunConfig,
    settings: &'a ResolvedRunSettings,
    snapshot: &'a RunConfigSnapshot,
    progress: Arc<dyn bookforge_core::ProgressSink>,
}

/// The provider a review stage (QA or double-check) talks to.
#[derive(Clone)]
enum ReviewProvider<P> {
    Primary(P),
    Mock(MockProvider),
    OpenAi(OpenAiCompatibleProvider),
}

impl<P> LlmProvider for ReviewProvider<P>
where
    P: LlmProvider,
{
    async fn complete(
        &self,
        request: CompletionRequest,
    ) -> std::result::Result<CompletionResponse, LlmError> {
        match self {
            Self::Primary(provider) => provider.complete(request).await,
            Self::Mock(provider) => provider.complete(request).await,
            Self::OpenAi(provider) => provider.complete(request).await,
        }
    }

    fn capabilities(&self) -> ProviderCapabilities {
        match self {
            Self::Primary(provider) => provider.capabilities(),
            Self::Mock(provider) => provider.capabilities(),
            Self::OpenAi(provider) => provider.capabilities(),
        }
    }

    fn is_reasoning(&self) -> bool {
        match self {
            Self::Primary(provider) => provider.is_reasoning(),
            Self::Mock(provider) => provider.is_reasoning(),
            Self::OpenAi(provider) => provider.is_reasoning(),
        }
    }
}

async fn run_double_check_pass<P>(pass: DoubleCheckPass<'_, P>) -> Result<bool>
where
    P: LlmProvider + Clone,
{
    let DoubleCheckPass {
        provider,
        ledger,
        cancel_token,
        cli_args,
        segments,
        translations,
        store,
        job_id,
        config,
        settings,
        snapshot,
        progress,
    } = pass;
    if settings.double_check.mode == DoubleCheckMode::Off {
        return Ok(true);
    }
    // UI-22: double-check progress is human-only stdout; `--ui json` must
    // stay a parseable event stream end to end. The audited requests still
    // surface as double-check-prefixed RequestStarted/Finished events.
    let print_stdout = human_stdout_enabled(cli_args.ui);

    let endpoint = ReviewEndpoint::double_check(&settings.double_check);
    let dc_reasoning = settings
        .double_check
        .effective_reasoning_mode(settings.provider.reasoning_mode);
    let (dc_provider, double_check_config) =
        if endpoint.is_overridden() || settings.double_check.reasoning_mode.is_some() {
            configured_review_provider(
                snapshot,
                settings,
                config,
                endpoint,
                dc_reasoning,
                cancel_token.clone(),
                ledger.observer(bookforge_llm::AttemptPhase::DoubleCheck),
            )?
        } else {
            (ReviewProvider::Primary(provider.clone()), config.clone())
        };

    if print_stdout {
        println!("Double-check: auditing translations...");
    }
    let corrections = match run_double_check(
        ProgressRequestProvider::new(dc_provider, progress.clone()),
        segments,
        translations,
        &double_check_config,
        &settings.double_check,
    )
    .await
    {
        Ok(corrections) => corrections,
        Err(_)
            if config
                .pause_signal
                .as_ref()
                .is_some_and(bookforge_llm::PauseSignal::is_stopped) =>
        {
            return Ok(false);
        }
        Err(e) => return Err(anyhow::anyhow!("double-check failed: {e}")),
    };

    let applied = corrections
        .iter()
        .filter(|c| matches!(c.status, bookforge_llm::CorrectionStatus::Applied))
        .count();
    let rejected = corrections
        .iter()
        .filter(|c| {
            matches!(
                c.status,
                bookforge_llm::CorrectionStatus::RejectedValidationFailed(_)
            )
        })
        .count();
    let unresolved = corrections
        .iter()
        .filter(|c| matches!(c.status, bookforge_llm::CorrectionStatus::Unresolved))
        .count();

    let changed_segment_ids = apply_double_check_corrections(translations, &corrections);
    persist_corrected_translations(store, job_id, config, translations, &changed_segment_ids)?;

    // Persist any non-applied audit findings into `qa_findings` (`editorial_*`)
    // instead of dropping them when `--auto-correct` is false or a correction
    // was rejected, so they surface directly in the Review studio.
    let reviewer_model = double_check_config.model.as_str();
    let inputs: Vec<bookforge_store::EditorialQaFindingInput<'_>> = corrections
        .iter()
        .filter(|record| !matches!(record.status, bookforge_llm::CorrectionStatus::Applied))
        .flat_map(|record| {
            record
                .issues
                .iter()
                .map(move |issue| bookforge_store::EditorialQaFindingInput {
                    segment_id: record.segment_id.0.as_str(),
                    block_id: Some(record.block_id.0.as_str()),
                    kind: issue.kind.as_str(),
                    severity: issue.severity.as_str(),
                    message: issue.message.as_str(),
                    source_excerpt: issue.source_excerpt.as_deref(),
                    translation_excerpt: issue.translation_excerpt.as_deref(),
                    suggested_translation: None,
                    reviewer_model: Some(reviewer_model),
                })
        })
        .collect();
    if !inputs.is_empty() {
        let _ = store.replace_editorial_findings(job_id, &inputs);
    }

    // Deterministic stop/lifecycle ordering (wave-2 LLM-9 follow-up): the
    // correction chunks' ok-status RequestFinished events are *not*
    // important to the JSONL flush policy and could otherwise sit in the
    // writer buffer while finalize advanced into its terminal stage, making
    // externally observed completion of corrections race with the final
    // outcome. Emitting one important event here drains that buffer now,
    // so any control request recorded after corrected blocks are visible is
    // guaranteed a pre-terminal observation window.
    if !changed_segment_ids.is_empty() {
        progress.emit(bookforge_core::ProgressEvent::Warning {
            kind: "double_check_corrections_persisted".to_string(),
            message: format!(
                "{applied} applied correction{} persisted for {} segment{}",
                if applied == 1 { "" } else { "s" },
                changed_segment_ids.len(),
                if changed_segment_ids.len() == 1 {
                    ""
                } else {
                    "s"
                },
            ),
            timestamp_ms: bookforge_core::progress::now_ms(),
        });
    }

    if print_stdout {
        println!(
            "  Corrections: {applied} applied, {rejected} rejected, {unresolved} unresolved, {} segments updated",
            changed_segment_ids.len()
        );
    }

    Ok(true)
}

/// A review stage's endpoint overrides. Unset fields inherit the job's
/// saved translation endpoint.
struct ReviewEndpoint<'a> {
    provider: Option<&'a str>,
    model: Option<&'a str>,
    base_url: Option<&'a str>,
    api_key_env: Option<&'a str>,
}

impl<'a> ReviewEndpoint<'a> {
    fn qa(qa: &'a bookforge_core::config::QaRunConfig) -> Self {
        Self {
            provider: qa.provider.as_deref(),
            model: qa.model.as_deref(),
            base_url: qa.base_url.as_deref(),
            api_key_env: qa.api_key_env.as_deref(),
        }
    }

    fn double_check(double_check: &'a bookforge_core::config::DoubleCheckConfig) -> Self {
        Self {
            provider: double_check.provider.as_deref(),
            model: double_check.model.as_deref(),
            base_url: double_check.base_url.as_deref(),
            api_key_env: double_check.api_key_env.as_deref(),
        }
    }

    fn is_overridden(&self) -> bool {
        self.provider.is_some()
            || self.model.is_some()
            || self.base_url.is_some()
            || self.api_key_env.is_some()
    }
}

/// Build the provider and run config for an overridden review endpoint.
/// Each unset override falls back to the job's saved translation endpoint
/// (provider, model, base URL, key variable), so QA and double-check resolve
/// the same way.
#[allow(clippy::too_many_arguments)]
fn configured_review_provider<P: LlmProvider>(
    snapshot: &RunConfigSnapshot,
    settings: &ResolvedRunSettings,
    primary: &TranslationRunConfig,
    endpoint: ReviewEndpoint<'_>,
    reasoning_mode: bookforge_core::ReasoningMode,
    cancel_token: tokio_util::sync::CancellationToken,
    attempt_observer: Arc<dyn bookforge_llm::WireAttemptObserver>,
) -> Result<(ReviewProvider<P>, TranslationRunConfig)> {
    let provider_name = endpoint.provider.unwrap_or(&snapshot.provider);
    let model = endpoint.model.unwrap_or(&snapshot.model);
    let provider = if provider_name == "mock" {
        ReviewProvider::Mock(
            MockProvider::new(mock_mode(model), &primary.target_language)
                .with_attempt_observer(attempt_observer),
        )
    } else {
        let config = provider_config(
            provider_name,
            Some(model),
            endpoint.base_url.or(snapshot.base_url.as_deref()),
            endpoint.api_key_env.or(snapshot.api_key_env.as_deref()),
            settings.provider.timeout_seconds,
            settings.provider.provider_max_attempts,
            reasoning_mode,
            settings.provider.retry_after_policy,
            settings.provider.max_backoff_seconds,
            settings.provider.max_idle_per_host,
            settings.provider.json_mode,
        )?;
        ReviewProvider::OpenAi(
            OpenAiCompatibleProvider::new_with_cancel(config, cancel_token)
                .map_err(|e| anyhow::anyhow!("{e}"))?
                .with_attempt_observer(attempt_observer),
        )
    };
    let config = review_run_config(
        primary,
        provider_name.to_owned(),
        model.to_owned(),
        endpoint.is_overridden(),
    );
    Ok((provider, config))
}

fn review_run_config(
    primary: &TranslationRunConfig,
    provider: String,
    model: String,
    separate_endpoint: bool,
) -> TranslationRunConfig {
    let mut config = primary.clone();
    config.provider = provider;
    config.model = model;
    // A model label can name different deployments at different endpoints;
    // only the reused primary provider has the primary model's known limit.
    if separate_endpoint {
        config.model_context_tokens = None;
    }
    config
}

pub(crate) fn apply_double_check_corrections(
    translations: &mut [SegmentTranslation],
    corrections: &[bookforge_llm::CorrectionRecord],
) -> Vec<String> {
    let mut changed_segment_ids = std::collections::BTreeSet::new();

    for correction in corrections {
        if !matches!(correction.status, bookforge_llm::CorrectionStatus::Applied) {
            continue;
        }
        let Some(corrected) = correction.corrected_translation.as_deref() else {
            continue;
        };
        let Some(translation) = translations
            .iter_mut()
            .find(|translation| translation.segment_id == correction.segment_id)
        else {
            continue;
        };
        let Some(block) = translation
            .blocks
            .iter_mut()
            .find(|block| block.block_id == correction.block_id)
        else {
            continue;
        };
        if block.text != corrected {
            block.text = corrected.to_string();
            changed_segment_ids.insert(translation.segment_id.0.clone());
        }
    }

    changed_segment_ids.into_iter().collect()
}

pub(crate) fn persist_corrected_translations(
    store: &JobStore,
    job_id: &str,
    config: &TranslationRunConfig,
    translations: &[SegmentTranslation],
    changed_segment_ids: &[String],
) -> Result<()> {
    for segment_id in changed_segment_ids {
        let Some(translation) = translations
            .iter()
            .find(|translation| translation.segment_id.0 == *segment_id)
        else {
            continue;
        };
        let joined = translation.joined_text();
        store.save_translation(SaveTranslation {
            job_id,
            segment_id: &translation.segment_id.0,
            translated_text: &joined,
            blocks: &translation.blocks,
            provider: &config.provider,
            model: &config.model,
            prompt_version: &config.prompt_version,
            input_tokens: translation.input_tokens,
            input_cached_tokens: translation.input_cached_tokens,
            output_tokens: translation.output_tokens,
            tokens_estimated: translation.tokens_estimated,
        })?;
    }

    Ok(())
}

pub(crate) async fn qa_reviews_for_mode_with_max_output_tokens<P>(
    provider: P,
    segments: &[Segment],
    translations: &[SegmentTranslation],
    config: &TranslationRunConfig,
    qa_config: &bookforge_core::config::QaRunConfig,
    qa_mode: QaMode,
    max_output_tokens: Option<u32>,
) -> Vec<QaSegmentReview>
where
    P: LlmProvider,
{
    match qa_mode {
        QaMode::Off => Vec::new(),
        QaMode::All => {
            qa_segments_parallel_with_max_output_tokens(
                provider,
                segments,
                translations,
                config,
                qa_config,
                max_output_tokens,
            )
            .await
        }
        QaMode::Suspicious => {
            let candidates = suspicious_qa_candidates(segments, translations);
            qa_segments_parallel_with_max_output_tokens(
                provider,
                segments,
                &candidates,
                config,
                qa_config,
                max_output_tokens,
            )
            .await
        }
    }
}

pub(super) fn suspicious_qa_candidates(
    segments: &[Segment],
    translations: &[SegmentTranslation],
) -> Vec<SegmentTranslation> {
    let by_segment = segments
        .iter()
        .map(|segment| (segment.id.0.as_str(), segment))
        .collect::<std::collections::HashMap<_, _>>();
    translations
        .iter()
        .filter(|translation| {
            matches!(
                translation.status,
                SegmentStatus::Succeeded
                    | SegmentStatus::SkippedCached
                    | SegmentStatus::NeedsReview
            ) && !translation.joined_text().trim().is_empty()
        })
        .filter(|translation| {
            let Some(segment) = by_segment.get(translation.segment_id.0.as_str()) else {
                return false;
            };
            let translated_text = translation.joined_text();
            let source_len = segment.source.text.chars().count().max(1);
            let translated_len = translated_text.chars().count();
            let ratio = translated_len as f64 / source_len as f64;
            translation.status == SegmentStatus::NeedsReview
                || !(0.75..=1.5).contains(&ratio)
                || translation.template == "translate_run_preserving"
                || segment.constraints.preserve_spans.len() >= 4
                || marker_structure_changed(segment, translation)
                || number_reference_changed(&segment.source.text, &translated_text)
        })
        .cloned()
        .collect()
}

/// A source number (a date, a quantity) missing from the translation after
/// the report's decimal-format normalization. It requests contextual review,
/// not rejection: a year can be correctly written in words. Localized
/// decimals alone do not select a segment.
fn number_reference_changed(source: &str, translation: &str) -> bool {
    let source = bookforge_core::marker::strip_marker_tokens(source);
    let translation = bookforge_core::marker::strip_marker_tokens(translation);
    let target_numbers = crate::report::numbers(&translation);
    crate::report::numbers(&source)
        .iter()
        .any(|number| !crate::report::token_present(number, &target_numbers))
}

#[derive(Debug, Clone, Eq, Ord, PartialEq, PartialOrd)]
struct MarkerSignature {
    block_index: usize,
    id: String,
    shape: MarkerShape,
}

#[derive(Debug, Clone, Eq, Ord, PartialEq, PartialOrd)]
enum MarkerShape {
    PairedM,
    PairedKeep,
    EmptyRef,
}

fn marker_structure_changed(segment: &Segment, translation: &SegmentTranslation) -> bool {
    let Some(mut expected) = marker_signatures_for_blocks(
        segment
            .source
            .blocks
            .iter()
            .map(|block| block.text.as_str()),
    ) else {
        return true;
    };
    let Some(mut actual) =
        marker_signatures_for_blocks(translation.blocks.iter().map(|block| block.text.as_str()))
    else {
        return true;
    };
    expected.sort();
    actual.sort();
    expected != actual
}

fn marker_signatures_for_blocks<'a>(
    blocks: impl Iterator<Item = &'a str>,
) -> Option<Vec<MarkerSignature>> {
    let mut signatures = Vec::new();
    for (block_index, text) in blocks.enumerate() {
        signatures.extend(marker_signatures_in_text(block_index, text)?);
    }
    Some(signatures)
}

fn marker_signatures_in_text(block_index: usize, text: &str) -> Option<Vec<MarkerSignature>> {
    let mut signatures = Vec::new();
    let mut open_stack: Vec<String> = Vec::new();
    let mut rest = text;

    while let Some(index) = rest.find('<') {
        let tag = &rest[index..];
        if let Some(open) = parse_paired_marker_open(tag) {
            let shape = if open.tag_name == "keep" {
                MarkerShape::PairedKeep
            } else {
                MarkerShape::PairedM
            };
            signatures.push(MarkerSignature {
                block_index,
                id: open.id,
                shape,
            });
            open_stack.push(open.tag_name);
            rest = &tag[open.len..];
        } else if let Some(empty) = parse_empty_marker(tag) {
            signatures.push(MarkerSignature {
                block_index,
                id: empty.id,
                shape: MarkerShape::EmptyRef,
            });
            rest = &tag[empty.len..];
        } else if let Some(close) = parse_marker_close(tag) {
            if open_stack.pop().as_deref() != Some(close.tag_name.as_str()) {
                return None;
            }
            rest = &tag[close.len..];
        } else {
            rest = &tag[1..];
        }
    }

    if open_stack.is_empty() {
        Some(signatures)
    } else {
        None
    }
}

pub(super) fn mark_unfinished_segments_failed(
    store: &JobStore,
    job_id: &str,
    segments: &[Segment],
    error: &str,
) -> Result<()> {
    let segment_ids = segments
        .iter()
        .map(|segment| segment.id.0.clone())
        .collect::<Vec<_>>();
    store.mark_unfinished_segments_failed(job_id, &segment_ids, error)?;
    // The run is dead at this point; leaving the job row stuck on "running"
    // hides the failure from doctor/dashboard (CLI-5). Store-side guards keep
    // an already-final outcome intact.
    let _ = store.mark_job_failed(job_id);
    Ok(())
}

#[cfg(test)]
pub(crate) fn compute_finished_job_status(
    store: &JobStore,
    job_id: &str,
    translations: &[SegmentTranslation],
) -> Result<bookforge_store::JobStatus> {
    crate::commands::workflow::compute_finished_job_status(store, job_id, translations, false)
}

#[cfg(test)]
pub(crate) fn mark_job_finished(
    store: &JobStore,
    job_id: &str,
    translations: &[SegmentTranslation],
) -> Result<bool> {
    if job_was_stopped(store, job_id)? || job_is_paused(store, job_id)? {
        return Ok(false);
    }
    match compute_finished_job_status(store, job_id, translations)? {
        bookforge_store::JobStatus::NeedsReview => store.mark_job_needs_review(job_id)?,
        _ => store.mark_job_complete(job_id)?,
    }
    Ok(!job_was_stopped(store, job_id)? && !job_is_paused(store, job_id)?)
}

pub(crate) fn job_was_stopped(store: &JobStore, job_id: &str) -> Result<bool> {
    Ok(store
        .get_job(job_id)?
        .is_some_and(|job| job.status == "stopped"))
}

#[cfg(test)]
fn job_is_paused(store: &JobStore, job_id: &str) -> Result<bool> {
    Ok(store
        .get_job(job_id)?
        .is_some_and(|job| job.status == "paused"))
}

pub(crate) fn print_stopped_resume_hint(job_id: &str, print_stdout: bool) {
    if print_stdout {
        println!("Stopped. Progress has been saved to job: {job_id}");
        println!("Resume with: bookforge resume {job_id}");
    }
}

#[cfg(test)]
mod suspicious_tests {
    use super::*;
    use bookforge_core::{
        config::{QaRunConfig, TranslationProfile},
        ir::{BlockId, SectionId},
        segment::{
            BlockTranslation, SegmentBlock, SegmentConstraints, SegmentContext, SegmentId,
            SegmentMetadata, SegmentSource, SegmentTextRun,
        },
    };

    #[test]
    fn suspicious_candidates_include_each_targeting_signal() {
        let needs_review = test_segment("needs_review", 0, "Ordinary source prose.");
        let odd_ratio = test_segment("odd_ratio", 1, "A source segment with normal prose.");
        let run_preserving = test_segment("run_preserving", 2, "Ordinary source prose.");
        let mut preserved_spans = test_segment("preserved_spans", 3, "Ordinary source prose.");
        preserved_spans.constraints.preserve_spans = vec![
            "one".to_string(),
            "two".to_string(),
            "three".to_string(),
            "four".to_string(),
        ];
        let marker_change = test_segment("marker_change", 4, "<m1>Ordinary source prose.</m1>");

        let translations = vec![
            test_translation(
                &needs_review,
                "Ordinary target prose.",
                "translate_segment",
                SegmentStatus::NeedsReview,
            ),
            test_translation(
                &odd_ratio,
                "Short",
                "translate_segment",
                SegmentStatus::Succeeded,
            ),
            test_translation(
                &run_preserving,
                "Ordinary target prose.",
                "translate_run_preserving",
                SegmentStatus::Succeeded,
            ),
            test_translation(
                &preserved_spans,
                "Ordinary target prose.",
                "translate_segment",
                SegmentStatus::Succeeded,
            ),
            test_translation(
                &marker_change,
                "<m2>Ordinary target prose.</m2>",
                "translate_segment",
                SegmentStatus::Succeeded,
            ),
        ];
        let segments = vec![
            needs_review,
            odd_ratio,
            run_preserving,
            preserved_spans,
            marker_change,
        ];

        let candidate_ids = suspicious_qa_candidates(&segments, &translations)
            .into_iter()
            .map(|translation| translation.segment_id.0)
            .collect::<Vec<_>>();

        assert_eq!(
            candidate_ids,
            [
                "needs_review",
                "odd_ratio",
                "run_preserving",
                "preserved_spans",
                "marker_change",
            ]
        );
    }

    #[test]
    fn suspicious_candidates_do_not_select_ordinary_prose() {
        let segments = (0..12)
            .map(|ordinal| {
                test_segment(
                    &format!("ordinary_{ordinal}"),
                    ordinal,
                    &format!("Ordinary prose segment {ordinal} has a routine translation length."),
                )
            })
            .collect::<Vec<_>>();
        let translations = segments
            .iter()
            .map(|segment| {
                test_translation(
                    segment,
                    &segment.source.text,
                    "translate_segment",
                    SegmentStatus::Succeeded,
                )
            })
            .collect::<Vec<_>>();

        assert!(suspicious_qa_candidates(&segments, &translations).is_empty());
    }

    #[test]
    fn suspicious_candidates_include_changed_dates_but_allow_localized_numbers() {
        let year = test_segment(
            "year_changed",
            0,
            "The forecast places these changes in the approaching 2030s, with several possible outcomes.",
        );
        let decimal = test_segment(
            "localized_decimal",
            1,
            "The current price is 1,000.50 euros per item.",
        );
        let unchanged_year = test_segment(
            "year_preserved",
            2,
            "The forecast places these changes in the approaching 2030s.",
        );
        let translations = vec![
            test_translation(
                &year,
                "La previsione colloca questi cambiamenti verso gli anni Dieci, con vari esiti possibili.",
                "translate_batch_plain",
                SegmentStatus::Succeeded,
            ),
            test_translation(
                &decimal,
                "Il prezzo attuale è 1.000,50 euro per articolo.",
                "translate_batch_plain",
                SegmentStatus::Succeeded,
            ),
            test_translation(
                &unchanged_year,
                "La previsione colloca questi cambiamenti negli anni 2030.",
                "translate_batch_plain",
                SegmentStatus::Succeeded,
            ),
        ];
        let candidates = suspicious_qa_candidates(&[year, decimal, unchanged_year], &translations);
        assert_eq!(
            candidates
                .iter()
                .map(|item| item.segment_id.0.as_str())
                .collect::<Vec<_>>(),
            ["year_changed"]
        );
    }

    #[tokio::test]
    async fn suspicious_mode_sends_needs_review_segments_to_qa() {
        let segment = test_segment(
            "validator_flagged",
            0,
            "The deterministic validator flagged this translation.",
        );
        let translation = test_translation(
            &segment,
            "Il validatore deterministico ha segnalato questa traduzione.",
            "translate_segment",
            SegmentStatus::NeedsReview,
        );

        let reviews = qa_reviews_for_mode_with_max_output_tokens(
            MockProvider::new(MockMode::Identity, "Italian"),
            std::slice::from_ref(&segment),
            std::slice::from_ref(&translation),
            &test_run_config(),
            &QaRunConfig {
                max_output_tokens: None,
                reasoning_mode: None,
                concurrency: 1,
                batch_target_tokens: 10_000,
                model: None,
                provider: None,
                base_url: None,
                api_key_env: None,
            },
            QaMode::Suspicious,
            None,
        )
        .await;

        assert_eq!(reviews.len(), 1);
        assert_eq!(reviews[0].segment_id.0, "validator_flagged");
        assert_eq!(translation.status, SegmentStatus::NeedsReview);
    }

    fn test_segment(id: &str, ordinal: usize, text: &str) -> Segment {
        let block_id = BlockId(format!("block_{ordinal}"));
        Segment {
            id: SegmentId(id.to_string()),
            section_id: SectionId("section_0".to_string()),
            ordinal,
            block_ids: vec![block_id.clone()],
            source: SegmentSource {
                text: text.to_string(),
                blocks: vec![SegmentBlock {
                    block_id,
                    kind: "paragraph".to_string(),
                    text: text.to_string(),
                    text_runs: vec![SegmentTextRun {
                        id: format!("run_{ordinal}"),
                        text: text.to_string(),
                    }],
                    protected_spans: Vec::new(),
                }],
                token_estimate: 16,
            },
            context: SegmentContext::default(),
            metadata: SegmentMetadata::default(),
            constraints: SegmentConstraints::default(),
            checksum: format!("checksum_{ordinal}"),
        }
    }

    fn test_translation(
        segment: &Segment,
        text: &str,
        template: &str,
        status: SegmentStatus,
    ) -> SegmentTranslation {
        SegmentTranslation {
            segment_id: segment.id.clone(),
            ordinal: segment.ordinal,
            block_ids: segment.block_ids.clone(),
            blocks: vec![BlockTranslation {
                block_id: segment.block_ids[0].clone(),
                text: text.to_string(),
            }],
            checksum: segment.checksum.clone(),
            status,
            template: template.to_string(),
            error: (status == SegmentStatus::NeedsReview)
                .then(|| "deterministic validation finding".to_string()),
            input_tokens: Some(10),
            input_cached_tokens: Some(0),
            output_tokens: Some(10),
            tokens_estimated: false,
            findings: Vec::new(),
        }
    }

    fn test_run_config() -> TranslationRunConfig {
        TranslationRunConfig {
            source_language: Some("English".to_string()),
            target_language: "Italian".to_string(),
            provider: "mock".to_string(),
            model: "mock-identity".to_string(),
            prompt_version: "v1".to_string(),
            temperature: 0.0,
            scheduler: SchedulerConfig::default(),
            profile: TranslationProfile::Balanced,
            model_context_tokens: None,
            max_output_tokens: None,
            batch_max_output_tokens: None,
            compact_prompts: false,
            glossary: GlossaryRunConfig::default(),
            context: ContextRunConfig::default(),
            context_registry: None,
            style: None,
            entities: None,
            pause_signal: None,
            runtime_settings: None,
        }
    }

    #[test]
    fn separate_review_endpoint_does_not_inherit_primary_context_limit() {
        let mut primary = test_run_config();
        primary.model_context_tokens = Some(32_768);
        primary.max_output_tokens = Some(1_024);
        for separate in [false, true] {
            let review = review_run_config(
                &primary,
                primary.provider.clone(),
                primary.model.clone(),
                separate,
            );
            assert_eq!(
                review.model_context_tokens,
                if separate { None } else { Some(32_768) }
            );
            assert_eq!(review.max_output_tokens, Some(1_024));
        }
    }
}

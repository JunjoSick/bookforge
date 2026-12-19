use std::{collections::HashMap, fs, path::PathBuf};

use anyhow::{Context, Result};
use bookforge_core::segment::{BlockTranslation, Segment, build_segments};
use bookforge_epub::{
    rebuild_epub_with_report, validate_block_translations, validate_translated_epub,
};
use bookforge_store::{
    JobStatus, JobStore, SaveManualCorrection, SegmentStatus, StoredSegmentTranslation,
};
use clap::Args;
use serde::{Deserialize, Serialize};

use crate::{
    performance::performance_summary_from_events,
    report::{ReportInput, TranslationQaInput},
};

use super::{
    output::{DurablePublishPlan, Publication, PublishPrepare},
    resolve_job_input,
    translate::rebuild_options_from_snapshot,
};

#[derive(Debug, Args)]
pub struct CorrectArgs {
    /// Translation job containing the segment to correct.
    pub job_id: String,

    /// Stable segment ID shown by the review page or job report.
    #[arg(long)]
    pub segment: String,

    /// Replacement text for a segment that contains exactly one block.
    #[arg(
        long,
        conflicts_with = "from_file",
        required_unless_present = "from_file"
    )]
    pub text: Option<String>,

    /// Plain text, or a JSON correction document for a multi-block segment.
    #[arg(long, value_name = "PATH", conflicts_with = "text")]
    pub from_file: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
pub(crate) struct CorrectionBlock {
    pub block_id: String,
    pub text: String,
}

#[derive(Debug, Clone, Deserialize)]
struct CorrectionFile {
    blocks: Vec<CorrectionBlock>,
}

#[derive(Debug, Clone)]
pub(crate) enum CorrectionPayload {
    Text(String),
    Blocks(Vec<CorrectionBlock>),
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct CorrectionOutcome {
    pub job_id: String,
    pub segment_id: String,
    pub corrected_blocks: usize,
    pub output_path: String,
    pub job_status: String,
    pub published: bool,
}

pub async fn run(args: CorrectArgs) -> Result<()> {
    let payload = if let Some(text) = args.text {
        CorrectionPayload::Text(text)
    } else {
        let path = args.from_file.expect("clap requires one correction source");
        let raw = fs::read_to_string(&path)
            .with_context(|| format!("failed to read correction file {}", path.display()))?;
        match serde_json::from_str::<CorrectionFile>(&raw) {
            Ok(file) => CorrectionPayload::Blocks(file.blocks),
            Err(_) => CorrectionPayload::Text(raw),
        }
    };

    let store = JobStore::open_default()?;
    let outcome = correct_job_segment(&store, &args.job_id, &args.segment, payload)?;
    println!(
        "Corrected {} block(s) in segment {}",
        outcome.corrected_blocks, outcome.segment_id
    );
    if outcome.published {
        println!("Output: {}", outcome.output_path);
    } else {
        println!("Draft correction saved. Resume the job to publish the updated EPUB.");
    }
    println!("Job status: {}", outcome.job_status);
    Ok(())
}

pub(crate) fn correct_job_segment(
    store: &JobStore,
    job_id: &str,
    segment_id: &str,
    payload: CorrectionPayload,
) -> Result<CorrectionOutcome> {
    let _publication = super::output::lock_job(store, job_id)?;
    let job = store
        .get_job(job_id)?
        .ok_or_else(|| anyhow::anyhow!("job '{job_id}' was not found"))?;
    let snapshot = store
        .load_job_config_snapshot(job_id)?
        .ok_or_else(|| anyhow::anyhow!("job '{job_id}' has no run configuration snapshot"))?;
    let input = resolve_job_input(&job, &snapshot)?;
    let book = bookforge_epub::read_epub(&input)?;
    let segments = build_segments(&book, &snapshot.settings.to_settings().segmentation)?;
    super::resume::check_loaded_plan(store, job_id, &snapshot, &segments)?;
    // Finish or roll back any interrupted prior publication before reading
    // the job status and translations so edits always layer onto a coherent
    // disk + database state.
    super::output::recover_pending_publication(store, job_id)?;
    let job = store
        .get_job(job_id)?
        .ok_or_else(|| anyhow::anyhow!("job '{job_id}' was not found"))?;
    let segment = segments
        .iter()
        .find(|segment| segment.id.0 == segment_id)
        .ok_or_else(|| anyhow::anyhow!("segment '{segment_id}' was not found in job '{job_id}'"))?;
    let corrected = normalize_payload(segment, payload)?;
    let corrected_ids = corrected
        .iter()
        .map(|block| block.block_id.0.as_str())
        .collect::<std::collections::HashSet<_>>();

    // Merge the pending correction over the segment's other block translations
    // in-memory. This merged view — not a reload from the store — is what the
    // staged rebuild below renders, so the rebuild always sees the corrected
    // text even though nothing has been persisted to the database yet.
    let mut all_blocks = store
        .load_block_translations(job_id)?
        .into_iter()
        .map(|block| {
            let block_id = bookforge_core::ir::BlockId(block.block_id);
            (
                block_id.clone(),
                BlockTranslation {
                    block_id,
                    text: block.text,
                },
            )
        })
        .collect::<HashMap<_, _>>();
    for block in &corrected {
        all_blocks.insert(block.block_id.clone(), block.clone());
    }
    let all_blocks = all_blocks.into_values().collect::<Vec<_>>();
    let blocking_issues = validate_block_translations(&segments, &all_blocks)
        .into_iter()
        .filter(|issue| {
            issue.severity == bookforge_epub::ValidationSeverity::Error
                && issue
                    .block_id
                    .as_deref()
                    .is_some_and(|id| corrected_ids.contains(id))
        })
        .map(|issue| issue.message)
        .collect::<Vec<_>>();
    if !blocking_issues.is_empty() {
        anyhow::bail!(
            "manual correction violates EPUB marker constraints: {}",
            blocking_issues.join("; ")
        );
    }

    let translated_text = corrected
        .iter()
        .map(|block| block.text.as_str())
        .collect::<Vec<_>>()
        .join("\n\n");

    if matches!(job.status.as_str(), "running" | "paused") {
        return Err(bookforge_store::StoreError::InvalidCorrection(format!(
            "job '{job_id}' is {}; stop it before applying a manual correction",
            job.status
        ))
        .into());
    }

    // A stopped or interrupted run can still contain untranslated chapters.
    // Keep an edit durable without publishing a partial book or changing
    // the user's decision to stop the worker.
    if matches!(
        job.status.as_str(),
        "stopped" | "interrupted" | "retry_pending"
    ) {
        store.save_manual_correction(SaveManualCorrection {
            job_id,
            segment_id,
            translated_text: &translated_text,
            blocks: &corrected,
        })?;
        return Ok(CorrectionOutcome {
            job_id: job_id.to_owned(),
            segment_id: segment_id.to_owned(),
            corrected_blocks: corrected.len(),
            job_status: job.status,
            output_path: job.output_path.display().to_string(),
            published: false,
        });
    }
    super::output::preflight_saved_job(
        store,
        &job,
        &snapshot,
        &job.output_path,
        job.events_path.as_deref(),
    )?;
    let _export = super::output::reserve_export(
        store,
        Some(&job),
        &job.output_path,
        job.events_path.as_deref(),
    )?;
    // Stage the rebuilt EPUB and refreshed QA reports together *before*
    // mutating SQLite or touching any live destination file. Phase 1 commits
    // the manual correction and durable publication journal together (keeping
    // `jobs.status = 'running'` so premature success is never exposed), Phase 2
    // promotes every artifact idempotently, and Phase 3 atomically commits the
    // final job status and report paths.
    let publication = Publication::new(&job.output_path)?;
    let rebuild_options = rebuild_options_from_snapshot(&snapshot);
    let rebuild_coverage =
        rebuild_epub_with_report(&book, &all_blocks, &publication.staged, &rebuild_options)?;
    let validation = validate_translated_epub(&publication.staged, &segments, &all_blocks);
    if !validation.xml_valid
        || validation
            .issues
            .iter()
            .any(|issue| issue.severity == bookforge_epub::ValidationSeverity::Error)
    {
        anyhow::bail!(
            "corrected EPUB failed structural validation; the correction was not saved and the \
             existing output at {} is unchanged",
            job.output_path.display()
        );
    }

    let mut segment_records = store.segment_records(job_id)?;
    let mut previous_segment_status = None;
    for record in &mut segment_records {
        if record.id == segment_id {
            previous_segment_status = Some(SegmentStatus::from_db_text(&record.status));
            record.status = SegmentStatus::Succeeded.as_db_text().to_owned();
            record.error = None;
            break;
        }
    }
    let unresolved = segment_records
        .iter()
        .filter(|record| !matches!(record.status.as_str(), "succeeded" | "skipped_cached"))
        .count();
    let target_status = if !segment_records.is_empty() && unresolved == 0 {
        JobStatus::Succeeded
    } else {
        JobStatus::NeedsReview
    };

    let has_reports = job.report_json_path.is_some() || job.report_markdown_path.is_some();
    if has_reports {
        let mut summary = store
            .summary(job_id)?
            .ok_or_else(|| anyhow::anyhow!("job '{job_id}' was not found after correction"))?;
        summary.status = target_status.as_db_text().to_owned();
        if let Some(previous) = previous_segment_status {
            match previous {
                SegmentStatus::Succeeded => {
                    summary.succeeded = summary.succeeded.saturating_sub(1);
                }
                SegmentStatus::Failed => {
                    summary.failed = summary.failed.saturating_sub(1);
                }
                SegmentStatus::NeedsReview => {
                    summary.needs_review = summary.needs_review.saturating_sub(1);
                }
                SegmentStatus::RetryPending => {
                    summary.retry_pending = summary.retry_pending.saturating_sub(1);
                }
                SegmentStatus::SkippedCached => {
                    summary.cached = summary.cached.saturating_sub(1);
                }
                SegmentStatus::Queued | SegmentStatus::Unknown(_) => {}
            }
            summary.succeeded += 1;
        }
        let mut stored_translations = store.load_terminal_segment_translations(job_id)?;
        if let Some(existing) = stored_translations
            .iter_mut()
            .find(|item| item.segment_id == segment_id)
        {
            existing.status = SegmentStatus::Succeeded.as_db_text().to_owned();
            existing.translated_text = translated_text.clone();
            existing.human_corrected = true;
        } else {
            stored_translations.push(StoredSegmentTranslation {
                segment_id: segment_id.to_owned(),
                ordinal: segment.ordinal,
                status: SegmentStatus::Succeeded.as_db_text().to_owned(),
                error: None,
                translated_text: translated_text.clone(),
                blocks: corrected.clone(),
                provider: "manual".to_owned(),
                model: "manual".to_owned(),
                human_corrected: true,
                corrected_at: None,
            });
        }
        let corrected_segments = stored_translations
            .iter()
            .filter(|translation| translation.human_corrected)
            .count();
        let qa_inputs = stored_translations
            .iter()
            .map(|translation| {
                TranslationQaInput::new(
                    translation.segment_id.clone(),
                    matches!(translation.status.as_str(), "succeeded" | "skipped_cached"),
                    translation.translated_text.clone(),
                )
            })
            .collect::<Vec<_>>();
        let qa_findings = store
            .segment_qa_findings(job_id)?
            .into_iter()
            .filter(|finding| finding.segment_id != segment_id)
            .collect::<Vec<_>>();
        let performance = job
            .events_path
            .as_ref()
            .and_then(|path| performance_summary_from_events(path).ok().flatten());
        crate::report::write_report_at(
            ReportInput {
                job: &job,
                summary: &summary,
                segments: &segments,
                segment_records: &segment_records,
                translations: &qa_inputs,
                qa_reviews: &[],
                qa_findings,
                performance,
                attempt_ledger: Some(store.job_attempt_ledger_summary(job_id)?),
                rebuild_coverage: Some(rebuild_coverage),
                output: &job.output_path,
                corrected_segments,
            },
            &publication.staged,
        )?;
    }

    publication.publish_durable(DurablePublishPlan {
        store,
        job_id,
        prepare: PublishPrepare::ManualCorrection(SaveManualCorrection {
            job_id,
            segment_id,
            translated_text: &translated_text,
            blocks: &corrected,
        }),
        target_status,
        include_epub: true,
        include_reports: has_reports,
        preserve_existing_on_incomplete: false,
        updated_config_json: None,
    })?;

    let status = store
        .get_job(job_id)?
        .map(|job| job.status)
        .unwrap_or_else(|| "unknown".to_string());

    Ok(CorrectionOutcome {
        job_id: job_id.to_string(),
        segment_id: segment_id.to_string(),
        corrected_blocks: corrected.len(),
        output_path: job.output_path.display().to_string(),
        job_status: status,
        published: true,
    })
}

fn normalize_payload(
    segment: &Segment,
    payload: CorrectionPayload,
) -> Result<Vec<BlockTranslation>> {
    match payload {
        CorrectionPayload::Text(text) => {
            if segment.block_ids.len() != 1 {
                anyhow::bail!(
                    "segment '{}' contains {} blocks; use --from-file with JSON {{\"blocks\":[{{\"block_id\":\"...\",\"text\":\"...\"}}]}}",
                    segment.id.0,
                    segment.block_ids.len()
                );
            }
            Ok(vec![BlockTranslation {
                block_id: segment.block_ids[0].clone(),
                text,
            }])
        }
        CorrectionPayload::Blocks(blocks) => {
            let mut by_id = HashMap::new();
            for block in blocks {
                if by_id.insert(block.block_id.clone(), block.text).is_some() {
                    anyhow::bail!(
                        "correction contains duplicate block id '{}'",
                        block.block_id
                    );
                }
            }
            let mut corrected = Vec::with_capacity(segment.block_ids.len());
            for id in &segment.block_ids {
                let text = by_id
                    .remove(&id.0)
                    .ok_or_else(|| anyhow::anyhow!("correction is missing block '{}'", id.0))?;
                corrected.push(BlockTranslation {
                    block_id: id.clone(),
                    text,
                });
            }
            if !by_id.is_empty() {
                anyhow::bail!(
                    "correction contains block ids not present in segment '{}': {}",
                    segment.id.0,
                    by_id.keys().cloned().collect::<Vec<_>>().join(", ")
                );
            }
            Ok(corrected)
        }
    }
}

use std::{collections::HashMap, fs, path::PathBuf};

use anyhow::{Context, Result};
use bookforge_core::segment::{BlockTranslation, Segment};
use bookforge_epub::validate_block_translations;
use bookforge_store::{JobStore, SaveManualCorrection};
use clap::Args;
use serde::{Deserialize, Serialize};

use super::{
    translate::rebuild_options_from_snapshot,
    workflow::{
        self, JobAction, PublicationIncompletePolicy, PublicationMode, PublicationValidation,
        PublishOutcome, PublishRequest, TransitionDecision,
    },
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
        conflicts_with_all = ["from_file", "revert", "revert_original"],
        required_unless_present_any = ["from_file", "revert", "revert_original"]
    )]
    pub text: Option<String>,

    /// Plain text, or a JSON correction document for a multi-block segment.
    #[arg(
        long,
        value_name = "PATH",
        conflicts_with_all = ["text", "revert", "revert_original"]
    )]
    pub from_file: Option<PathBuf>,

    /// Undo the most recent manual/editorial correction on this segment and
    /// rebuild the EPUB.
    #[arg(
        long,
        default_value_t = false,
        conflicts_with_all = ["text", "from_file", "revert_original"]
    )]
    pub revert: bool,

    /// Revert this segment all the way back to its original model translation
    /// and rebuild the EPUB.
    #[arg(
        long,
        default_value_t = false,
        conflicts_with_all = ["text", "from_file", "revert"]
    )]
    pub revert_original: bool,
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

#[derive(Debug, Clone)]
pub(crate) struct EditorialBlockEdit {
    pub segment_id: String,
    pub block_id: String,
    pub text: String,
    pub finding_id: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct BatchCorrectionOutcome {
    pub job_id: String,
    pub applied_blocks: usize,
    pub updated_segments: usize,
    pub output_path: String,
    pub job_status: String,
    pub published: bool,
}

#[derive(Debug, Clone, Serialize)]
pub(crate) struct RevertOutcome {
    pub job_id: String,
    pub segment_id: String,
    pub restored_blocks: usize,
    pub remaining_revisions: usize,
    pub human_corrected: bool,
    pub origin: String,
    pub output_path: String,
    pub job_status: String,
    pub published: bool,
}

/// Revert a segment's translation back to its previous saved revision (or the
/// original model translation when `to_original` is true), validating the
/// rebuilt EPUB and publishing atomically via the durable publication journal.
pub(crate) fn revert_job_segment(
    store: &JobStore,
    job_id: &str,
    segment_id: &str,
    to_original: bool,
) -> Result<RevertOutcome> {
    let _publication = super::output::lock_job(store, job_id)?;
    let preflight = workflow::preflight_saved_job_readonly(store, job_id)?;
    let snapshot = preflight.snapshot;
    let book = preflight.book;
    let segments = preflight.segments;
    workflow::recover_pending_publication(store, job_id)?;
    let job = store
        .get_job(job_id)?
        .ok_or_else(|| anyhow::anyhow!("job '{job_id}' was not found"))?;
    let segment = segments
        .iter()
        .find(|s| s.id.0 == segment_id)
        .ok_or_else(|| anyhow::anyhow!("segment '{segment_id}' was not found in job '{job_id}'"))?;

    let revision = store
        .load_segment_revert_target(job_id, segment_id, to_original)?
        .ok_or_else(|| {
            anyhow::anyhow!("segment '{segment_id}' has no earlier revision to revert to")
        })?;
    let restored_ids: std::collections::HashSet<&str> = revision
        .blocks
        .iter()
        .map(|b| b.block_id.0.as_str())
        .collect();
    for expected in &segment.block_ids {
        if !restored_ids.contains(expected.0.as_str()) {
            anyhow::bail!(
                "saved revision for segment '{segment_id}' is missing block '{}'",
                expected.0
            );
        }
    }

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
    for block in &revision.blocks {
        all_blocks.insert(block.block_id.clone(), block.clone());
    }
    let merged_blocks = all_blocks.into_values().collect::<Vec<_>>();

    match workflow::evaluate_transition(job_id, &job.job_status(), JobAction::ManualCorrection) {
        TransitionDecision::Deny(reason) => {
            return Err(bookforge_store::StoreError::InvalidCorrection(reason).into());
        }
        TransitionDecision::AllowDraftOnly => {
            let res = store.apply_segment_revert(job_id, segment_id, revision.id)?;
            return Ok(RevertOutcome {
                job_id: job_id.to_owned(),
                segment_id: segment_id.to_owned(),
                restored_blocks: revision.blocks.len(),
                remaining_revisions: res.remaining_revisions,
                human_corrected: res.human_corrected,
                origin: res.origin,
                output_path: job.output_path.display().to_string(),
                job_status: job.status,
                published: false,
            });
        }
        TransitionDecision::Allow => {}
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
    let rebuild_options = rebuild_options_from_snapshot(&snapshot);
    let publication = super::output::Publication::new(&job.output_path)?;
    let _coverage = bookforge_epub::rebuild_epub_with_report(
        &book,
        &merged_blocks,
        &publication.staged,
        &rebuild_options,
    )?;
    let validation =
        bookforge_epub::validate_translated_epub(&publication.staged, &segments, &merged_blocks);
    if !validation.xml_valid
        || validation
            .issues
            .iter()
            .any(|issue| issue.severity == bookforge_epub::ValidationSeverity::Error)
    {
        anyhow::bail!(
            "reverted EPUB failed structural validation; segment was not reverted and {} is unchanged",
            job.output_path.display()
        );
    }

    let res = store.apply_segment_revert(job_id, segment_id, revision.id)?;
    let updated_status = store
        .get_job(job_id)?
        .map(|j| j.job_status())
        .unwrap_or_else(|| job.job_status());
    let _ = publication.publish_durable(super::output::DurablePublishPlan {
        store,
        job_id,
        prepare: super::output::PublishPrepare::TranslateOrResume {
            kind: "correct",
            reject_if_stopped_or_paused: false,
        },
        target_status: updated_status.clone(),
        include_epub: true,
        include_reports: false,
        preserve_existing_on_incomplete: false,
        updated_config_json: None,
    })?;

    Ok(RevertOutcome {
        job_id: job_id.to_owned(),
        segment_id: segment_id.to_owned(),
        restored_blocks: revision.blocks.len(),
        remaining_revisions: res.remaining_revisions,
        human_corrected: res.human_corrected,
        origin: res.origin,
        output_path: job.output_path.display().to_string(),
        job_status: updated_status.as_db_text().to_owned(),
        published: true,
    })
}

/// Apply one or more block-level redlines across one or more segments,
/// validating EPUB marker constraints and structural XML once and publishing a
/// single atomic EPUB rebuild.
pub(crate) fn correct_job_blocks_batch(
    store: &JobStore,
    job_id: &str,
    edits: &[EditorialBlockEdit],
) -> Result<BatchCorrectionOutcome> {
    if edits.is_empty() {
        anyhow::bail!("at least one block edit is required");
    }
    let _publication = super::output::lock_job(store, job_id)?;
    let preflight = workflow::preflight_saved_job_readonly(store, job_id)?;
    let snapshot = preflight.snapshot;
    let book = preflight.book;
    let segments = preflight.segments;
    workflow::recover_pending_publication(store, job_id)?;
    let job = store
        .get_job(job_id)?
        .ok_or_else(|| anyhow::anyhow!("job '{job_id}' was not found"))?;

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

    let segments_by_id = segments
        .iter()
        .map(|s| (s.id.0.as_str(), s))
        .collect::<HashMap<_, _>>();

    let mut edited_block_ids_by_segment: HashMap<String, Vec<String>> = HashMap::new();
    let mut touched_block_ids = std::collections::HashSet::new();
    let mut clear_finding_ids = Vec::new();

    for edit in edits {
        if edit.text.trim().is_empty() {
            anyhow::bail!(
                "replacement text for block '{}' cannot be empty",
                edit.block_id
            );
        }
        let segment = segments_by_id
            .get(edit.segment_id.as_str())
            .copied()
            .ok_or_else(|| {
                anyhow::anyhow!(
                    "segment '{}' was not found in job '{job_id}'",
                    edit.segment_id
                )
            })?;
        if !segment.block_ids.iter().any(|b| b.0 == edit.block_id) {
            anyhow::bail!(
                "block '{}' does not belong to segment '{}'",
                edit.block_id,
                edit.segment_id
            );
        }
        let block_id = bookforge_core::ir::BlockId(edit.block_id.clone());
        all_blocks.insert(
            block_id.clone(),
            BlockTranslation {
                block_id,
                text: edit.text.clone(),
            },
        );
        touched_block_ids.insert(edit.block_id.clone());
        let list = edited_block_ids_by_segment
            .entry(edit.segment_id.clone())
            .or_default();
        if !list.contains(&edit.block_id) {
            list.push(edit.block_id.clone());
        }
        if let Some(fid) = edit.finding_id.as_ref() {
            clear_finding_ids.push(fid.clone());
        }
    }

    let merged_blocks = all_blocks.values().cloned().collect::<Vec<_>>();
    let blocking_issues = validate_block_translations(&segments, &merged_blocks)
        .into_iter()
        .filter(|issue| {
            issue.severity == bookforge_epub::ValidationSeverity::Error
                && issue
                    .block_id
                    .as_deref()
                    .is_some_and(|id| touched_block_ids.contains(id))
        })
        .map(|issue| issue.message)
        .collect::<Vec<_>>();
    if !blocking_issues.is_empty() {
        anyhow::bail!(
            "editorial suggestion violates EPUB marker constraints: {}",
            blocking_issues.join("; ")
        );
    }

    struct OwnedCorrection {
        segment_id: String,
        translated_text: String,
        blocks: Vec<BlockTranslation>,
    }

    let mut owned_corrections = Vec::with_capacity(edited_block_ids_by_segment.len());
    for segment_id in edited_block_ids_by_segment.keys() {
        let segment = segments_by_id[segment_id.as_str()];
        let mut seg_blocks = Vec::with_capacity(segment.block_ids.len());
        for bid in &segment.block_ids {
            let text = all_blocks.get(bid).map(|b| b.text.clone()).ok_or_else(|| {
                anyhow::anyhow!(
                    "segment '{}' is missing translation for block '{}'",
                    segment_id,
                    bid.0
                )
            })?;
            seg_blocks.push(BlockTranslation {
                block_id: bid.clone(),
                text,
            });
        }
        let translated_text = seg_blocks
            .iter()
            .map(|b| b.text.as_str())
            .collect::<Vec<_>>()
            .join("\n\n");
        owned_corrections.push(OwnedCorrection {
            segment_id: segment_id.clone(),
            translated_text,
            blocks: seg_blocks,
        });
    }

    let save_requests = owned_corrections
        .iter()
        .map(|c| SaveManualCorrection {
            job_id,
            segment_id: &c.segment_id,
            translated_text: &c.translated_text,
            blocks: &c.blocks,
        })
        .collect::<Vec<_>>();

    match workflow::evaluate_transition(job_id, &job.job_status(), JobAction::ManualCorrection) {
        TransitionDecision::Deny(reason) => {
            return Err(bookforge_store::StoreError::InvalidCorrection(reason).into());
        }
        TransitionDecision::AllowDraftOnly => {
            store.save_manual_corrections_batch(
                job_id,
                &save_requests,
                &edited_block_ids_by_segment,
                &clear_finding_ids,
            )?;
            return Ok(BatchCorrectionOutcome {
                job_id: job_id.to_owned(),
                applied_blocks: touched_block_ids.len(),
                updated_segments: owned_corrections.len(),
                output_path: job.output_path.display().to_string(),
                job_status: job.status,
                published: false,
            });
        }
        TransitionDecision::Allow => {}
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
    let rebuild_options = rebuild_options_from_snapshot(&snapshot);
    let publication = super::output::Publication::new(&job.output_path)?;
    let _coverage = bookforge_epub::rebuild_epub_with_report(
        &book,
        &merged_blocks,
        &publication.staged,
        &rebuild_options,
    )?;
    let validation =
        bookforge_epub::validate_translated_epub(&publication.staged, &segments, &merged_blocks);
    if !validation.xml_valid
        || validation
            .issues
            .iter()
            .any(|issue| issue.severity == bookforge_epub::ValidationSeverity::Error)
    {
        anyhow::bail!(
            "corrected EPUB failed structural validation; suggestions were not saved and {} is unchanged",
            job.output_path.display()
        );
    }

    // Persist batch corrections cleanly in SQLite now that the staged EPUB is
    // proven valid, then promote the staged EPUB atomically via the 3-phase
    // durable publication journal.
    store.save_manual_corrections_batch(
        job_id,
        &save_requests,
        &edited_block_ids_by_segment,
        &clear_finding_ids,
    )?;
    let updated_status = store
        .get_job(job_id)?
        .map(|j| j.job_status())
        .unwrap_or_else(|| job.job_status());
    let _ = publication.publish_durable(super::output::DurablePublishPlan {
        store,
        job_id,
        prepare: super::output::PublishPrepare::TranslateOrResume {
            kind: "correct",
            reject_if_stopped_or_paused: false,
        },
        target_status: updated_status.clone(),
        include_epub: true,
        include_reports: false,
        preserve_existing_on_incomplete: false,
        updated_config_json: None,
    })?;

    Ok(BatchCorrectionOutcome {
        job_id: job_id.to_owned(),
        applied_blocks: touched_block_ids.len(),
        updated_segments: owned_corrections.len(),
        output_path: job.output_path.display().to_string(),
        job_status: updated_status.as_db_text().to_owned(),
        published: true,
    })
}

pub async fn run(args: CorrectArgs) -> Result<()> {
    let store = JobStore::open_default()?;
    if args.revert || args.revert_original {
        let outcome =
            revert_job_segment(&store, &args.job_id, &args.segment, args.revert_original)?;
        println!(
            "Reverted {} block(s) in segment {} (origin: {}, remaining revisions: {})",
            outcome.restored_blocks,
            outcome.segment_id,
            outcome.origin,
            outcome.remaining_revisions
        );
        if outcome.published {
            println!("Output: {}", outcome.output_path);
        } else {
            println!("Draft revert saved. Resume the job to publish the updated EPUB.");
        }
        println!("Job status: {}", outcome.job_status);
        return Ok(());
    }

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
    let preflight = workflow::preflight_saved_job_readonly(store, job_id)?;
    let snapshot = preflight.snapshot;
    let book = preflight.book;
    let segments = preflight.segments;
    // Finish or roll back any interrupted prior publication before reading
    // the job status and translations so edits always layer onto a coherent
    // disk + database state.
    workflow::recover_pending_publication(store, job_id)?;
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

    match workflow::evaluate_transition(job_id, &job.job_status(), JobAction::ManualCorrection) {
        TransitionDecision::Deny(reason) => {
            return Err(bookforge_store::StoreError::InvalidCorrection(reason).into());
        }
        TransitionDecision::AllowDraftOnly => {
            // A stopped or interrupted run can still contain untranslated chapters.
            // Keep an edit durable without publishing a partial book or changing
            // the user's decision to stop the worker.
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
        TransitionDecision::Allow => {}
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
    let rebuild_options = rebuild_options_from_snapshot(&snapshot);
    let has_reports = job.report_json_path.is_some() || job.report_markdown_path.is_some();
    let outcome = workflow::publish_job(PublishRequest {
        store,
        job: &job,
        book: &book,
        segments: &segments,
        block_translations: &all_blocks,
        source_path: None,
        output_path: &job.output_path,
        events_path: job.events_path.as_deref(),
        rebuild_options: &rebuild_options,
        validation: PublicationValidation::StructuralOnly,
        incomplete_policy: PublicationIncompletePolicy::AlwaysPromote,
        mode: PublicationMode::ManualCorrection {
            correction: SaveManualCorrection {
                job_id,
                segment_id,
                translated_text: &translated_text,
                blocks: &corrected,
            },
            segment_ordinal: segment.ordinal,
            has_reports,
        },
    })?;
    let status = match outcome {
        PublishOutcome::Published(published) => published.job.status,
        PublishOutcome::AbortedByControl => store
            .get_job(job_id)?
            .map(|job| job.status)
            .unwrap_or_else(|| "unknown".to_string()),
    };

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

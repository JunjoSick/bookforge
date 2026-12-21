#[cfg(test)]
use anyhow::Context;
use anyhow::Result;
use bookforge_core::{
    RunConfigSnapshot,
    config::TranslationConfig,
    segment::{BlockTranslation, Segment},
};
use bookforge_epub::RebuildOptions;
#[cfg(test)]
use bookforge_epub::{RebuildCoverageReport, rebuild_epub_with_report};
use bookforge_llm::{QaSegmentReview, SegmentTranslation};
use bookforge_store::{JobRecord, JobStore};

use crate::{
    commands::workflow::{
        self, PublicationIncompletePolicy, PublicationMode, PublicationValidation, PublishOutcome,
        PublishRequest,
    },
    cost::estimate_cost_usd_with_cached,
};

pub fn block_translations(translations: &[SegmentTranslation]) -> Vec<BlockTranslation> {
    translations
        .iter()
        .flat_map(|translation| translation.blocks.iter().cloned())
        .collect()
}

/// End-of-run stdout summary shared by `translate` and `resume` (UI-31).
/// The two commands used to print this block verbatim-duplicated and had
/// already drifted once; now it exists exactly once.
pub(crate) fn print_run_summary(
    summary: &bookforge_store::JobSummary,
    provider: &str,
    model: &str,
    output: &std::path::Path,
    report_markdown: &std::path::Path,
    review_job_id: &str,
) {
    println!(
        "Translated: {}/{} segments",
        summary.succeeded, summary.total_segments
    );
    println!("Cached: {}", summary.cached);
    println!("Retried: {}", summary.retried);
    println!("Needs review: {}", summary.needs_review);
    println!("Failed: {}", summary.failed);
    println!("Tokens (latest saved checkpoints):");
    println!("  input: {}", summary.input_tokens);
    println!("  output: {}", summary.output_tokens);
    if let Some(cost) = estimate_cost_usd_with_cached(
        provider,
        model,
        summary.input_tokens,
        summary.input_cached_tokens,
        summary.output_tokens,
    ) {
        println!("Estimated checkpoint cost (primary model rates): ${cost:.6}");
    }
    println!("{}", crate::report::CHECKPOINT_USAGE_NOTE);
    println!("Output: {}", output.display());
    println!("Report: {}", report_markdown.display());
    println!("Review: bookforge review {review_job_id} --open");
}

/// Write the output EPUB; if that fails, mark the job failed (keeping every
/// segment checkpoint) so it does not report success without an output.
#[cfg(test)]
pub(crate) fn rebuild_epub_for_job(
    store: &JobStore,
    job: &JobRecord,
    book: &bookforge_core::ir::Book,
    translations: &[BlockTranslation],
    output: &std::path::Path,
    options: &RebuildOptions,
) -> Result<RebuildCoverageReport> {
    match rebuild_epub_with_report(book, translations, output, options) {
        Ok(coverage) => Ok(coverage),
        Err(error) => {
            store.mark_job_failed(&job.id).with_context(|| {
                format!("EPUB rebuild failed ({error}); could not persist the failed job status")
            })?;
            Err(error.into())
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn print_summary_rebuild_and_report(
    store: &JobStore,
    job: &JobRecord,
    book: &bookforge_core::ir::Book,
    segments: &[Segment],
    translations: &[SegmentTranslation],
    qa_reviews: &[QaSegmentReview],
    config: &TranslationConfig,
    rebuild_options: &RebuildOptions,
    validate_output: bool,
    strict_epubcheck: bool,
    print_stdout: bool,
) -> Result<bool> {
    let block_translations = block_translations(translations);
    let validation = if validate_output || strict_epubcheck {
        PublicationValidation::OutputValidator {
            strict_epubcheck,
            print_stdout,
            preserve_draft_dir_on_failure: false,
        }
    } else {
        PublicationValidation::None
    };

    let source_baseline = job
        .input_snapshot_path
        .as_deref()
        .filter(|path| path.is_file())
        .or_else(|| job.input_path.is_file().then_some(job.input_path.as_path()));
    let outcome = workflow::publish_job(PublishRequest {
        store,
        job,
        book,
        segments,
        block_translations: &block_translations,
        source_path: source_baseline,
        output_path: &config.output,
        events_path: None,
        rebuild_options,
        validation,
        incomplete_policy: PublicationIncompletePolicy::PreserveExistingOrBail,
        mode: PublicationMode::Translate {
            translations,
            qa_reviews,
        },
    })?;

    let PublishOutcome::Published(published) = outcome else {
        return Ok(false);
    };

    if print_stdout {
        print_run_summary(
            &published.summary,
            &job.provider,
            &job.model,
            &config.output,
            &published.reports.markdown,
            &job.id,
        );
    }

    Ok(true)
}

pub fn rebuild_options_from_snapshot(snapshot: &RunConfigSnapshot) -> RebuildOptions {
    RebuildOptions {
        target_language: Some(snapshot.target_language.clone()),
        creator: snapshot.creator.clone(),
        mode: snapshot.bilingual_mode,
        bilingual_separator: snapshot.bilingual_separator.clone(),
        bilingual_style: snapshot.bilingual_style,
        bilingual_css: snapshot.bilingual_css.clone(),
    }
}

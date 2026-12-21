//! Runtime request sizing and offline rendered-request estimation. These
//! estimates size requests against the configured context window and output
//! limits or quote upcoming runs from rendered templates; they never change
//! persisted segment boundaries and are never substituted for provider-reported
//! usage.

use std::collections::{HashMap, HashSet};

use bookforge_core::{
    BatchConfig, TranslationProfile,
    segment::{Segment, SegmentStatus, estimate_tokens},
};

use crate::{
    ContextRegistry, PromptLibrary, Rendered, TranslationRunConfig,
    batch::{
        BatchMode, build_translation_batches, rendering::render_batch_prompt,
        repack_batches_for_prompt_overhead,
    },
    scheduler::{TranslationMode, render_context_pairs, render_prompt, select_mode},
};

/// Estimated prompt tokens of a rendered request: system scaffold plus user
/// payload, measured with the canonical script-aware estimator. Everything
/// the template injected (style guide, entity table, glossary, prior context,
/// retry guidance) is included because it is measured after rendering.
pub(crate) fn estimate_rendered_tokens(rendered: &Rendered) -> usize {
    estimate_tokens(&rendered.system).saturating_add(estimate_tokens(&rendered.user))
}

/// Estimated JSON response wrapper tokens emitted per batch request
/// (`{"translations":[...]}`).
const BATCH_OUTPUT_WRAPPER_TOKENS: u64 = 12;
/// Estimated JSON object tokens emitted per batched item
/// (`{"id":"b_000123","text":"..."},`).
const BATCH_OUTPUT_ITEM_TOKENS: u64 = 14;
/// Estimated JSON/marker wrapper tokens emitted per text run in `RunPreserving`
/// batch responses.
const BATCH_OUTPUT_RUN_TOKENS: u64 = 6;

/// Offline token estimate derived from actually rendered primary translation
/// requests (system + user messages, batch JSON wrappers, compact/full prompt
/// template, sliding context window, glossary, style, and entity blocks).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct RenderedPrimaryEstimate {
    /// Planned number of primary translation requests (batches or segments).
    pub primary_requests: usize,
    /// Raw source-only token sum across segments (without prompt overhead).
    pub source_tokens: u64,
    /// Estimated rendered system-message tokens across planned primary requests.
    pub system_tokens: u64,
    /// Estimated rendered user-message tokens across planned primary requests.
    pub user_tokens: u64,
    /// Total rendered input tokens (`system_tokens + user_tokens`).
    pub total_input_tokens: u64,
    /// Estimated structural JSON/run output envelope tokens emitted across
    /// planned primary batch requests (0 for non-batch runs).
    pub output_envelope_tokens: u64,
}

/// Render the planned primary requests for `segments` using the exact templates,
/// batch planner, sliding-context budget, and glossary/style/entity config that
/// `translate` runs, and return their estimated input-token breakdown.
pub fn estimate_rendered_primary_requests(
    segments: &[Segment],
    config: &TranslationRunConfig,
    batch_config: &BatchConfig,
) -> RenderedPrimaryEstimate {
    let source_tokens = segments
        .iter()
        .map(|segment| segment.source.token_estimate as u64)
        .sum::<u64>();
    if segments.is_empty() {
        return RenderedPrimaryEstimate::default();
    }

    let library = PromptLibrary::global();
    let mut non_strict_context = config.context;
    non_strict_context.strict = false;
    let registry = non_strict_context
        .enabled()
        .then(|| ContextRegistry::new(segments));

    let mut system_tokens = 0u64;
    let mut user_tokens = 0u64;
    let mut output_envelope_tokens = 0u64;
    let primary_requests;

    if batch_config.enabled {
        let segments_by_id: HashMap<&str, &Segment> = segments
            .iter()
            .map(|segment| (segment.id.0.as_str(), segment))
            .collect();
        let mut batches = build_translation_batches(segments, batch_config, config.profile);
        if config.profile == TranslationProfile::TurboTextOnly {
            for batch in &mut batches {
                if batch.mode == BatchMode::Plain {
                    batch.mode = BatchMode::TurboTextOnly;
                }
            }
        }
        // Apply the same prompt-overhead and output/latency-cap repacking that
        // `translate` runs before dispatching batches so request counts and
        // rendered input/output estimates match live execution.
        let batches = repack_batches_for_prompt_overhead(batches, batch_config, config);
        primary_requests = batches.len();
        for batch in &batches {
            let run_tokens = if batch.mode == BatchMode::RunPreserving {
                batch
                    .items
                    .iter()
                    .map(|item| {
                        (item.text_runs.len() as u64).saturating_mul(BATCH_OUTPUT_RUN_TOKENS)
                    })
                    .sum::<u64>()
            } else {
                0
            };
            output_envelope_tokens = output_envelope_tokens
                .saturating_add(BATCH_OUTPUT_WRAPPER_TOKENS)
                .saturating_add((batch.items.len() as u64).saturating_mul(BATCH_OUTPUT_ITEM_TOKENS))
                .saturating_add(run_tokens);
            let context_block = match registry.as_ref() {
                Some(reg) => batch
                    .items
                    .iter()
                    .min_by_key(|item| item.ordinal)
                    .map(|item| {
                        let pairs = reg.snapshot_context_for(&item.segment_id, non_strict_context);
                        render_context_pairs(&pairs)
                    })
                    .unwrap_or_default(),
                None => String::new(),
            };
            if let Ok(rendered) = render_batch_prompt(batch, config, library, &context_block, 0) {
                system_tokens =
                    system_tokens.saturating_add(estimate_tokens(&rendered.system) as u64);
                user_tokens = user_tokens.saturating_add(estimate_tokens(&rendered.user) as u64);
            }
            if let Some(reg) = registry.as_ref() {
                let mut seen = HashSet::new();
                for item in &batch.items {
                    if seen.insert(item.segment_id.0.as_str())
                        && let Some(segment) = segments_by_id.get(item.segment_id.0.as_str())
                    {
                        reg.pre_populate_text(
                            segment,
                            segment.source.text.clone(),
                            SegmentStatus::Succeeded,
                        );
                    }
                }
            }
        }
    } else {
        let mut ordered = segments.to_vec();
        ordered.sort_by_key(|segment| segment.ordinal);
        primary_requests = ordered.len();
        for segment in &ordered {
            let mode = select_mode(segment);
            let template = match mode {
                TranslationMode::Plain => &library.plain,
                TranslationMode::MarkerSafe => &library.marker_safe,
                TranslationMode::RunPreserving => &library.run_preserving,
            };
            let pairs = registry
                .as_ref()
                .map(|reg| reg.snapshot_context_for(&segment.id, non_strict_context))
                .unwrap_or_default();
            if let Ok(rendered) = render_prompt(template, segment, config, mode, &pairs) {
                system_tokens =
                    system_tokens.saturating_add(estimate_tokens(&rendered.system) as u64);
                user_tokens = user_tokens.saturating_add(estimate_tokens(&rendered.user) as u64);
            }
            if let Some(reg) = registry.as_ref() {
                reg.pre_populate_text(
                    segment,
                    segment.source.text.clone(),
                    SegmentStatus::Succeeded,
                );
            }
        }
    }

    RenderedPrimaryEstimate {
        primary_requests,
        source_tokens,
        system_tokens,
        user_tokens,
        total_input_tokens: system_tokens.saturating_add(user_tokens),
        output_envelope_tokens,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use bookforge_core::{
        ir::{BlockId, SectionId},
        segment::{
            SegmentBlock, SegmentConstraints, SegmentContext, SegmentId, SegmentMetadata,
            SegmentSource,
        },
    };

    fn sample_segment(id: &str, ordinal: usize, text: &str) -> Segment {
        let block_id = BlockId(format!("b_{ordinal}"));
        Segment {
            id: SegmentId(id.to_string()),
            section_id: SectionId("sec_0".to_string()),
            ordinal,
            block_ids: vec![block_id.clone()],
            source: SegmentSource {
                text: text.to_string(),
                blocks: vec![SegmentBlock {
                    block_id,
                    kind: "paragraph".to_string(),
                    text: text.to_string(),
                    protected_spans: Vec::new(),
                    text_runs: Vec::new(),
                }],
                token_estimate: estimate_tokens(text),
            },
            context: SegmentContext::default(),
            metadata: SegmentMetadata::default(),
            constraints: SegmentConstraints::default(),
            checksum: format!("chk_{ordinal}"),
        }
    }

    #[test]
    fn rendered_estimate_counts_both_messages_and_unspaced_text() {
        let rendered = Rendered {
            system: "a".repeat(400),
            user: "春".repeat(10),
        };
        assert_eq!(estimate_rendered_tokens(&rendered), 100 + 10);
    }

    #[test]
    fn rendered_primary_estimate_includes_prompt_and_context_overhead() {
        let segments = vec![
            sample_segment(
                "seg_0",
                0,
                "The lantern flickered beside the wooden pier while harbor bells rang.",
            ),
            sample_segment(
                "seg_1",
                1,
                "A small sailboat drifted past the breakwater under pale silver clouds.",
            ),
        ];
        let settings = TranslationProfile::Balanced.resolve();
        let mut no_ctx = TranslationRunConfig {
            source_language: Some("English".to_string()),
            target_language: "Italian".to_string(),
            provider: "deepseek".to_string(),
            model: "deepseek-v4-flash".to_string(),
            prompt_version: "batch_v4".to_string(),
            temperature: 0.2,
            scheduler: settings.scheduler.clone(),
            profile: settings.profile,
            model_context_tokens: None,
            max_output_tokens: None,
            batch_max_output_tokens: None,
            compact_prompts: settings.compact_prompts,
            glossary: Default::default(),
            context: crate::ContextRunConfig::default(),
            context_registry: None,
            style: None,
            entities: None,
            pause_signal: None,
            runtime_settings: None,
        };
        let mut small_batch = settings.batch.clone();
        small_batch.max_items = 1;

        let without_context = estimate_rendered_primary_requests(&segments, &no_ctx, &small_batch);
        assert_eq!(without_context.primary_requests, 2);
        assert!(without_context.system_tokens > 0);
        assert!(without_context.user_tokens > without_context.source_tokens);
        assert_eq!(
            without_context.total_input_tokens,
            without_context.system_tokens + without_context.user_tokens
        );

        no_ctx.context = crate::ContextRunConfig {
            window: 3,
            budget_tokens: 1200,
            scope: bookforge_core::config::ContextScope::Chapter,
            strict: false,
        };
        let with_context = estimate_rendered_primary_requests(&segments, &no_ctx, &small_batch);
        assert!(
            with_context.user_tokens > without_context.user_tokens,
            "sliding context window must increase rendered input tokens"
        );
        assert!(
            without_context.output_envelope_tokens > 0,
            "batched estimate must include JSON response envelope overhead"
        );
    }

    #[test]
    fn rendered_primary_estimate_repacks_batches_for_output_and_timeout_caps() {
        // 8 medium blocks in one section fit into a single raw batch, but a
        // tight batch_max_output_tokens cap (like translate's output/latency
        // repacking) must split them in the estimate too.
        let body = "word ".repeat(120);
        let segments = (0..8)
            .map(|i| sample_segment(&format!("seg_{i}"), i, &body))
            .collect::<Vec<_>>();
        let settings = TranslationProfile::V1Fast.resolve();
        let mut config = TranslationRunConfig {
            source_language: Some("English".to_string()),
            target_language: "Italian".to_string(),
            provider: "deepseek".to_string(),
            model: "deepseek-flash".to_string(),
            prompt_version: "batch_v4".to_string(),
            temperature: 0.2,
            scheduler: settings.scheduler.clone(),
            profile: settings.profile,
            model_context_tokens: None,
            max_output_tokens: None,
            batch_max_output_tokens: None,
            compact_prompts: settings.compact_prompts,
            glossary: Default::default(),
            context: crate::ContextRunConfig::default(),
            context_registry: None,
            style: None,
            entities: None,
            pause_signal: None,
            runtime_settings: None,
        };

        let unbounded = estimate_rendered_primary_requests(&segments, &config, &settings.batch);
        assert_eq!(unbounded.primary_requests, 1);

        config.batch_max_output_tokens = Some(500);
        let bounded = estimate_rendered_primary_requests(&segments, &config, &settings.batch);
        assert!(
            bounded.primary_requests > unbounded.primary_requests,
            "output cap must split planned batches ({} vs {})",
            bounded.primary_requests,
            unbounded.primary_requests
        );
        assert!(
            bounded.total_input_tokens > unbounded.total_input_tokens,
            "splitting batches repeats system/prompt scaffold in rendered input tokens"
        );
        assert!(
            bounded.output_envelope_tokens > unbounded.output_envelope_tokens,
            "splitting batches adds per-batch JSON wrapper tokens"
        );

        let mut non_batch = settings.batch.clone();
        non_batch.enabled = false;
        let single_seg = estimate_rendered_primary_requests(&segments, &config, &non_batch);
        assert_eq!(single_seg.output_envelope_tokens, 0);
    }
}

pub mod batch;
pub mod book_bible;
mod budget;
pub mod concurrency;
pub mod double_check;
pub mod editorial_review;
pub mod glossary_proposal;
pub mod latency;
pub mod prompt;
pub mod provider;
pub mod provider_dialects;
pub mod qa_batch;
pub mod rate_controller;
pub mod scheduler;
pub mod telemetry;
mod validation;

pub use batch::{
    BatchItemFailure, BatchItemTranslation, BatchKind, BatchMode, BatchSizer,
    BatchTranslationResult, TranslationBatch, TranslationBatchItem, block_mismatch_findings,
    blocking_source_copy_error, build_translation_batches, collect_repair_items,
    parse_batch_response, repack_batches_for_prompt_overhead, split_batch,
    translate_batches_with_callback, translate_batches_with_control,
};
pub use book_bible::{
    BookBibleConfig, BookBibleEntity, BookBibleGlossaryTerm, BookBibleProposal, BookBibleReport,
    BookBibleStyle, build_book_bible_digest, generate_book_bible,
};
pub use budget::{RenderedPrimaryEstimate, estimate_rendered_primary_requests};
pub use concurrency::{AdaptiveLimiter, PauseSignal, PauseState};
pub use double_check::{
    CorrectionItem, CorrectionRecord, CorrectionStatus, DoubleCheckItem, run_double_check,
};
pub use editorial_review::{
    ConsistencyRule, EditorialFinding, EditorialProgressCallback, EditorialReviewConfig,
    EditorialReviewProgress, EditorialReviewReport, run_editorial_review,
    validate_suggested_translation,
};
pub use glossary_proposal::{
    GLOSSARY_PROPOSAL_PROMPT_NAME, GLOSSARY_PROPOSAL_PROMPT_VERSION, GlossaryProposal,
    GlossaryProposalInput, GlossaryProposalPolicy, GlossaryProposalRun,
    propose_glossary_renderings,
};
pub use prompt::{PromptLibrary, PromptTemplate, Rendered, Substitutions};
pub use provider::{
    AttemptPhase, CompletionRequest, CompletionResponse, FinishReason, LlmError, LlmProvider,
    MockMode, MockProvider, OpenAiCompatibleConfig, OpenAiCompatibleProvider, ProviderCapabilities,
    RequestMetadata, ResponseFormat, WireAttemptFinish, WireAttemptObserver, WireAttemptOutcome,
    WireAttemptStart, model_is_dedicated_reasoner_id, model_ships_with_thinking,
};
pub use provider_dialects::WireDialect;
pub use qa_batch::{qa_segments_parallel, qa_segments_parallel_with_max_output_tokens};
pub use rate_controller::{
    ProviderRateController, RateControllerConfig, RequestObservation, RequestStatus,
};
pub use scheduler::{
    CompletedContext, ContextRegistry, ContextRunConfig, EngineRuntimeSettings, EntityRunConfig,
    GlossaryRunConfig, QaIssue, QaSegmentReview, SegmentTranslation, StyleRunConfig,
    TranslationRunConfig, qa_segments, translate_segments, translate_segments_with_callback,
    translate_segments_with_control,
};
pub use telemetry::{TelemetryLog, telemetry_summary};
pub use validation::should_validate_source_copy;

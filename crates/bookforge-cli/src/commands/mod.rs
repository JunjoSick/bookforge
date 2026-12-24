pub mod audiobook;
pub mod bible;
pub mod control;
pub mod convert;
pub mod correct;
pub mod doctor;
pub mod editorial_review;
pub mod entity;
pub mod estimate;
pub mod glossary;
pub mod ingest_flags;
mod input_snapshot;
pub mod inspect;
pub(crate) mod output;
pub mod plan;
pub mod reconfigure;
pub mod reflow;
pub mod resume;
pub mod retry;
pub mod review;
#[cfg(feature = "serve")]
pub mod serve;
pub mod status;
pub mod style;
pub mod tail;
pub mod translate;
pub mod validate;
#[cfg(feature = "tui")]
pub mod watch;
pub(crate) mod workflow;

/// Lowest accepted dashboard refresh interval in milliseconds. `watch` and
/// `serve` previously enforced different floors (20 vs 50); both now share
/// this one so a flag value behaves identically on either UI.
#[cfg(any(feature = "serve", feature = "tui"))]
pub(crate) const MIN_REFRESH_MS: u64 = 20;

pub(crate) use input_snapshot::resolve_job_input;

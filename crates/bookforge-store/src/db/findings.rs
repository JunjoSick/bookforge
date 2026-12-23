use super::*;

use std::collections::BTreeMap;

pub use bookforge_core::finding::EngineFinding;
pub use bookforge_core::ir::QaFindingSeverity;

// Canonical finding vocabulary (audit remediation): moved to
// `bookforge_core::finding` so the engine, the store, and the CLI all share
// one definition — the CLI used to re-parse engine error strings because the
// classification lived here. This re-export keeps every historical item path
// (`bookforge_store::QaFindingKind`, `bookforge_store::db::QaFindingKind`, and
// `bookforge_store::db::findings::QaFindingKind`) resolving unchanged.
pub use bookforge_core::finding::QaFindingKind;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QaFinding {
    pub kind: QaFindingKind,
    pub severity: QaFindingSeverity,
    pub message: String,
    pub block_id: Option<String>,
}

impl QaFinding {
    /// Build a finding with the kind's [`QaFindingKind::default_severity`]
    /// and no block attribution; override per instance via
    /// [`Self::with_severity`] / [`Self::with_block_id`].
    pub fn new(kind: QaFindingKind, message: impl Into<String>) -> Self {
        Self {
            kind,
            severity: kind.default_severity(),
            message: message.into(),
            block_id: None,
        }
    }

    pub fn with_severity(mut self, severity: QaFindingSeverity) -> Self {
        self.severity = severity;
        self
    }

    pub fn with_block_id(mut self, block_id: impl Into<String>) -> Self {
        self.block_id = Some(block_id.into());
        self
    }
}

impl From<EngineFinding> for QaFinding {
    fn from(finding: EngineFinding) -> Self {
        Self {
            kind: finding.kind,
            severity: finding.severity,
            message: finding.message,
            block_id: finding.block_id,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredQaFinding {
    pub id: String,
    pub segment_id: String,
    pub kind: String,
    pub severity: String,
    pub message: String,
    /// Block attribution (persisted since migration 11). Segment-level
    /// findings and legacy rows read `None`.
    pub block_id: Option<String>,
    /// Optional source excerpt highlighted by the editorial reviewer (migration 15).
    pub source_excerpt: Option<String>,
    /// Optional translated excerpt highlighted by the editorial reviewer (migration 15).
    pub translation_excerpt: Option<String>,
    /// Optional marker-safe full-block replacement suggested by the editorial reviewer (migration 15).
    pub suggested_translation: Option<String>,
    /// Optional reviewer model identifier that produced this finding (migration 15).
    pub reviewer_model: Option<String>,
}

/// Input row for persisting an editorial review finding (`editorial_*` namespace).
#[derive(Debug, Clone, Copy)]
pub struct EditorialQaFindingInput<'a> {
    pub segment_id: &'a str,
    pub block_id: Option<&'a str>,
    pub kind: &'a str,
    pub severity: &'a str,
    pub message: &'a str,
    pub source_excerpt: Option<&'a str>,
    pub translation_excerpt: Option<&'a str>,
    pub suggested_translation: Option<&'a str>,
    pub reviewer_model: Option<&'a str>,
}

/// Persisted whole-book editorial review summary and consistency sheet (migration 15).
#[derive(Debug, Clone, PartialEq)]
pub struct StoredEditorialReview {
    pub job_id: String,
    pub provider: String,
    pub model: String,
    pub reasoning_mode: Option<String>,
    pub consistency_rules_json: String,
    pub summary: Option<String>,
    pub findings_count: usize,
    pub high_severity_count: usize,
    pub auto_fixed_count: usize,
    pub input_tokens: u64,
    pub input_cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_estimate: Option<f64>,
    pub reviewed_at: String,
}

#[derive(Debug, Clone, Copy)]
pub struct SaveEditorialReview<'a> {
    pub job_id: &'a str,
    pub provider: &'a str,
    pub model: &'a str,
    pub reasoning_mode: Option<&'a str>,
    pub consistency_rules_json: &'a str,
    pub summary: Option<&'a str>,
    pub findings_count: usize,
    pub high_severity_count: usize,
    pub auto_fixed_count: usize,
    pub input_tokens: u64,
    pub input_cached_tokens: u64,
    pub output_tokens: u64,
    pub cost_estimate: Option<f64>,
}

impl StoredQaFinding {
    /// Typed decode of the stored kind string. Unknown legacy values decode
    /// to [`QaFindingKind::Other`] instead of failing the load; the raw text
    /// stays in [`Self::kind`] for read transparency.
    pub fn finding_kind(&self) -> QaFindingKind {
        QaFindingKind::from_db_str(&self.kind)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QaFindingCount {
    pub kind: String,
    pub severity: String,
    pub count: usize,
}

impl QaFindingCount {
    pub fn share_percent(&self, total: usize) -> f64 {
        if total == 0 {
            return 0.0;
        }
        (self.count as f64 * 1_000.0 / total as f64).round() / 10.0
    }
}

pub fn classify_segment_error(error: &str) -> Vec<QaFinding> {
    let error = error.trim();
    if error.is_empty() {
        return Vec::new();
    }

    let mut findings: Vec<QaFinding> = Vec::new();
    for encoded_fragment in error
        .split("; ")
        .map(str::trim)
        .filter(|part| !part.is_empty())
    {
        let (explicit_severity, fragment) =
            if let Some(fragment) = encoded_fragment.strip_prefix("warning: ") {
                (Some(QaFindingSeverity::Warning), fragment)
            } else if let Some(fragment) = encoded_fragment.strip_prefix("error: ") {
                (Some(QaFindingSeverity::Error), fragment)
            } else {
                (None, encoded_fragment)
            };
        let kind = classify_failure(fragment);
        if kind == QaFindingKind::Other
            && let Some(previous) = findings.last_mut()
        {
            // Some real messages contain a literal "; " (for example the Toki
            // Pona gate's offending context). Merging unclassifiable tails back
            // keeps the row count equal to the number of real failures.
            previous.message.push_str("; ");
            previous.message.push_str(fragment);
            continue;
        }
        let mut finding = QaFinding::new(kind, fragment);
        if let Some(severity) = explicit_severity {
            finding.severity = severity;
        }
        findings.push(finding);
    }
    findings
}

fn classify_failure(fragment: &str) -> QaFindingKind {
    let lower = fragment.to_lowercase();

    // First match wins. This order moves specific structural and validator
    // failures ahead of broad transport wording so wrapped errors retain their
    // most useful classification. In particular, Interrupted must precede
    // ProviderError because the real string is "provider error: interrupted by
    // user" after LlmError::Provider wraps the operator interrupt.
    // A segment stopped before every block arrived is preserved for retry
    // with this exact message; it is an interruption, not a block mismatch.
    if lower.contains("interrupted by user")
        || lower == "translation interrupted before all blocks completed"
    {
        QaFindingKind::Interrupted
    } else if lower.contains("protected span missing") {
        QaFindingKind::ProtectedSpanMissing
    } else if lower.contains("inline marker missing") {
        QaFindingKind::InlineMarkerMissing
    } else if lower.contains("inline marker duplicated") {
        QaFindingKind::InlineMarkerDuplicated
    } else if lower.contains("unknown inline marker") {
        QaFindingKind::InlineMarkerUnknown
    } else if [
        "invalid inline marker structure",
        "unexpected inline marker close",
        "is closed by",
        "is missing closing tag",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        QaFindingKind::MarkerStructure
    } else if [
        "batch translation block mismatch",
        "missing block translations",
        "block translations, got",
        "returned duplicate block_id",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        QaFindingKind::BatchBlockMismatch
    } else if [
        "unchanged from the source-language prose",
        "of the source-language words",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        QaFindingKind::SourceCopyUnchanged
    } else if [
        "toki pona",
        "pi must group at least two following words",
        "en may only coordinate subjects",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        QaFindingKind::TargetLanguageGate
    } else if [
        "provider error",
        "http error",
        "http status",
        "rate limit",
        "unauthorized",
        "invalid api key",
        "connection",
        "timed out",
        "timeout",
    ]
    .iter()
    .any(|needle| lower.contains(needle))
    {
        QaFindingKind::ProviderError
    } else {
        QaFindingKind::Other
    }
}

pub fn aggregate_findings(findings: impl IntoIterator<Item = QaFinding>) -> Vec<QaFindingCount> {
    let mut counts = BTreeMap::<(QaFindingKind, &'static str), usize>::new();
    for finding in findings {
        *counts
            .entry((finding.kind, finding.severity.as_str()))
            .or_default() += 1;
    }

    let mut breakdown = counts
        .into_iter()
        .map(|((kind, severity), count)| QaFindingCount {
            kind: kind.as_str().to_string(),
            severity: severity.to_string(),
            count,
        })
        .collect::<Vec<_>>();
    breakdown.sort_by(|left, right| {
        right
            .count
            .cmp(&left.count)
            .then_with(|| left.kind.cmp(&right.kind))
    });
    breakdown
}

/// The only severities `qa_findings.severity` accepts. CHECK-style guard in
/// Rust — mirroring how migration 10 enforces statuses without a rebuild for
/// every table: every findings insert funnels through
/// [`insert_qa_finding_row`], so a typo'd or foreign severity can never be
/// persisted and silently misbucket findings downstream.
const FINDING_SEVERITY_DB_TEXTS: &[&str] = &["error", "warning"];

/// Validate a severity string at the insert boundary. Returns the canonical
/// `&'static str` so callers cannot accidentally write through a temporary.
pub(super) fn validated_finding_severity(value: &str) -> Result<&'static str> {
    match value {
        "error" => Ok(QaFindingSeverity::Error.as_str()),
        "warning" => Ok(QaFindingSeverity::Warning.as_str()),
        other => Err(StoreError::Serialization(format!(
            "qa finding severity must be one of {FINDING_SEVERITY_DB_TEXTS:?}, got {other:?}"
        ))),
    }
}

/// The single INSERT choke point for `qa_findings` rows. Every write path —
/// deterministic error-text classification, structured engine findings, LLM
/// review rows, and the migration-8 backfill — goes through here so the
/// severity guard cannot be bypassed and block attribution stays uniform.
pub(super) struct NewQaFindingRow<'a> {
    pub id: &'a str,
    pub segment_id: &'a str,
    pub job_id: &'a str,
    pub severity: &'a str,
    pub kind: &'a str,
    pub message: &'a str,
    pub block_id: Option<&'a str>,
    pub source_excerpt: Option<&'a str>,
    pub translation_excerpt: Option<&'a str>,
    pub suggested_translation: Option<&'a str>,
    pub reviewer_model: Option<&'a str>,
}

pub(super) fn insert_qa_finding_row(conn: &Connection, row: NewQaFindingRow<'_>) -> Result<usize> {
    let severity = validated_finding_severity(row.severity)?;
    Ok(conn.execute(
        "INSERT OR REPLACE INTO qa_findings
         (id, segment_id, job_id, severity, kind, message, block_id,
          source_excerpt, translation_excerpt, suggested_translation, reviewer_model)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            row.id,
            row.segment_id,
            row.job_id,
            severity,
            row.kind,
            row.message,
            row.block_id,
            row.source_excerpt,
            row.translation_excerpt,
            row.suggested_translation,
            row.reviewer_model,
        ],
    )?)
}

impl JobStore {
    /// Replace the stored findings for one segment with the classification of
    /// `error`. Returns how many rows were written.
    pub fn record_segment_findings(
        &self,
        job_id: &str,
        segment_id: &str,
        error: &str,
    ) -> Result<usize> {
        let mut conn = self.conn.borrow_mut();
        // Take the write lock before the freeze check: a manual correction can
        // commit after a model checkpoint and before this best-effort write,
        // and stale model findings must never reattach to the corrected row.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if super::translations::translation_is_human_corrected_on(&tx, job_id, segment_id)? {
            return Ok(0);
        }
        let written = record_segment_findings_on(&tx, job_id, segment_id, error)?;
        tx.commit()?;
        Ok(written)
    }

    /// Replace the stored deterministic findings for one segment with the
    /// given structured engine findings — the canonical
    /// `bookforge_core::finding::EngineFinding` contract. Each row persists
    /// its per-instance severity (the engine may override the kind's default)
    /// and its block attribution when the finding can be pinned to a single
    /// block. LLM-review findings are never disturbed.
    pub fn record_segment_engine_findings(
        &self,
        job_id: &str,
        segment_id: &str,
        findings: &[EngineFinding],
    ) -> Result<usize> {
        let mut conn = self.conn.borrow_mut();
        // Same freeze guard as `record_segment_findings`: the checkpoint writer
        // persists these after the checkpoint transaction has committed.
        let tx = conn.transaction_with_behavior(rusqlite::TransactionBehavior::Immediate)?;
        if super::translations::translation_is_human_corrected_on(&tx, job_id, segment_id)? {
            return Ok(0);
        }
        let written = record_segment_engine_findings_on(&tx, job_id, segment_id, findings)?;
        tx.commit()?;
        Ok(written)
    }

    /// Replace the LLM-review findings for a job without disturbing findings
    /// produced by deterministic validators.
    ///
    /// `severity` is the model's `low`/`medium`/`high` value. High-severity
    /// findings become stored errors; every other value becomes a warning.
    /// Callers collapse repeated issues before this write and put the complete
    /// occurrence/segment/excerpt context in `message`.
    pub fn replace_llm_qa_findings(
        &self,
        job_id: &str,
        findings: &[(&str, &str, &str, &str)],
    ) -> Result<usize> {
        let mut conn = self.conn.borrow_mut();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM qa_findings WHERE job_id = ?1 AND kind GLOB 'llm_*'",
            params![job_id],
        )?;

        let mut inserted = 0usize;
        for (index, (segment_id, kind, severity, message)) in findings.iter().enumerate() {
            let exists = tx.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM segments WHERE job_id = ?1 AND id = ?2
                 )",
                params![job_id, segment_id],
                |row| row.get::<_, bool>(0),
            )?;
            if !exists {
                continue;
            }

            let kind = llm_finding_kind(kind);
            let severity = llm_finding_severity(severity);
            let hash = stable_hash(&format!(
                "{job_id}\u{1f}llm\u{1f}{segment_id}\u{1f}{kind}\u{1f}{index}"
            ));
            let id = format!("qaf_{}", &hash[..24]);
            inserted += insert_qa_finding_row(
                &tx,
                NewQaFindingRow {
                    id: &id,
                    segment_id,
                    job_id,
                    severity,
                    kind: &kind,
                    message,
                    block_id: None,
                    source_excerpt: None,
                    translation_excerpt: None,
                    suggested_translation: None,
                    reviewer_model: None,
                },
            )?;
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Replace the editorial-review findings (`editorial_*`) for a job without
    /// disturbing deterministic or `llm_*` QA findings.
    pub fn replace_editorial_findings(
        &self,
        job_id: &str,
        findings: &[EditorialQaFindingInput<'_>],
    ) -> Result<usize> {
        let mut conn = self.conn.borrow_mut();
        let tx = conn.transaction()?;
        tx.execute(
            "DELETE FROM qa_findings WHERE job_id = ?1 AND kind GLOB 'editorial_*'",
            params![job_id],
        )?;

        let mut inserted = 0usize;
        for (index, item) in findings.iter().enumerate() {
            let exists = tx.query_row(
                "SELECT EXISTS(
                     SELECT 1 FROM segments WHERE job_id = ?1 AND id = ?2
                 )",
                params![job_id, item.segment_id],
                |row| row.get::<_, bool>(0),
            )?;
            if !exists {
                continue;
            }

            let kind = editorial_finding_kind(item.kind);
            let severity = llm_finding_severity(item.severity);
            let hash = stable_hash(&format!(
                "{job_id}\u{1f}editorial\u{1f}{}\u{1f}{}\u{1f}{kind}\u{1f}{index}",
                item.segment_id,
                item.block_id.unwrap_or("")
            ));
            let id = format!("qaf_{}", &hash[..24]);
            inserted += insert_qa_finding_row(
                &tx,
                NewQaFindingRow {
                    id: &id,
                    segment_id: item.segment_id,
                    job_id,
                    severity,
                    kind: &kind,
                    message: item.message,
                    block_id: item.block_id,
                    source_excerpt: item.source_excerpt,
                    translation_excerpt: item.translation_excerpt,
                    suggested_translation: item.suggested_translation,
                    reviewer_model: item.reviewer_model,
                },
            )?;
        }
        tx.commit()?;
        Ok(inserted)
    }

    /// Look up one stored finding by `(job_id, finding_id)`.
    pub fn get_qa_finding(
        &self,
        job_id: &str,
        finding_id: &str,
    ) -> Result<Option<StoredQaFinding>> {
        let conn = self.conn.borrow();
        conn.query_row(
            "SELECT id, segment_id, kind, severity, message, block_id,
                    source_excerpt, translation_excerpt, suggested_translation, reviewer_model
             FROM qa_findings
             WHERE job_id = ?1 AND id = ?2",
            params![job_id, finding_id],
            row_to_stored_qa_finding,
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Delete one stored finding by `(job_id, finding_id)`. Returns true if a row was removed.
    pub fn delete_qa_finding(&self, job_id: &str, finding_id: &str) -> Result<bool> {
        let conn = self.conn.borrow();
        let deleted = conn.execute(
            "DELETE FROM qa_findings WHERE job_id = ?1 AND id = ?2",
            params![job_id, finding_id],
        )?;
        Ok(deleted > 0)
    }

    /// Upsert the latest whole-book editorial review summary and consistency rules for a job.
    pub fn save_editorial_review(&self, review: SaveEditorialReview<'_>) -> Result<()> {
        let now = timestamp_string();
        let conn = self.conn.borrow();
        conn.execute(
            "INSERT INTO editorial_reviews
             (job_id, provider, model, reasoning_mode, consistency_rules_json, summary,
              findings_count, high_severity_count, auto_fixed_count,
              input_tokens, input_cached_tokens, output_tokens, cost_estimate, reviewed_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14)
             ON CONFLICT(job_id) DO UPDATE SET
               provider = excluded.provider,
               model = excluded.model,
               reasoning_mode = excluded.reasoning_mode,
               consistency_rules_json = excluded.consistency_rules_json,
               summary = excluded.summary,
               findings_count = excluded.findings_count,
               high_severity_count = excluded.high_severity_count,
               auto_fixed_count = excluded.auto_fixed_count,
               input_tokens = excluded.input_tokens,
               input_cached_tokens = excluded.input_cached_tokens,
               output_tokens = excluded.output_tokens,
               cost_estimate = excluded.cost_estimate,
               reviewed_at = excluded.reviewed_at",
            params![
                review.job_id,
                review.provider,
                review.model,
                review.reasoning_mode,
                review.consistency_rules_json,
                review.summary,
                review.findings_count as i64,
                review.high_severity_count as i64,
                review.auto_fixed_count as i64,
                review.input_tokens as i64,
                review.input_cached_tokens as i64,
                review.output_tokens as i64,
                review.cost_estimate,
                now,
            ],
        )?;
        Ok(())
    }

    /// Load the latest persisted editorial review summary for a job, if any.
    pub fn load_editorial_review(&self, job_id: &str) -> Result<Option<StoredEditorialReview>> {
        let conn = self.conn.borrow();
        let table_exists: bool = conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'editorial_reviews')",
            [],
            |row| row.get(0),
        )?;
        if !table_exists {
            return Ok(None);
        }
        conn.query_row(
            "SELECT job_id, provider, model, reasoning_mode, consistency_rules_json, summary,
                    findings_count, high_severity_count, auto_fixed_count,
                    input_tokens, input_cached_tokens, output_tokens, cost_estimate, reviewed_at
             FROM editorial_reviews
             WHERE job_id = ?1",
            params![job_id],
            |row| {
                Ok(StoredEditorialReview {
                    job_id: row.get(0)?,
                    provider: row.get(1)?,
                    model: row.get(2)?,
                    reasoning_mode: row.get(3)?,
                    consistency_rules_json: row.get(4)?,
                    summary: row.get(5)?,
                    findings_count: row.get::<_, i64>(6)?.max(0) as usize,
                    high_severity_count: row.get::<_, i64>(7)?.max(0) as usize,
                    auto_fixed_count: row.get::<_, i64>(8)?.max(0) as usize,
                    input_tokens: row.get::<_, i64>(9)?.max(0) as u64,
                    input_cached_tokens: row.get::<_, i64>(10)?.max(0) as u64,
                    output_tokens: row.get::<_, i64>(11)?.max(0) as u64,
                    cost_estimate: row.get(12)?,
                    reviewed_at: row.get(13)?,
                })
            },
        )
        .optional()
        .map_err(StoreError::from)
    }

    /// Drop deterministic findings recorded against one segment (used when a
    /// segment reaches a clean terminal state and `segments.error` goes back
    /// to NULL). LLM-review findings have their own replacement lifecycle.
    pub fn clear_segment_findings(&self, job_id: &str, segment_id: &str) -> Result<()> {
        let conn = self.conn.borrow();
        clear_segment_findings_on(&conn, job_id, segment_id)
    }

    /// Drop stale error findings for segments that no longer carry an error.
    /// Warnings may intentionally belong to succeeded segments.
    pub fn prune_stale_findings(&self, job_id: &str) -> Result<usize> {
        let conn = self.conn.borrow();
        Ok(conn.execute(
            "DELETE FROM qa_findings
             WHERE job_id = ?1
               AND severity = 'error'
               AND kind NOT GLOB 'llm_*'
               AND kind NOT GLOB 'editorial_*'
               AND segment_id IN (
                 SELECT id FROM segments
                 WHERE job_id = ?1 AND (error IS NULL OR TRIM(error) = '')
               )",
            params![job_id],
        )?)
    }

    /// Every stored finding for a job, ordered by segment then id.
    pub fn segment_qa_findings(&self, job_id: &str) -> Result<Vec<StoredQaFinding>> {
        let conn = self.conn.borrow();
        let mut stmt = conn.prepare(
            "SELECT id, segment_id, kind, severity, message, block_id,
                    source_excerpt, translation_excerpt, suggested_translation, reviewer_model
             FROM qa_findings
             WHERE job_id = ?1
             ORDER BY segment_id, id",
        )?;
        let rows = stmt.query_map(params![job_id], row_to_stored_qa_finding)?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }

    /// Count of findings per (kind, severity), count-descending then
    /// kind-ascending.
    pub fn qa_finding_breakdown(&self, job_id: &str) -> Result<Vec<QaFindingCount>> {
        let conn = self.conn.borrow();
        let mut stmt = conn.prepare(
            "SELECT kind, severity, COUNT(*)
             FROM qa_findings
             WHERE job_id = ?1
             GROUP BY kind, severity
             ORDER BY COUNT(*) DESC, kind ASC",
        )?;
        let rows = stmt.query_map(params![job_id], |row| {
            Ok(QaFindingCount {
                kind: row.get(0)?,
                severity: row.get(1)?,
                count: row.get::<_, i64>(2)? as usize,
            })
        })?;
        rows.collect::<std::result::Result<Vec<_>, _>>()
            .map_err(StoreError::from)
    }
}

fn row_to_stored_qa_finding(row: &rusqlite::Row<'_>) -> rusqlite::Result<StoredQaFinding> {
    Ok(StoredQaFinding {
        id: row.get(0)?,
        segment_id: row.get(1)?,
        kind: row.get(2)?,
        severity: row.get(3)?,
        message: row.get(4)?,
        block_id: row.get(5)?,
        source_excerpt: row.get(6)?,
        translation_excerpt: row.get(7)?,
        suggested_translation: row.get(8)?,
        reviewer_model: row.get(9)?,
    })
}

fn editorial_finding_kind(kind: &str) -> String {
    let cleaned = kind.trim().to_ascii_lowercase().replace([' ', '-'], "_");
    let stripped = cleaned.trim_start_matches("editorial_");
    if stripped.is_empty() {
        "editorial_other".to_string()
    } else {
        format!("editorial_{stripped}")
    }
}

fn llm_finding_kind(kind: &str) -> String {
    let kind = kind.trim().trim_start_matches("llm_");
    if kind.is_empty() {
        "llm_other".to_string()
    } else {
        format!("llm_{kind}")
    }
}

fn llm_finding_severity(severity: &str) -> &'static str {
    if severity.trim().eq_ignore_ascii_case("high") {
        QaFindingSeverity::Error.as_str()
    } else {
        QaFindingSeverity::Warning.as_str()
    }
}

#[cfg(test)]
mod llm_findings_tests {
    use super::*;
    use std::{
        fs,
        path::PathBuf,
        sync::atomic::{AtomicU64, Ordering},
    };

    static TEST_COUNTER: AtomicU64 = AtomicU64::new(0);

    #[test]
    fn llm_finding_round_trips_namespaced_with_mapped_severity() {
        let db_path = temp_db_path();
        let store = JobStore::open(&db_path).expect("store opens");
        {
            let conn = store.conn.borrow();
            conn.execute(
                "INSERT INTO jobs
                 (id, input_hash, target_lang, provider, model, status, created_at, updated_at)
                 VALUES ('job_qa', 'hash', 'Italian', 'mock', 'mock', 'running', 'now', 'now')",
                [],
            )
            .expect("job fixture inserts");
            conn.execute(
                "INSERT INTO segments
                 (id, job_id, section_id, ordinal, source_hash, prompt_version,
                  provider, model, status)
                 VALUES ('seg_0', 'job_qa', 'sec_0', 0, 'hash', 'v1',
                         'mock', 'mock', 'needs_review')",
                [],
            )
            .expect("segment fixture inserts");
        }

        store
            .record_segment_findings(
                "job_qa",
                "seg_0",
                "protected span missing from segment 'seg_0': The Cyberiad",
            )
            .expect("deterministic finding writes");
        store
            .replace_llm_qa_findings(
                "job_qa",
                &[(
                    "seg_0",
                    "mistranslation",
                    "high",
                    "high [mistranslation]: title changed occurrences=1 segments=[seg_0]",
                )],
            )
            .expect("LLM finding writes");
        store
            .record_segment_findings(
                "job_qa",
                "seg_0",
                "protected span missing from segment 'seg_0': The Cyberiad",
            )
            .expect("later deterministic refresh preserves LLM finding");

        let findings = store
            .segment_qa_findings("job_qa")
            .expect("findings round trip");
        assert_eq!(findings.len(), 2);
        let deterministic = findings
            .iter()
            .find(|finding| finding.kind == "protected_span_missing")
            .expect("deterministic finding remains distinguishable");
        assert_eq!(deterministic.severity, "error");
        let llm = findings
            .iter()
            .find(|finding| finding.kind == "llm_mistranslation")
            .expect("LLM finding has reserved namespace");
        assert_eq!(llm.severity, "error");
        assert!(llm.message.contains("segments=[seg_0]"));

        drop(store);
        let _ = fs::remove_file(db_path);
    }

    #[test]
    fn editorial_findings_and_review_summary_round_trip_without_disturbing_qa() {
        let db_path = temp_db_path();
        let store = JobStore::open(&db_path).expect("store opens");
        {
            let conn = store.conn.borrow();
            conn.execute(
                "INSERT INTO jobs
                 (id, input_hash, target_lang, provider, model, status, created_at, updated_at)
                 VALUES ('job_ed', 'hash', 'Italian', 'mock', 'mock', 'succeeded', 'now', 'now')",
                [],
            )
            .expect("job fixture inserts");
            conn.execute(
                "INSERT INTO segments
                 (id, job_id, section_id, ordinal, source_hash, prompt_version,
                  provider, model, status)
                 VALUES ('seg_0', 'job_ed', 'sec_0', 0, 'hash', 'v3',
                         'mock', 'mock', 'succeeded')",
                [],
            )
            .expect("segment fixture inserts");
        }

        store
            .replace_llm_qa_findings("job_ed", &[("seg_0", "style", "low", "existing qa note")])
            .expect("llm qa writes");
        store
            .replace_editorial_findings(
                "job_ed",
                &[EditorialQaFindingInput {
                    segment_id: "seg_0",
                    block_id: Some("b_000001"),
                    kind: "mistranslation",
                    severity: "high",
                    message: "Subjective mood required after 'benché'.",
                    source_excerpt: Some("although they march"),
                    translation_excerpt: Some("benché marciano"),
                    suggested_translation: Some("benché marcino"),
                    reviewer_model: Some("anthropic/claude-sonnet-4"),
                }],
            )
            .expect("editorial findings write");

        let findings = store.segment_qa_findings("job_ed").expect("findings read");
        assert_eq!(findings.len(), 2);
        let editorial = findings
            .iter()
            .find(|f| f.kind == "editorial_mistranslation")
            .expect("editorial finding present");
        assert_eq!(editorial.severity, "error");
        assert_eq!(editorial.block_id.as_deref(), Some("b_000001"));
        assert_eq!(
            editorial.source_excerpt.as_deref(),
            Some("although they march")
        );
        assert_eq!(
            editorial.translation_excerpt.as_deref(),
            Some("benché marciano")
        );
        assert_eq!(
            editorial.suggested_translation.as_deref(),
            Some("benché marcino")
        );
        assert_eq!(
            editorial.reviewer_model.as_deref(),
            Some("anthropic/claude-sonnet-4")
        );

        let looked_up = store
            .get_qa_finding("job_ed", &editorial.id)
            .expect("lookup succeeds")
            .expect("finding exists");
        assert_eq!(looked_up, *editorial);

        store
            .save_editorial_review(SaveEditorialReview {
                job_id: "job_ed",
                provider: "openrouter",
                model: "anthropic/claude-sonnet-4",
                reasoning_mode: Some("medium"),
                consistency_rules_json: r#"[{"topic":"Plekhanov","canonical_form":"Plechanov"}]"#,
                summary: Some("Strong overall fidelity with 1 grammar fix."),
                findings_count: 1,
                high_severity_count: 1,
                auto_fixed_count: 0,
                input_tokens: 1200,
                input_cached_tokens: 200,
                output_tokens: 300,
                cost_estimate: Some(0.012),
            })
            .expect("editorial review summary saves");
        let saved_review = store
            .load_editorial_review("job_ed")
            .expect("editorial review loads")
            .expect("summary exists");
        assert_eq!(saved_review.model, "anthropic/claude-sonnet-4");
        assert_eq!(saved_review.high_severity_count, 1);

        assert!(
            store
                .delete_qa_finding("job_ed", &editorial.id)
                .expect("delete succeeds")
        );
        assert!(
            store
                .get_qa_finding("job_ed", &editorial.id)
                .expect("lookup after delete")
                .is_none()
        );

        drop(store);
        let _ = fs::remove_file(db_path);
    }

    fn temp_db_path() -> PathBuf {
        std::env::temp_dir().join(format!(
            "bookforge-llm-findings-{}-{}-{}.sqlite",
            std::process::id(),
            unix_timestamp_nanos(),
            TEST_COUNTER.fetch_add(1, Ordering::Relaxed)
        ))
    }
}

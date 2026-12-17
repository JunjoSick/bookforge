use super::*;
use rusqlite::TransactionBehavior;

/// One staged artifact and its optional pre-existing backup recorded in the
/// durable publication journal (`pending_publications`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPublicationFile {
    pub staged_path: PathBuf,
    pub backup_path: Option<PathBuf>,
    pub destination_path: PathBuf,
    pub expected_sha256: String,
    pub backup_sha256: Option<String>,
}

/// Durable journal record for an in-flight multi-file publication.
///
/// Written in one `IMMEDIATE` transaction BEFORE any live destination file is
/// replaced and deleted in one `IMMEDIATE` transaction AFTER every file has
/// been promoted and synced. If the process terminates abruptly at any point
/// in between, the next mutating command (`resume`, `correct`, `retry`) can
/// roll forward idempotently from `staged_path` (or roll back cleanly from
/// `backup_path` if staged files were removed) without ever exposing a
/// premature `succeeded` status or a split book/report set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PendingPublicationRecord {
    pub job_id: String,
    pub publication_id: String,
    pub kind: String,
    pub stage_dir: PathBuf,
    pub target_status: String,
    pub output_path: PathBuf,
    pub report_json_path: Option<PathBuf>,
    pub report_markdown_path: Option<PathBuf>,
    pub updated_config_json: Option<String>,
    pub files: Vec<PendingPublicationFile>,
    pub created_at: String,
}

fn serialize_files(files: &[PendingPublicationFile]) -> Result<String> {
    let entries: Vec<serde_json::Value> = files
        .iter()
        .map(|entry| {
            serde_json::json!({
                "staged_path": entry.staged_path.to_string_lossy(),
                "backup_path": entry
                    .backup_path
                    .as_ref()
                    .map(|path| path.to_string_lossy().into_owned()),
                "destination_path": entry.destination_path.to_string_lossy(),
                "expected_sha256": entry.expected_sha256,
                "backup_sha256": entry.backup_sha256,
            })
        })
        .collect();
    serde_json::to_string(&entries).map_err(|error| StoreError::Serialization(error.to_string()))
}

fn deserialize_files(raw: &str) -> Result<Vec<PendingPublicationFile>> {
    let values: Vec<serde_json::Value> =
        serde_json::from_str(raw).map_err(|error| StoreError::Serialization(error.to_string()))?;
    values
        .into_iter()
        .map(|value| {
            let staged_path = value
                .get("staged_path")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    StoreError::Serialization(
                        "pending publication file missing staged_path".to_string(),
                    )
                })?;
            let destination_path = value
                .get("destination_path")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    StoreError::Serialization(
                        "pending publication file missing destination_path".to_string(),
                    )
                })?;
            let expected_sha256 = value
                .get("expected_sha256")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    StoreError::Serialization(
                        "pending publication file missing expected_sha256".to_string(),
                    )
                })?;
            let backup_path = value
                .get("backup_path")
                .and_then(serde_json::Value::as_str)
                .map(PathBuf::from);
            let backup_sha256 = value
                .get("backup_sha256")
                .and_then(serde_json::Value::as_str)
                .map(ToOwned::to_owned);
            Ok(PendingPublicationFile {
                staged_path: PathBuf::from(staged_path),
                backup_path,
                destination_path: PathBuf::from(destination_path),
                expected_sha256: expected_sha256.to_owned(),
                backup_sha256,
            })
        })
        .collect()
}

fn validate_target_status(status: &str) -> Result<JobStatus> {
    match JobStatus::from_db_text(status) {
        JobStatus::Unknown(other) => Err(StoreError::Serialization(format!(
            "unsupported pending publication target status '{other}'"
        ))),
        known => Ok(known),
    }
}

fn pending_publications_table_exists(conn: &Connection) -> Result<bool> {
    Ok(conn.query_row(
        "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'pending_publications')",
        [],
        |row| row.get::<_, bool>(0),
    )?)
}

fn insert_pending_publication_on(
    tx: &rusqlite::Transaction<'_>,
    record: &PendingPublicationRecord,
) -> Result<()> {
    let target = validate_target_status(&record.target_status)?;
    let files_json = serialize_files(&record.files)?;
    let created_at = if record.created_at.is_empty() {
        timestamp_string()
    } else {
        record.created_at.clone()
    };
    tx.execute(
        "INSERT OR REPLACE INTO pending_publications
         (job_id, publication_id, kind, stage_dir, target_status, output_path,
          report_json_path, report_markdown_path, updated_config_json, files_json, created_at)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
        params![
            record.job_id,
            record.publication_id,
            record.kind,
            record.stage_dir.to_string_lossy(),
            target.as_db_text(),
            record.output_path.to_string_lossy(),
            record
                .report_json_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            record
                .report_markdown_path
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned()),
            record.updated_config_json.as_deref(),
            files_json,
            created_at,
        ],
    )?;
    Ok(())
}

impl JobStore {
    /// Read any unfinished publication journal row for `job_id`.
    /// Tolerates older read-only databases that predate migration 13.
    pub fn get_pending_publication(
        &self,
        job_id: &str,
    ) -> Result<Option<PendingPublicationRecord>> {
        let conn = self.conn.borrow();
        if !pending_publications_table_exists(&conn)? {
            return Ok(None);
        }
        let row = conn
            .query_row(
                "SELECT job_id, publication_id, kind, stage_dir, target_status, output_path,
                        report_json_path, report_markdown_path, updated_config_json,
                        files_json, created_at
                 FROM pending_publications
                 WHERE job_id = ?1",
                params![job_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, String>(5)?,
                        row.get::<_, Option<String>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        row.get::<_, String>(9)?,
                        row.get::<_, String>(10)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            job_id,
            publication_id,
            kind,
            stage_dir,
            target_status,
            output_path,
            report_json_path,
            report_markdown_path,
            updated_config_json,
            files_json,
            created_at,
        )) = row
        else {
            return Ok(None);
        };
        let files = deserialize_files(&files_json)?;
        Ok(Some(PendingPublicationRecord {
            job_id,
            publication_id,
            kind,
            stage_dir: PathBuf::from(stage_dir),
            target_status,
            output_path: PathBuf::from(output_path),
            report_json_path: report_json_path.map(PathBuf::from),
            report_markdown_path: report_markdown_path.map(PathBuf::from),
            updated_config_json,
            files,
            created_at,
        }))
    }

    /// Phase 1 for `translate`/`resume`: atomically verify the job has not been
    /// stopped or paused (when requested), keep `jobs.status = 'running'` so
    /// success is never exposed prematurely, and record the durable publication
    /// journal row before any live file is replaced.
    pub fn begin_pending_publication(
        &self,
        record: &PendingPublicationRecord,
        reject_if_stopped_or_paused: bool,
    ) -> Result<bool> {
        let mut conn = self.conn.borrow_mut();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM jobs WHERE id = ?1",
                params![record.job_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(status) = status else {
            return Err(StoreError::NotFound(format!(
                "job '{}' was not found",
                record.job_id
            )));
        };
        if reject_if_stopped_or_paused
            && matches!(
                JobStatus::from_db_text(&status),
                JobStatus::Stopped | JobStatus::Paused
            )
        {
            return Ok(false);
        }
        tx.execute(
            "UPDATE jobs SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                JobStatus::Running.as_db_text(),
                timestamp_string(),
                record.job_id
            ],
        )?;
        insert_pending_publication_on(&tx, record)?;
        tx.commit()?;
        Ok(true)
    }

    /// Phase 1 for `correct`: atomically persist the manual correction, move
    /// `jobs.status` to `running` (avoiding premature `succeeded` while the
    /// rebuilt EPUB and reports are being promoted), and record the durable
    /// publication journal row.
    pub fn save_manual_correction_with_pending_publication(
        &self,
        correction: SaveManualCorrection<'_>,
        record: &PendingPublicationRecord,
    ) -> Result<()> {
        if correction.job_id != record.job_id {
            return Err(StoreError::InvalidCorrection(format!(
                "manual correction job '{}' does not match pending publication job '{}'",
                correction.job_id, record.job_id
            )));
        }
        let mut conn = self.conn.borrow_mut();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        super::translations::save_manual_correction_on_tx(&tx, correction)?;
        tx.execute(
            "UPDATE jobs SET status = ?1, updated_at = ?2 WHERE id = ?3",
            params![
                JobStatus::Running.as_db_text(),
                timestamp_string(),
                record.job_id
            ],
        )?;
        insert_pending_publication_on(&tx, record)?;
        tx.commit()?;
        Ok(())
    }

    /// Phase 3: atomically promote `jobs` to the target status, paths, and
    /// optional snapshot JSON and clear the matching `pending_publications`
    /// row. Only called after every staged artifact is safely in place on disk.
    pub fn finalize_pending_publication(&self, job_id: &str, publication_id: &str) -> Result<()> {
        let mut conn = self.conn.borrow_mut();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let row = tx
            .query_row(
                "SELECT target_status, output_path, report_json_path, report_markdown_path,
                        updated_config_json
                 FROM pending_publications
                 WHERE job_id = ?1 AND publication_id = ?2",
                params![job_id, publication_id],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, Option<String>>(2)?,
                        row.get::<_, Option<String>>(3)?,
                        row.get::<_, Option<String>>(4)?,
                    ))
                },
            )
            .optional()?;
        let Some((
            target_status,
            output_path,
            report_json_path,
            report_markdown_path,
            updated_config_json,
        )) = row
        else {
            return Err(StoreError::NotFound(format!(
                "pending publication '{publication_id}' for job '{job_id}' was not found"
            )));
        };
        let target = validate_target_status(&target_status)?;
        let updated = tx.execute(
            "UPDATE jobs
             SET status = ?1,
                 output_path = ?2,
                 report_json_path = COALESCE(?3, report_json_path),
                 report_markdown_path = COALESCE(?4, report_markdown_path),
                 config_json = COALESCE(?5, config_json),
                 updated_at = ?6
             WHERE id = ?7",
            params![
                target.as_db_text(),
                output_path,
                report_json_path,
                report_markdown_path,
                updated_config_json,
                timestamp_string(),
                job_id,
            ],
        )?;
        if updated == 0 {
            return Err(StoreError::NotFound(format!(
                "job '{job_id}' was not found"
            )));
        }
        tx.execute(
            "DELETE FROM pending_publications WHERE job_id = ?1 AND publication_id = ?2",
            params![job_id, publication_id],
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Clear a pending publication journal row after rolling back its files,
    /// optionally recording an explicit non-succeeded status (`failed` or
    /// `interrupted`) so the job never remains stranded in `running`.
    pub fn rollback_pending_publication(
        &self,
        job_id: &str,
        publication_id: &str,
        status: Option<JobStatus>,
    ) -> Result<()> {
        let mut conn = self.conn.borrow_mut();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        ensure_job_exists(&tx, job_id)?;
        tx.execute(
            "DELETE FROM pending_publications WHERE job_id = ?1 AND publication_id = ?2",
            params![job_id, publication_id],
        )?;
        if let Some(status) = status {
            touch_job_unless_status_on(&tx, job_id, status, &[JobStatus::Stopped])?;
        }
        tx.commit()?;
        Ok(())
    }

    /// Atomic SQLite completion for draft-only `resume` runs that preserve an
    /// existing live export and keep the new draft inside a staging folder.
    pub fn finalize_draft_publication(
        &self,
        job_id: &str,
        target_status: JobStatus,
        report_json_path: &Path,
        report_markdown_path: &Path,
        updated_config_json: Option<&str>,
    ) -> Result<bool> {
        let mut conn = self.conn.borrow_mut();
        let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
        let status: Option<String> = tx
            .query_row(
                "SELECT status FROM jobs WHERE id = ?1",
                params![job_id],
                |row| row.get(0),
            )
            .optional()?;
        let Some(status) = status else {
            return Err(StoreError::NotFound(format!(
                "job '{job_id}' was not found"
            )));
        };
        if matches!(
            JobStatus::from_db_text(&status),
            JobStatus::Stopped | JobStatus::Paused
        ) {
            return Ok(false);
        }
        tx.execute(
            "UPDATE jobs
             SET status = ?1,
                 report_json_path = ?2,
                 report_markdown_path = ?3,
                 config_json = COALESCE(?4, config_json),
                 updated_at = ?5
             WHERE id = ?6",
            params![
                target_status.as_db_text(),
                report_json_path.to_string_lossy(),
                report_markdown_path.to_string_lossy(),
                updated_config_json,
                timestamp_string(),
                job_id,
            ],
        )?;
        tx.commit()?;
        Ok(true)
    }
}

-- v3.0 (interruption recovery): durable pending publication journal.
--
-- This file documents the schema delta; it is NOT executed at runtime
-- (schema.rs builds the schema procedurally — see STORE-5). Migration 13 in
-- schema.rs applies the equivalent change, gated behind a `migration_applied`
-- check so reopened stores never take a write lock just to re-record it.
--
-- `pending_publications` records an in-flight multi-file publication (EPUB,
-- JSON report, Markdown report, optional validation report) together with its
-- target SQLite status and metadata updates before any live destination file
-- is replaced. Each job may have at most one pending publication at a time
-- (serialized by the cross-process job publication lock). After all staged
-- files are promoted idempotently, the finalization transaction atomically
-- updates `jobs` and deletes the journal row; an abrupt process kill at any
-- intermediate point leaves the journal row and staging directory intact for
-- idempotent roll-forward or rollback on restart.
CREATE TABLE IF NOT EXISTS pending_publications (
  job_id TEXT PRIMARY KEY,
  publication_id TEXT NOT NULL,
  kind TEXT NOT NULL CHECK(kind IN ('translate', 'resume', 'correct')),
  stage_dir TEXT NOT NULL,
  target_status TEXT NOT NULL,
  output_path TEXT NOT NULL,
  report_json_path TEXT,
  report_markdown_path TEXT,
  updated_config_json TEXT,
  files_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  FOREIGN KEY(job_id) REFERENCES jobs(id) ON DELETE CASCADE
);

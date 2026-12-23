-- v3.0 (smart editorial reviewer): suggested redlines on qa_findings and
-- persisted whole-book editorial review summaries.
--
-- This file documents the schema delta; it is NOT executed at runtime
-- (schema.rs builds the schema procedurally - see STORE-5). Migration 15 in
-- schema.rs adds nullable redline columns to `qa_findings` (`source_excerpt`,
-- `translation_excerpt`, `suggested_translation`, `reviewer_model`) and
-- creates `editorial_reviews` to retain the latest whole-book consistency
-- rules and audit summary per job across restarts.
ALTER TABLE qa_findings ADD COLUMN source_excerpt TEXT;
ALTER TABLE qa_findings ADD COLUMN translation_excerpt TEXT;
ALTER TABLE qa_findings ADD COLUMN suggested_translation TEXT;
ALTER TABLE qa_findings ADD COLUMN reviewer_model TEXT;

CREATE TABLE IF NOT EXISTS editorial_reviews (
  job_id TEXT PRIMARY KEY,
  provider TEXT NOT NULL,
  model TEXT NOT NULL,
  reasoning_mode TEXT,
  consistency_rules_json TEXT NOT NULL DEFAULT '[]',
  summary TEXT,
  findings_count INTEGER NOT NULL DEFAULT 0,
  high_severity_count INTEGER NOT NULL DEFAULT 0,
  auto_fixed_count INTEGER NOT NULL DEFAULT 0,
  input_tokens INTEGER NOT NULL DEFAULT 0,
  input_cached_tokens INTEGER NOT NULL DEFAULT 0,
  output_tokens INTEGER NOT NULL DEFAULT 0,
  cost_estimate REAL,
  reviewed_at TEXT NOT NULL,
  FOREIGN KEY(job_id) REFERENCES jobs(id) ON DELETE CASCADE
);

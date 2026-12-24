-- v3.0 (editorial review studio v2): pre-correction translation revision
-- history so manual edits and applied editorial redlines can be undone or
-- reverted back to the original model translation in one click.
--
-- This file documents the schema delta; it is NOT executed at runtime
-- (schema.rs builds the schema procedurally - see STORE-5). Migration 16 in
-- schema.rs creates `translation_revisions` and its segment-lookup index.
CREATE TABLE IF NOT EXISTS translation_revisions (
  id INTEGER PRIMARY KEY AUTOINCREMENT,
  job_id TEXT NOT NULL,
  segment_id TEXT NOT NULL,
  origin TEXT NOT NULL,
  provider TEXT NOT NULL,
  model TEXT NOT NULL,
  prompt_version TEXT NOT NULL,
  translated_text TEXT NOT NULL,
  blocks_json TEXT NOT NULL,
  created_at TEXT NOT NULL,
  FOREIGN KEY(job_id, segment_id) REFERENCES segments(job_id, id) ON DELETE CASCADE
);

CREATE INDEX IF NOT EXISTS idx_translation_revisions_segment
ON translation_revisions(job_id, segment_id, id DESC);

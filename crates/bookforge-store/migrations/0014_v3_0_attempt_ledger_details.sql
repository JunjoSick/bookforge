-- v3.0 (provider request accounting): per-send wire-attempt ledger details
-- and many-to-many attempt-to-segment mapping.
--
-- This file documents the schema delta; it is NOT executed at runtime
-- (schema.rs builds the schema procedurally — see STORE-5). Migration 14 in
-- schema.rs rebuilds pre-v14 `translation_attempts` tables in one IMMEDIATE
-- transaction so `segment_id` becomes nullable for multi-segment batch/review
-- requests, `outcome` accepts `'in_flight'`, `'cancelled'`, and `'unknown'`,
-- and the append-only trigger allows only the single `'in_flight'` -> terminal
-- transition while keeping all terminal rows permanently immutable.
--
-- Each actual provider wire send (including retries, 429s, batch splits,
-- repairs, fallback, QA, and double-check) gets exactly one row in
-- `translation_attempts` with a durable `attempt_uid`, never storing secrets,
-- prompt text, or model prose. `translation_attempt_segments` joins each
-- request to the segments it served so batch requests are never double-counted.
ALTER TABLE translation_attempts ADD COLUMN attempt_uid TEXT;
ALTER TABLE translation_attempts ADD COLUMN invocation_id TEXT;
ALTER TABLE translation_attempts ADD COLUMN http_status INTEGER;
ALTER TABLE translation_attempts ADD COLUMN finish_reason TEXT;
ALTER TABLE translation_attempts ADD COLUMN retry_reason TEXT;
ALTER TABLE translation_attempts ADD COLUMN latency_ms INTEGER;
ALTER TABLE translation_attempts ADD COLUMN billing_unknown INTEGER NOT NULL DEFAULT 0;
ALTER TABLE translation_attempts ADD COLUMN started_at_ms INTEGER;
ALTER TABLE translation_attempts ADD COLUMN finished_at_ms INTEGER;

CREATE TABLE IF NOT EXISTS translation_attempt_segments (
  attempt_id INTEGER NOT NULL,
  job_id TEXT NOT NULL,
  segment_id TEXT NOT NULL,
  PRIMARY KEY (attempt_id, segment_id),
  FOREIGN KEY(attempt_id) REFERENCES translation_attempts(id) ON DELETE CASCADE,
  FOREIGN KEY(job_id, segment_id) REFERENCES segments(job_id, id)
);

CREATE UNIQUE INDEX IF NOT EXISTS ux_translation_attempts_uid ON translation_attempts(attempt_uid) WHERE attempt_uid IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_translation_attempt_segments_job_segment ON translation_attempt_segments(job_id, segment_id);

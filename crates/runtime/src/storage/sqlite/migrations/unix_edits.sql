-- Retain the first mode and directory identity for undo. While a run is
-- suspended its latest tool output is authoritative, even if another editor
-- saves the live file before the next model turn.
ALTER TABLE run_baselines ADD COLUMN unix_root TEXT;
ALTER TABLE run_baselines ADD COLUMN unix_mode INTEGER;
ALTER TABLE run_baselines ADD COLUMN unix_after BLOB;
ALTER TABLE run_baselines ADD COLUMN unix_conflict INTEGER NOT NULL DEFAULT 0;

ALTER TABLE run_baselines ADD COLUMN unix_root TEXT;
ALTER TABLE run_baselines ADD COLUMN unix_mode INTEGER;
ALTER TABLE run_baselines ADD COLUMN unix_after BLOB;
ALTER TABLE run_baselines ADD COLUMN unix_conflict INTEGER NOT NULL DEFAULT 0;

CREATE INDEX IF NOT EXISTS events_by_run
    ON events(run_id, sequence)
    WHERE run_id IS NOT NULL;

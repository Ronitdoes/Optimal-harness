CREATE TABLE suggestion_usage (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    session_id INTEGER NOT NULL REFERENCES sessions(id),
    branch_id INTEGER NOT NULL REFERENCES branches(id),
    run_id INTEGER REFERENCES runs(id),
    request_id TEXT,
    provider TEXT NOT NULL,
    model TEXT NOT NULL,
    prompt_tokens TEXT NOT NULL,
    completion_tokens TEXT NOT NULL,
    total_tokens TEXT NOT NULL,
    cached_input_tokens TEXT,
    cache_creation_tokens TEXT,
    cost TEXT,
    outcome TEXT NOT NULL CHECK(outcome IN (
        'ok','empty','rejected','tool_call','timeout','cancelled','error','skipped_context'
    )),
    duration_ms INTEGER,
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now'))
);
CREATE INDEX suggestion_usage_by_session ON suggestion_usage(session_id, id);
CREATE INDEX suggestion_usage_by_run ON suggestion_usage(run_id) WHERE run_id IS NOT NULL;

CREATE TABLE IF NOT EXISTS run_checkpoints (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    session_id INTEGER NOT NULL REFERENCES sessions(id),
    branch_id INTEGER NOT NULL REFERENCES branches(id),
    workspace TEXT NOT NULL,
    execution_status TEXT NOT NULL,
    summary_json TEXT NOT NULL CHECK(json_valid(summary_json)),
    diff_artifact TEXT NOT NULL REFERENCES artifacts(digest),
    undone INTEGER NOT NULL DEFAULT 0 CHECK(undone IN (0, 1)),
    created_sequence INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS run_checkpoints_branch_seq
    ON run_checkpoints(branch_id, undone, created_sequence);

INSERT OR IGNORE INTO run_checkpoints(
    run_id, session_id, branch_id, workspace, execution_status,
    summary_json, diff_artifact, undone, created_sequence
)
SELECT
    e.run_id,
    e.session_id,
    r.branch_id,
    COALESCE(json_extract(d.config, '$.workspace'), ''),
    r.status,
    e.payload,
    COALESCE(json_extract(e.payload, '$.diff_artifact'), ''),
    EXISTS(
        SELECT 1 FROM events u
        WHERE u.run_id = e.run_id AND u.kind = 'run_undone'
    ),
    e.sequence
FROM events e
JOIN runs r ON r.id = e.run_id
LEFT JOIN desktop_sessions d ON d.session_id = e.session_id
WHERE e.kind = 'run_summary' AND e.run_id IS NOT NULL;

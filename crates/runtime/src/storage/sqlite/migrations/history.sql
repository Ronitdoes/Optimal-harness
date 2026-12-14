CREATE TABLE desktop_history_events (
    branch_id INTEGER NOT NULL REFERENCES branches(id),
    sequence INTEGER NOT NULL,
    event_id INTEGER NOT NULL REFERENCES events(id),
    kind TEXT NOT NULL,
    origin INTEGER NOT NULL REFERENCES branches(id),
    summary TEXT,
    retired INTEGER,
    PRIMARY KEY (branch_id, sequence)
) WITHOUT ROWID;

CREATE INDEX desktop_history_by_kind ON desktop_history_events(branch_id,kind,sequence,event_id);
CREATE INDEX desktop_history_summary ON desktop_history_events(branch_id,summary,sequence,event_id)
    WHERE summary IS NOT NULL;
CREATE INDEX desktop_history_local_summary ON desktop_history_events(branch_id,origin,summary,sequence,event_id)
    WHERE summary IS NOT NULL;
CREATE INDEX desktop_history_retired ON desktop_history_events(branch_id,retired)
    WHERE retired IS NOT NULL;
CREATE INDEX runs_by_branch_for_desktop ON runs(branch_id,id);

-- The view shares the event classifications between backfill and ongoing inserts.
CREATE VIEW desktop_history_source AS
SELECT e.id,e.sequence,e.kind,r.branch_id AS origin,
    CASE
        WHEN e.kind IN ('run_started','run_resumed','run_waiting_for_resume','run_finished') THEN 'status'
        WHEN e.kind='model_attempt' AND (
            json_extract(e.payload,'$.usage.prompt_tokens') > 0
            OR json_type(e.payload,'$.estimated_input_tokens')='integer'
        ) THEN 'context'
        WHEN e.kind='approval_resolved' AND EXISTS (
            SELECT 1 FROM tool_calls WHERE id=json_extract(e.payload,'$.id') AND manual=1
        ) THEN 'decision'
        WHEN e.kind='tool_recorded' AND json_type(e.payload,'$.artifacts.diff')='text' THEN 'diff_artifact'
        WHEN e.kind='run_summary' THEN 'run_summary'
        WHEN e.kind='run_undone' THEN 'run_undone'
        WHEN e.kind='message' AND json_extract(e.payload,'$.role')='tool' AND EXISTS (
            SELECT 1 FROM json_each(e.payload,'$.content') AS block
            WHERE json_extract(block.value,'$.type')='tool_result' AND (
                json_type(block.value,'$.result.result.diff') IS NOT NULL
                OR json_type(block.value,'$.result.result.staged') IS NOT NULL
                OR json_type(block.value,'$.result.result.unstaged') IS NOT NULL
                OR json_type(block.value,'$.result.result.porcelain') IS NOT NULL
            )
        ) THEN 'diff_message'
    END AS summary,
    CASE
        WHEN e.kind='message' THEN json_extract(e.payload,'$.metadata.stream_id')
        WHEN e.kind IN ('run_waiting_for_resume','run_finished') THEN e.id
    END AS retired
FROM events e JOIN runs r ON r.id=e.run_id
WHERE e.kind IN ('message','run_started','run_resumed','run_waiting_for_resume','run_finished',
    'model_attempt','approval_pending','approval_resolved','approval_invalidated','tool_recorded',
    'run_summary','run_undone');

WITH RECURSIVE ancestry(branch_id,event_id,parent_id) AS (
    SELECT b.id,e.id,e.parent_id FROM branches b JOIN events e ON e.id=b.head
    UNION ALL
    SELECT a.branch_id,e.id,e.parent_id FROM ancestry a JOIN events e ON e.id=a.parent_id
)
INSERT INTO desktop_history_events
SELECT a.branch_id,s.sequence,s.id,s.kind,s.origin,s.summary,s.retired
FROM ancestry a JOIN desktop_history_source s ON s.id=a.event_id;

CREATE TRIGGER desktop_history_append AFTER INSERT ON events BEGIN
    INSERT INTO desktop_history_events
    SELECT origin,sequence,id,kind,origin,summary,retired FROM desktop_history_source WHERE id=NEW.id;
END;

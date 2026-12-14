CREATE TABLE run_baselines (
    run_id INTEGER NOT NULL REFERENCES runs(id),
    path TEXT NOT NULL,
    existed INTEGER NOT NULL CHECK(existed IN (0, 1)),
    digest TEXT REFERENCES artifacts(digest),
    PRIMARY KEY (run_id, path)
);

DROP TRIGGER IF EXISTS desktop_history_append;
DROP VIEW IF EXISTS desktop_history_source;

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

CREATE TRIGGER desktop_history_append AFTER INSERT ON events BEGIN
    INSERT INTO desktop_history_events
    SELECT origin,sequence,id,kind,origin,summary,retired FROM desktop_history_source WHERE id=NEW.id;
END;

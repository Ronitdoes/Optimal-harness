CREATE INDEX IF NOT EXISTS events_user_messages_by_session
    ON events(session_id, sequence)
    WHERE kind = 'message' AND json_extract(payload, '$.role') = 'user';

CREATE INDEX IF NOT EXISTS events_by_run_kind_seq
    ON events(run_id, kind, sequence)
    WHERE run_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS implementation_plans_awaiting
    ON implementation_plans(branch_id, created_sequence DESC)
    WHERE status = 'awaiting_approval';

CREATE INDEX IF NOT EXISTS user_questions_pending_branch
    ON user_questions(branch_id, sequence)
    WHERE status = 'pending';

CREATE INDEX IF NOT EXISTS tool_calls_pending_manual
    ON tool_calls(batch_id, id)
    WHERE manual = 1 AND state = 'pending';

DROP TRIGGER IF EXISTS desktop_history_append;

CREATE TRIGGER desktop_history_append AFTER INSERT ON events
WHEN NEW.kind IN (
    'message', 'run_started', 'run_resumed', 'run_waiting_for_resume', 'run_finished',
    'model_attempt', 'approval_pending', 'approval_resolved', 'approval_invalidated',
    'tool_recorded', 'run_summary', 'run_undone', 'task_list_updated', 'plan_updated'
)
BEGIN
    INSERT INTO desktop_history_events
    SELECT
        r.branch_id,
        NEW.sequence,
        NEW.id,
        NEW.kind,
        r.branch_id,
        CASE
            WHEN NEW.kind IN ('run_started', 'run_resumed', 'run_waiting_for_resume', 'run_finished') THEN 'status'
            WHEN NEW.kind = 'model_attempt' AND (
                json_extract(NEW.payload, '$.usage.prompt_tokens') > 0
                OR json_type(NEW.payload, '$.estimated_input_tokens') = 'integer'
            ) THEN 'context'
            WHEN NEW.kind = 'approval_resolved' AND EXISTS (
                SELECT 1 FROM tool_calls WHERE id = json_extract(NEW.payload, '$.id') AND manual = 1
            ) THEN 'decision'
            WHEN NEW.kind = 'tool_recorded'
                AND instr(NEW.payload, '"diff"') > 0
                AND json_type(NEW.payload, '$.artifacts.diff') = 'text' THEN 'diff_artifact'
            WHEN NEW.kind = 'run_summary' THEN 'run_summary'
            WHEN NEW.kind = 'run_undone' THEN 'run_undone'
            WHEN NEW.kind = 'task_list_updated' THEN 'task_list'
            WHEN NEW.kind = 'plan_updated' THEN 'plan'
            WHEN NEW.kind = 'message'
                AND instr(NEW.payload, '"tool"') > 0
                AND (
                    instr(NEW.payload, '"diff"') > 0
                    OR instr(NEW.payload, '"staged"') > 0
                    OR instr(NEW.payload, '"unstaged"') > 0
                    OR instr(NEW.payload, '"porcelain"') > 0
                )
                AND json_extract(NEW.payload, '$.role') = 'tool'
                AND EXISTS (
                    SELECT 1 FROM json_each(NEW.payload, '$.content') AS block
                    WHERE json_extract(block.value, '$.type') = 'tool_result' AND (
                        json_type(block.value, '$.result.result.diff') IS NOT NULL
                        OR json_type(block.value, '$.result.result.staged') IS NOT NULL
                        OR json_type(block.value, '$.result.result.unstaged') IS NOT NULL
                        OR json_type(block.value, '$.result.result.porcelain') IS NOT NULL
                    )
                ) THEN 'diff_message'
        END,
        CASE
            WHEN NEW.kind = 'message' AND instr(NEW.payload, '"stream_id"') > 0
                THEN json_extract(NEW.payload, '$.metadata.stream_id')
            WHEN NEW.kind IN ('run_waiting_for_resume', 'run_finished') THEN NEW.id
        END
    FROM runs r
    WHERE r.id = NEW.run_id;
END;

ANALYZE;

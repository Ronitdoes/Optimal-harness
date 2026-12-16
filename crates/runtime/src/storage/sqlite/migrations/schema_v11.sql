CREATE TABLE sessions (
    id INTEGER PRIMARY KEY,
    name TEXT NOT NULL UNIQUE,
    next_sequence INTEGER NOT NULL DEFAULT 1
);
CREATE TABLE branches (
    id INTEGER PRIMARY KEY,
    session_id INTEGER NOT NULL REFERENCES sessions(id),
    name TEXT NOT NULL,
    head INTEGER REFERENCES events(id),
    UNIQUE(session_id, name)
);
CREATE TABLE runs (
    id INTEGER PRIMARY KEY,
    branch_id INTEGER NOT NULL REFERENCES branches(id),
    spec TEXT NOT NULL CHECK(json_valid(spec)),
    status TEXT NOT NULL CHECK(status IN
        ('active','waiting','completed','cancelled','interrupted','failed','limit_reached'))
);
CREATE UNIQUE INDEX one_active_run ON runs(branch_id) WHERE status IN ('active','waiting');
CREATE TABLE events (
    id INTEGER PRIMARY KEY,
    session_id INTEGER NOT NULL REFERENCES sessions(id),
    run_id INTEGER REFERENCES runs(id),
    parent_id INTEGER REFERENCES events(id),
    sequence INTEGER NOT NULL,
    kind TEXT NOT NULL,
    version INTEGER NOT NULL DEFAULT 1 CHECK(version = 1),
    payload TEXT NOT NULL CHECK(json_valid(payload)),
    created_at TEXT NOT NULL DEFAULT (strftime('%Y-%m-%dT%H:%M:%fZ','now')),
    UNIQUE(session_id, sequence)
);
CREATE TRIGGER immutable_event_update BEFORE UPDATE ON events
BEGIN SELECT RAISE(ABORT, 'session events are immutable'); END;
CREATE TRIGGER immutable_event_delete BEFORE DELETE ON events
BEGIN SELECT RAISE(ABORT, 'session events are immutable'); END;
CREATE TABLE batches (
    id INTEGER PRIMARY KEY,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    assistant TEXT NOT NULL CHECK(json_valid(assistant)),
    closed INTEGER NOT NULL DEFAULT 0 CHECK(closed IN (0,1))
);
CREATE UNIQUE INDEX one_open_batch ON batches(run_id) WHERE closed = 0;
CREATE TABLE tool_calls (
    id INTEGER PRIMARY KEY AUTOINCREMENT,
    batch_id INTEGER NOT NULL REFERENCES batches(id),
    position INTEGER NOT NULL,
    binding TEXT NOT NULL CHECK(json_valid(binding)),
    manual INTEGER NOT NULL CHECK(manual IN (0,1)),
    state TEXT NOT NULL CHECK(state IN
        ('pending','approved','denied','invalidated','claimed','started','recorded')),
    outcome TEXT CHECK((state = 'recorded') = (outcome IS NOT NULL)
        AND (outcome IS NULL OR json_valid(outcome))),
    UNIQUE(batch_id, position)
);
CREATE TABLE permissions (
    approval_id INTEGER PRIMARY KEY REFERENCES tool_calls(id),
    decision TEXT NOT NULL CHECK(decision IN ('allow','deny')),
    event_id INTEGER NOT NULL REFERENCES events(id)
);
CREATE TABLE usage (
    event_id INTEGER PRIMARY KEY REFERENCES events(id),
    provider TEXT,
    model TEXT,
    request_id TEXT,
    prompt_tokens TEXT NOT NULL,
    completion_tokens TEXT NOT NULL,
    total_tokens TEXT NOT NULL,
    cost TEXT
);
CREATE TABLE compactions (
    event_id INTEGER PRIMARY KEY REFERENCES events(id),
    through_event INTEGER NOT NULL REFERENCES events(id)
);
CREATE TABLE artifacts (
    digest TEXT PRIMARY KEY,
    bytes BLOB NOT NULL
);
CREATE TABLE artifact_refs (
    event_id INTEGER NOT NULL REFERENCES events(id),
    kind TEXT NOT NULL,
    digest TEXT NOT NULL REFERENCES artifacts(digest),
    PRIMARY KEY (event_id, kind)
);
CREATE INDEX runs_by_status ON runs(status);

CREATE TABLE desktop_sessions (
    session_id INTEGER PRIMARY KEY REFERENCES sessions(id),
    config TEXT NOT NULL CHECK(json_valid(config))
);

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

CREATE TABLE provider_jobs (
            provider TEXT NOT NULL,
            model TEXT NOT NULL,
            job TEXT NOT NULL,
            status TEXT NOT NULL,
            PRIMARY KEY (provider, job)
        );

CREATE TABLE run_baselines (
    run_id INTEGER NOT NULL REFERENCES runs(id),
    path TEXT NOT NULL,
    existed INTEGER NOT NULL CHECK(existed IN (0, 1)),
    digest TEXT REFERENCES artifacts(digest),
    PRIMARY KEY (run_id, path)
);

CREATE INDEX events_by_run
    ON events(run_id, sequence)
    WHERE run_id IS NOT NULL;

CREATE TABLE run_checkpoints (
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

CREATE INDEX run_checkpoints_branch_seq
    ON run_checkpoints(branch_id, undone, created_sequence);

CREATE TABLE implementation_plans (
    id TEXT NOT NULL,
    session_id INTEGER NOT NULL REFERENCES sessions(id),
    branch_id INTEGER NOT NULL REFERENCES branches(id),
    run_id INTEGER NOT NULL REFERENCES runs(id),
    created_sequence INTEGER NOT NULL,
    last_sequence INTEGER NOT NULL,
    title TEXT NOT NULL,
    content_artifact TEXT NOT NULL REFERENCES artifacts(digest),
    status TEXT NOT NULL CHECK(status IN ('drafting','awaiting_approval','proceeded_with','rejected','revised')),
    feedback TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (branch_id, id)
);
CREATE INDEX implementation_plans_by_seq ON implementation_plans(branch_id, created_sequence);
CREATE INDEX implementation_plans_by_run ON implementation_plans(run_id, created_sequence);

CREATE TABLE task_lists (
    id TEXT NOT NULL,
    session_id INTEGER NOT NULL REFERENCES sessions(id),
    branch_id INTEGER NOT NULL REFERENCES branches(id),
    run_id INTEGER NOT NULL REFERENCES runs(id),
    created_sequence INTEGER NOT NULL,
    last_sequence INTEGER NOT NULL,
    phase TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (branch_id, id)
);
CREATE INDEX task_lists_by_seq ON task_lists(branch_id, created_sequence);
CREATE INDEX task_lists_by_run ON task_lists(run_id, created_sequence);

CREATE TABLE task_items (
    branch_id INTEGER NOT NULL,
    list_id TEXT NOT NULL,
    id TEXT NOT NULL,
    position INTEGER NOT NULL,
    description TEXT NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('pending','in_progress','completed','failed','skipped')),
    failure_reason TEXT,
    created_at_ms INTEGER NOT NULL,
    updated_at_ms INTEGER NOT NULL,
    PRIMARY KEY (branch_id, list_id, id),
    FOREIGN KEY (branch_id, list_id) REFERENCES task_lists(branch_id, id) ON DELETE CASCADE
);
CREATE INDEX task_items_by_pos ON task_items(branch_id, list_id, position);

CREATE TABLE run_plans (
    run_id INTEGER PRIMARY KEY REFERENCES runs(id),
    plan_id TEXT NOT NULL
);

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
        WHEN e.kind='task_list_updated' THEN 'task_list'
        WHEN e.kind='plan_updated' THEN 'plan'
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
    'run_summary','run_undone','task_list_updated','plan_updated');

CREATE TABLE user_questions (
    id INTEGER PRIMARY KEY REFERENCES tool_calls(id) ON DELETE CASCADE,
    run_id INTEGER NOT NULL REFERENCES runs(id),
    branch_id INTEGER NOT NULL REFERENCES branches(id),
    sequence INTEGER NOT NULL,
    status TEXT NOT NULL CHECK(status IN ('pending', 'answered', 'cancelled')),
    card TEXT NOT NULL CHECK(json_valid(card))
);
CREATE INDEX user_questions_history ON user_questions(branch_id, sequence);
CREATE INDEX user_questions_run ON user_questions(run_id, status);

CREATE TRIGGER desktop_history_question_append AFTER INSERT ON events
WHEN NEW.kind = 'question_updated'
BEGIN
    INSERT INTO desktop_history_events (branch_id,sequence,event_id,kind,origin,summary,retired)
    SELECT branch_id, NEW.sequence, NEW.id, NEW.kind, branch_id, NULL, NULL
    FROM runs WHERE id = NEW.run_id;
END;

CREATE INDEX events_by_parent ON events(parent_id) WHERE parent_id IS NOT NULL;
CREATE INDEX desktop_history_by_event ON desktop_history_events(event_id);
CREATE INDEX desktop_history_by_origin ON desktop_history_events(origin);
CREATE INDEX branches_by_head ON branches(head) WHERE head IS NOT NULL;
CREATE INDEX compactions_by_through ON compactions(through_event);
CREATE INDEX permissions_by_event ON permissions(event_id);
CREATE INDEX batches_by_run ON batches(run_id);
CREATE INDEX artifact_refs_by_digest ON artifact_refs(digest);
CREATE INDEX run_baselines_by_digest ON run_baselines(digest) WHERE digest IS NOT NULL;
CREATE INDEX run_checkpoints_by_session ON run_checkpoints(session_id);
CREATE INDEX run_checkpoints_by_artifact ON run_checkpoints(diff_artifact);
CREATE INDEX implementation_plans_by_session ON implementation_plans(session_id);
CREATE INDEX implementation_plans_by_artifact ON implementation_plans(content_artifact);
CREATE INDEX task_lists_by_session ON task_lists(session_id);

CREATE INDEX events_user_messages_by_session
    ON events(session_id, sequence)
    WHERE kind = 'message' AND json_extract(payload, '$.role') = 'user';

CREATE INDEX events_by_run_kind_seq
    ON events(run_id, kind, sequence)
    WHERE run_id IS NOT NULL;

CREATE INDEX implementation_plans_awaiting
    ON implementation_plans(branch_id, created_sequence DESC)
    WHERE status = 'awaiting_approval';

CREATE INDEX user_questions_pending_branch
    ON user_questions(branch_id, sequence)
    WHERE status = 'pending';

CREATE INDEX tool_calls_pending_manual
    ON tool_calls(batch_id, id)
    WHERE manual = 1 AND state = 'pending';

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

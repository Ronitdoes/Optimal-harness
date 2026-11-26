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

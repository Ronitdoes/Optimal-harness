CREATE TABLE IF NOT EXISTS subagents (
    branch_id INTEGER PRIMARY KEY REFERENCES branches(id) ON DELETE CASCADE,
    parent_id INTEGER NOT NULL REFERENCES branches(id) ON DELETE CASCADE,
    name TEXT NOT NULL,
    settings TEXT NOT NULL CHECK(json_valid(settings)),
    state TEXT NOT NULL,
    result TEXT,
    UNIQUE(parent_id, name)
);

CREATE TABLE desktop_sessions (
    session_id INTEGER PRIMARY KEY REFERENCES sessions(id),
    config TEXT NOT NULL CHECK(json_valid(config))
);

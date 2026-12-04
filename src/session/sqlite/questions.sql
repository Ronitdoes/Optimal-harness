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

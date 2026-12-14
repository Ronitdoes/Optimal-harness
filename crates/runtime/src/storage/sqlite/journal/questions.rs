use super::*;

pub(in crate::storage::sqlite) fn answer_question(
    db: &mut Connection,
    session: &str,
    branch: &str,
    id: i64,
    answers: Answers,
) -> Result<(QuestionCard, bool)> {
    let tx = immediate(db)?;
    let (card, status, closed): (String, String, bool) = tx
        .prepare_cached(
            "SELECT q.card,r.status,a.closed FROM user_questions q
         JOIN runs r ON r.id=q.run_id JOIN branches b ON b.id=q.branch_id
         JOIN sessions s ON s.id=b.session_id JOIN tool_calls c ON c.id=q.id
         JOIN batches a ON a.id=c.batch_id WHERE q.id=?1 AND s.name=?2 AND b.name=?3",
        )?
        .query_row(params![id, session, branch], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?
        .ok_or_else(|| error("Question does not belong to this chat."))?;
    let mut card: QuestionCard = serde_json::from_str(&card)?;
    let answers = card.form.normalize_answers(answers).map_err(StorageError)?;
    match card.status {
        QuestionStatus::Answered if card.answers == answers => {
            return Ok((card, status == "waiting" && !closed));
        }
        QuestionStatus::Answered => {
            return Err(error("These questions already have a different answer."));
        }
        QuestionStatus::Cancelled => return Err(error("These questions have been cancelled.")),
        QuestionStatus::Pending if !closed && matches!(status.as_str(), "active" | "waiting") => (),
        QuestionStatus::Pending => return Err(error("These questions are no longer pending.")),
    }
    let (run, _) = get_run(&tx, card.run_id)?;
    card.status = QuestionStatus::Answered;
    card.completed_at_ms = Some(optimal_core::planning::now_millis());
    card.answers = answers;
    question_state(&tx, run, &card, "answered")?;
    record(
        &tx,
        run,
        id,
        &ToolOutcome::Success {
            result: json!({"answers": card.answers}),
        },
        false,
    )?;
    tx.commit()?;
    Ok((card, status == "waiting"))
}

pub(in crate::storage::sqlite) fn question_answered(
    db: &Connection,
    run_id: i64,
    id: i64,
) -> Result<bool> {
    let state: String = db
        .prepare_cached("SELECT status FROM user_questions WHERE id=?1 AND run_id=?2")?
        .query_row(params![id, run_id], |row| row.get(0))?;
    match state.as_str() {
        "pending" => Ok(false),
        "answered" => Ok(true),
        _ => Err(error("These questions are no longer pending.")),
    }
}

pub(in crate::storage::sqlite) fn park_questions(db: &mut Connection, id: i64) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    tx.prepare_cached("UPDATE runs SET status='waiting' WHERE id=?")?
        .execute([id])?;
    event_raw(&tx, run, "run_waiting_for_resume", r#"{"questions":true}"#)?;
    tx.commit()?;
    Ok(())
}

#[cfg(feature = "service")]
pub(super) fn dormant_question_run(
    db: &Connection,
    session: &str,
    branch: &str,
) -> Result<Option<(i64, String)>> {
    Ok(db
        .prepare_cached(
            "SELECT r.id,r.spec FROM runs r JOIN branches b ON b.id=r.branch_id JOIN sessions s ON s.id=b.session_id
             WHERE s.name=?1 AND b.name=?2 AND r.status='waiting' AND EXISTS (
                SELECT 1 FROM user_questions q JOIN tool_calls c ON c.id=q.id
                JOIN batches a ON a.id=c.batch_id WHERE q.run_id=r.id AND a.closed=0
             )",
        )?
        .query_row(params![session, branch], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?)
}

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn latest_run_spec(
    db: &Connection,
    session: &str,
    branch: &str,
) -> Result<Option<RunSpec>> {
    let spec: Option<String> = db
        .prepare_cached(
            "SELECT COALESCE(
                 (SELECT spec FROM runs WHERE branch_id=b.id ORDER BY id DESC LIMIT 1),
                 inherited.spec
             )
             FROM branches b JOIN sessions s ON s.id=b.session_id
             LEFT JOIN events head ON head.id=b.head
             LEFT JOIN runs inherited ON inherited.id=head.run_id
             WHERE s.name=?1 AND b.name=?2",
        )?
        .query_row(params![session, branch], |row| row.get(0))
        .optional()?
        .flatten();
    spec.map(|spec| Ok(serde_json::from_str(&spec)?))
        .transpose()
}

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn waiting_question_run(
    db: &Connection,
    session: &str,
    branch: &str,
) -> Result<Option<(i64, RunSpec)>> {
    dormant_question_run(db, session, branch)?
        .map(|(id, spec)| Ok((id, serde_json::from_str(&spec)?)))
        .transpose()
}

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn cancel_waiting_question_run(
    db: &mut Connection,
    session: &str,
    branch: &str,
) -> Result<i64> {
    let tx = immediate(db)?;
    let (id, _) = dormant_question_run(&tx, session, branch)?
        .ok_or_else(|| error("This chat has no suspended question run."))?;
    let (run, _) = get_run(&tx, id)?;
    end(&tx, run, RunStatus::Cancelled, None, true)?;
    tx.commit()?;
    Ok(id)
}

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn question_cards(
    db: &Connection,
    branch: i64,
    from: i64,
    through: i64,
    pending_only: bool,
) -> Result<Vec<QuestionCard>> {
    let mut query = if pending_only {
        db.prepare_cached(
            "SELECT card FROM user_questions
             WHERE branch_id=?1 AND status='pending' AND sequence BETWEEN ?2 AND ?3
             ORDER BY sequence",
        )?
    } else {
        db.prepare_cached(
            "SELECT card FROM user_questions
             WHERE branch_id=?1 AND sequence BETWEEN ?2 AND ?3
             ORDER BY sequence",
        )?
    };
    let rows = query.query_map(params![branch, from, through], |row| {
        row.get::<_, String>(0)
    })?;
    rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
}

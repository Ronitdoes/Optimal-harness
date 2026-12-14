use super::*;

pub(super) fn open_batch(db: &Connection, run: Run) -> Result<Option<(i64, String)>> {
    Ok(db
        .prepare_cached("SELECT id,assistant FROM batches WHERE run_id=? AND closed=0")?
        .query_row([run.id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?)
}

pub(super) struct StoredCall {
    pub(super) id: i64,
    pub(super) bound: BoundCall,
    pub(super) state: CallState,
}

pub(super) fn from_row(
    id: i64,
    binding: String,
    state: String,
    outcome: Option<String>,
) -> Result<StoredCall> {
    let state = match state.as_str() {
        "pending" => CallState::Pending,
        "approved" => CallState::Approved,
        "denied" => CallState::Denied,
        "invalidated" => CallState::Invalidated,
        "claimed" => CallState::Claimed,
        "started" => CallState::Started,
        "recorded" => CallState::Recorded(serde_json::from_str(
            &outcome.ok_or_else(|| error("recorded call has no outcome"))?,
        )?),
        _ => return Err(error("unknown journal call state")),
    };
    Ok(StoredCall {
        id,
        bound: serde_json::from_str(&binding)?,
        state,
    })
}

pub(super) fn calls(db: &Connection, batch: i64) -> Result<Vec<StoredCall>> {
    let mut select = db.prepare_cached(
        "SELECT id,binding,state,outcome FROM tool_calls WHERE batch_id=? ORDER BY position",
    )?;
    let mut rows = select.query([batch])?;
    let mut found = Vec::new();
    while let Some(row) = rows.next()? {
        found.push(from_row(
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get(3)?,
        )?);
    }
    Ok(found)
}

pub(super) fn read_batch(db: &Connection, run: Run) -> Result<Option<ToolBatch>> {
    let Some((id, assistant)) = open_batch(db, run)? else {
        return Ok(None);
    };
    Ok(Some(ToolBatch {
        assistant: serde_json::from_str(&assistant)?,
        calls: calls(db, id)?
            .into_iter()
            .map(|call| BatchCall {
                approval_id: Some(call.id),
                bound: call.bound,
            })
            .collect(),
    }))
}

pub(in crate::storage::sqlite) fn propose(
    db: &mut Connection,
    id: i64,
    assistant: Message,
    calls: Vec<BoundCall>,
) -> Result<ToolBatch> {
    let raw = assistant
        .content
        .iter()
        .filter_map(|block| match block {
            optimal_core::model::Content::ToolCall(call) => Some(call),
            _ => None,
        })
        .collect::<Vec<_>>();
    if assistant.role != Role::Assistant
        || calls.is_empty()
        || raw.len() != calls.len()
        || !raw.iter().zip(&calls).all(|(issued, bound)| {
            issued.id == bound.call.id()
                && issued.name == bound.call.name()
                && serde_json::from_str::<serde_json::Map<String, Value>>(&issued.arguments)
                    .is_ok_and(|values| &values == bound.call.arguments())
        })
    {
        return Err(error("tool batch does not match its validated operations"));
    }
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let batch = tx
        .prepare_cached("INSERT INTO batches(run_id,assistant) VALUES (?1,?2) RETURNING id")?
        .query_row(params![id, serde_json::to_string(&assistant)?], |row| {
            row.get::<_, i64>(0)
        })?;
    #[derive(Serialize)]
    struct ApprovalPendingPayload<'a> {
        id: i64,
        operation: &'a BoundCall,
    }
    let mut bound_calls = Vec::with_capacity(calls.len());
    for (position, bound) in calls.into_iter().enumerate() {
        let id = tx
            .prepare_cached(
                "INSERT INTO tool_calls(batch_id,position,binding,manual,state)
                VALUES (?1,?2,?3,?4,'pending') RETURNING id",
            )?
            .query_row(
                params![
                    batch,
                    position,
                    serde_json::to_string(&bound)?,
                    bound.manual
                ],
                |row| row.get::<_, i64>(0),
            )?;
        if bound.call.name() == ASK_USER {
            let sequence = tx
                .prepare_cached(
                    "SELECT s.next_sequence FROM sessions s JOIN branches b ON b.session_id=s.id WHERE b.id=?",
                )?
                .query_row([run.branch], |row| row.get(0))?;
            let card = QuestionCard {
                id,
                run_id: run.id,
                tool_call_id: bound.call.id().into(),
                created_sequence: sequence,
                created_at_ms: optimal_core::planning::now_millis(),
                completed_at_ms: None,
                form: QuestionForm::from_call(&bound.call).map_err(StorageError)?,
                status: QuestionStatus::Pending,
                answers: Answers::new(),
            };
            tx.prepare_cached("INSERT INTO user_questions VALUES (?1,?2,?3,?4,'pending',?5)")?
                .execute(params![
                    id,
                    run.id,
                    run.branch,
                    sequence,
                    serde_json::to_string(&card)?
                ])?;
            event(&tx, run, "question_updated", &card)?;
        } else {
            event(
                &tx,
                run,
                "approval_pending",
                &ApprovalPendingPayload {
                    id,
                    operation: &bound,
                },
            )?;
        }
        bound_calls.push(BatchCall {
            approval_id: Some(id),
            bound,
        });
    }
    tx.commit()?;
    Ok(ToolBatch {
        assistant,
        calls: bound_calls,
    })
}

pub(super) fn question_state(
    db: &Connection,
    run: Run,
    card: &QuestionCard,
    status: &str,
) -> Result<()> {
    db.prepare_cached("UPDATE user_questions SET status=?1,card=?2 WHERE id=?3")?
        .execute(params![status, serde_json::to_string(card)?, card.id])?;
    event(db, run, "question_updated", card)?;
    Ok(())
}

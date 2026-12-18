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
    propose_and_prepare(db, id, assistant, calls, None, None, false).map(|prepared| prepared.batch)
}

pub(in crate::storage::sqlite) fn propose_and_prepare(
    db: &mut Connection,
    id: i64,
    assistant: Message,
    calls: Vec<BoundCall>,
    attempt: Option<ModelAttempt>,
    auto_decisions: Option<Vec<Decision>>,
    claim_and_start: bool,
) -> Result<PreparedBatch> {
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
        || !raw
            .iter()
            .zip(&calls)
            .all(|(issued, bound)| bound.call.matches_issued(issued))
    {
        return Err(error("tool batch does not match its validated operations"));
    }
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let mut events = EventBatch::open(&tx, run)?;
    if let Some(attempt) = &attempt {
        events.push(&tx, "model_attempt", attempt)?;
    }
    let batch = tx
        .prepare_cached("INSERT INTO batches(run_id,assistant) VALUES (?1,?2)")?
        .insert(params![id, serde_json::to_string(&assistant)?])?;
    #[derive(Serialize)]
    struct ApprovalPendingPayload<'a> {
        id: i64,
        operation: &'a serde_json::value::RawValue,
    }
    let mut bound_calls = Vec::with_capacity(calls.len());
    for (position, bound) in calls.into_iter().enumerate() {
        let binding = serde_json::value::to_raw_value(&bound)?;
        let call_id = tx
            .prepare_cached(
                "INSERT INTO tool_calls(batch_id,position,binding,manual,state)
                VALUES (?1,?2,?3,?4,'pending')",
            )?
            .insert(params![batch, position, binding.get(), bound.manual])?;
        if bound.call.name() == ASK_USER {
            let sequence = events.next_sequence();
            let card = QuestionCard {
                id: call_id,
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
                    call_id,
                    run.id,
                    run.branch,
                    sequence,
                    serde_json::to_string(&card)?
                ])?;
            events.push(&tx, "question_updated", &card)?;
        } else {
            events.push(
                &tx,
                "approval_pending",
                &ApprovalPendingPayload {
                    id: call_id,
                    operation: &binding,
                },
            )?;
        }
        bound_calls.push(BatchCall {
            approval_id: Some(call_id),
            bound,
        });
    }
    let mut pre_decisions = None;
    let mut pre_claimed = false;
    // Never auto-decide or pre-claim manual calls or user questions in SQLite.
    if let Some(decisions) = auto_decisions
        && decisions.len() == bound_calls.len()
        && bound_calls
            .iter()
            .all(|entry| !entry.bound.manual && entry.bound.call.name() != ASK_USER)
    {
        let mut outcomes = Vec::with_capacity(bound_calls.len());
        for (entry, decision) in bound_calls.iter().zip(decisions) {
            let call_id = entry.approval_id.expect("inserted tool call id");
            let state = decide_in_batch(&tx, &mut events, call_id, decision)?;
            match state {
                CallState::Approved => {
                    if claim_and_start {
                        change_in_batch(&tx, &mut events, call_id, "claimed", "dispatch_claimed")?;
                        change_in_batch(&tx, &mut events, call_id, "started", "dispatch_started")?;
                    }
                    outcomes.push(None);
                }
                CallState::Denied => outcomes.push(Some(ToolOutcome::Denied)),
                _ => return Err(error("unexpected auto-decision state")),
            }
        }
        pre_decisions = Some(outcomes);
        pre_claimed = claim_and_start;
    }
    events.finish(&tx)?;
    tx.commit()?;
    Ok(PreparedBatch {
        batch: ToolBatch {
            assistant,
            calls: bound_calls,
        },
        decisions: pre_decisions,
        claimed_and_started: pre_claimed,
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

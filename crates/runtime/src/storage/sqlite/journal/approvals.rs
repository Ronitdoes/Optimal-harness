use super::*;

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn can_resume_approval(
    db: &Connection,
    session: &str,
    branch: &str,
    id: i64,
) -> Result<bool> {
    Ok(db
        .prepare_cached(
            "SELECT EXISTS(
            SELECT 1 FROM tool_calls c JOIN batches a ON a.id=c.batch_id
            JOIN runs r ON r.id=a.run_id JOIN branches b ON b.id=r.branch_id
            JOIN sessions s ON s.id=b.session_id JOIN permissions p ON p.approval_id=c.id
            WHERE s.name=?1 AND b.name=?2 AND c.id=?3 AND c.manual=1
              AND c.state IN ('approved','denied') AND a.closed=0 AND r.status='waiting'
              AND r.id=(SELECT MAX(id) FROM runs WHERE branch_id=b.id)
              AND NOT EXISTS (SELECT 1 FROM tool_calls other WHERE other.batch_id=a.id
                              AND other.manual=1 AND other.state='pending')
         )",
        )?
        .query_row(params![session, branch, id], |row| row.get(0))?)
}

pub(in crate::storage::sqlite) fn pending(db: &mut Connection) -> Result<Vec<PendingApproval>> {
    let mut select = db.prepare_cached(
        "SELECT c.id,s.name,b.name,r.id,r.spec,c.binding
        FROM tool_calls c JOIN batches a ON a.id=c.batch_id JOIN runs r ON r.id=a.run_id
        JOIN branches b ON b.id=r.branch_id JOIN sessions s ON s.id=b.session_id
        WHERE c.manual=1 AND c.state='pending' AND a.closed=0 AND r.status IN ('active','waiting')
        ORDER BY c.id",
    )?;
    let mut rows = select.query([])?;
    let mut approvals = Vec::new();
    while let Some(row) = rows.next()? {
        let spec: RunSpec = serde_json::from_str(&row.get::<_, String>(4)?)?;
        let bound: BoundCall = serde_json::from_str(&row.get::<_, String>(5)?)?;
        approvals.push(PendingApproval {
            id: row.get(0)?,
            session: row.get(1)?,
            branch: row.get(2)?,
            run_id: row.get(3)?,
            scope: spec.scope,
            call: bound.call,
        });
    }
    Ok(approvals)
}

pub(super) fn decide_in_batch(
    db: &Connection,
    events: &mut EventBatch,
    id: i64,
    decision: Decision,
) -> Result<CallState> {
    let (state, label, result) = match decision {
        Decision::Allow => ("approved", "allow", CallState::Approved),
        Decision::Deny => ("denied", "deny", CallState::Denied),
    };
    let changed = db
        .prepare_cached("UPDATE tool_calls SET state=?1 WHERE id=?2 AND state='pending'")?
        .execute(params![state, id])?;
    if changed != 1 {
        return Err(error("the approval is no longer pending"));
    }
    #[derive(Serialize)]
    struct ApprovalResolvedPayload {
        id: i64,
        decision: Decision,
    }
    let audit = events.push(
        db,
        "approval_resolved",
        &ApprovalResolvedPayload { id, decision },
    )?;
    db.prepare_cached("INSERT INTO permissions(approval_id,decision,event_id) VALUES (?1,?2,?3)")?
        .execute(params![id, label, audit])?;
    Ok(result)
}

pub(super) fn decide(db: &Connection, run: Run, id: i64, decision: Decision) -> Result<CallState> {
    let mut events = EventBatch::open(db, run)?;
    let result = decide_in_batch(db, &mut events, id, decision)?;
    events.finish(db)?;
    Ok(result)
}

pub(in crate::storage::sqlite) fn resolve(
    db: &mut Connection,
    id: i64,
    decision: Decision,
) -> Result<Decision> {
    resolve_impl(db, id, None, decision).map(|(recorded, _)| recorded)
}

pub(in crate::storage::sqlite) fn resolve_bound(
    db: &mut Connection,
    id: i64,
    expected: &BoundCall,
    decision: Decision,
) -> Result<(Decision, CallState)> {
    resolve_impl(db, id, Some(expected), decision)
}

fn resolve_impl(
    db: &mut Connection,
    id: i64,
    expected: Option<&BoundCall>,
    decision: Decision,
) -> Result<(Decision, CallState)> {
    let tx = immediate(db)?;
    let row = tx
        .prepare_cached(
            "SELECT a.run_id,c.manual,c.state,a.closed,c.binding,c.outcome
        FROM tool_calls c JOIN batches a ON a.id=c.batch_id WHERE c.id=?",
        )?
        .query_row([id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
            ))
        })
        .optional()?
        .ok_or_else(|| error("approval was not found"))?;
    let (run, status) = get_run(&tx, row.0)?;
    if !row.1
        || row.2 == "invalidated"
        || matches!(
            status.as_str(),
            "cancelled" | "interrupted" | "failed" | "limit_reached"
        )
    {
        return Err(error("the approval is stale"));
    }
    if let Some(expected_bound) = expected {
        let parsed = from_row(id, row.4, row.2.clone(), row.5)?;
        if &parsed.bound != expected_bound {
            if matches!(parsed.state, CallState::Pending | CallState::Approved) {
                change(&tx, run, id, "invalidated", "approval_invalidated")?;
                tx.commit()?;
            }
            return Err(error("operation no longer matches its approval binding"));
        }
    }
    let existing = tx
        .prepare_cached("SELECT decision FROM permissions WHERE approval_id=?")?
        .query_row([id], |row| row.get::<_, String>(0))
        .optional()?;
    let (recorded, state) = if let Some(value) = existing {
        if value == "allow" {
            (Decision::Allow, CallState::Approved)
        } else {
            (Decision::Deny, CallState::Denied)
        }
    } else if row.2 == "pending" && !row.3 && matches!(status.as_str(), "active" | "waiting") {
        let state = decide(&tx, run, id, decision)?;
        (decision, state)
    } else {
        return Err(error("the approval is stale"));
    };
    tx.commit()?;
    Ok((recorded, state))
}

pub(super) fn change_in_batch(
    db: &Connection,
    events: &mut EventBatch,
    id: i64,
    state: &str,
    kind: &str,
) -> Result<()> {
    db.prepare_cached("UPDATE tool_calls SET state=?1 WHERE id=?2")?
        .execute(params![state, id])?;
    #[derive(Serialize)]
    struct IdPayload {
        id: i64,
    }
    events.push(db, kind, &IdPayload { id })?;
    Ok(())
}

pub(super) fn change(db: &Connection, run: Run, id: i64, state: &str, kind: &str) -> Result<()> {
    let mut events = EventBatch::open(db, run)?;
    change_in_batch(db, &mut events, id, state, kind)?;
    events.finish(db)
}

fn try_inspect_read_only(
    db: &Connection,
    run_id: i64,
    id: i64,
    bound: &BoundCall,
) -> Result<Option<CallState>> {
    let row = db
        .prepare_cached(
            "SELECT c.binding,c.state,c.outcome FROM tool_calls c
             JOIN batches a ON a.id=c.batch_id JOIN runs r ON r.id=a.run_id
             WHERE c.id=?1 AND r.id=?2 AND a.closed=0 AND r.status='active'",
        )?
        .query_row(params![id, run_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?;
    if let Some((binding, state, outcome)) = row {
        let call = from_row(id, binding, state, outcome)?;
        if &call.bound == bound {
            return Ok(Some(call.state));
        }
    }
    Ok(None)
}

pub(super) fn update_in_batch(
    tx: &Transaction<'_>,
    run: Run,
    events: &mut EventBatch,
    id: i64,
    bound: &BoundCall,
    update: CallUpdate,
) -> Result<CallState> {
    let row = tx
        .prepare_cached(
            "SELECT c.binding,c.state,c.outcome FROM tool_calls c JOIN batches a
        ON a.id=c.batch_id WHERE c.id=?1 AND a.run_id=?2 AND a.closed=0",
        )?
        .query_row(params![id, run.id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
        .optional()?
        .ok_or_else(|| error("operation does not belong to the current batch"))?;
    let call = from_row(id, row.0, row.1, row.2)?;
    if &call.bound != bound {
        if matches!(call.state, CallState::Pending | CallState::Approved) {
            change_in_batch(tx, events, id, "invalidated", "approval_invalidated")?;
        }
        return Err(error("operation no longer matches its approval binding"));
    }
    let state = match (update, call.state) {
        (CallUpdate::Inspect, state) => state,
        (CallUpdate::Decide(decision), CallState::Pending)
            if !bound.manual || decision == Decision::Deny =>
        {
            decide_in_batch(tx, events, id, decision)?
        }
        (
            CallUpdate::Decide(_),
            state @ (CallState::Approved | CallState::Denied | CallState::Invalidated),
        ) => state,
        (CallUpdate::Invalidate, CallState::Pending | CallState::Approved) => {
            change_in_batch(tx, events, id, "invalidated", "approval_invalidated")?;
            CallState::Invalidated
        }
        (
            CallUpdate::Invalidate,
            state @ (CallState::Denied | CallState::Invalidated | CallState::Recorded(_)),
        ) => state,
        (CallUpdate::Claim, CallState::Approved) => {
            change_in_batch(tx, events, id, "claimed", "dispatch_claimed")?;
            CallState::Claimed
        }
        (CallUpdate::Start, CallState::Claimed) => {
            change_in_batch(tx, events, id, "started", "dispatch_started")?;
            CallState::Started
        }
        (
            CallUpdate::Record {
                outcome,
                context_omitted,
            },
            CallState::Claimed | CallState::Started,
        ) => {
            record_in_batch(tx, events, id, &outcome, context_omitted)?;
            CallState::Recorded(if context_omitted {
                ToolOutcome::OutputOmitted
            } else {
                outcome
            })
        }
        _ => return Err(error("invalid or already performed dispatch transition")),
    };
    Ok(state)
}

fn update_in_tx(
    tx: &Transaction<'_>,
    run: Run,
    id: i64,
    bound: &BoundCall,
    update: CallUpdate,
) -> Result<CallState> {
    let mut events = EventBatch::open(tx, run)?;
    let state = update_in_batch(tx, run, &mut events, id, bound, update);
    events.finish(tx)?;
    state
}

pub(in crate::storage::sqlite) fn update(
    db: &mut Connection,
    run_id: i64,
    id: i64,
    bound: BoundCall,
    update: CallUpdate,
) -> Result<CallState> {
    // A single SELECT observes the run, batch and binding in the same snapshot.
    // A changed binding must still be rechecked and invalidated under the writer
    // lock below. No claim or decision is ever performed by this read path.
    if matches!(update, CallUpdate::Inspect)
        && let Some(state) = try_inspect_read_only(db, run_id, id, &bound)?
    {
        return Ok(state);
    }
    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let res = update_in_tx(&tx, run, id, &bound, update);
    tx.commit()?;
    res
}

pub(in crate::storage::sqlite) fn inspect_batch(
    db: &mut Connection,
    run_id: i64,
    calls: Vec<(i64, BoundCall)>,
) -> Result<Vec<CallState>> {
    let mut results = Vec::with_capacity(calls.len());
    let mut needs_write = false;
    for (id, bound) in &calls {
        if let Some(state) = try_inspect_read_only(db, run_id, *id, bound)? {
            results.push(Some(state));
        } else {
            results.push(None);
            needs_write = true;
        }
    }
    if !needs_write {
        return Ok(results.into_iter().map(Option::unwrap).collect());
    }
    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let mut out = Vec::with_capacity(calls.len());
    for ((id, bound), cached) in calls.into_iter().zip(results) {
        if let Some(state) = cached {
            out.push(state);
        } else {
            match update_in_tx(&tx, run, id, &bound, CallUpdate::Inspect) {
                Ok(state) => out.push(state),
                Err(err) => {
                    tx.commit()?;
                    return Err(err);
                }
            }
        }
    }
    tx.commit()?;
    Ok(out)
}

pub(in crate::storage::sqlite) fn decide_batch(
    db: &mut Connection,
    run_id: i64,
    decisions: Vec<(i64, BoundCall, Decision)>,
) -> Result<Vec<CallState>> {
    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let mut events = EventBatch::open(&tx, run)?;
    let mut out = Vec::with_capacity(decisions.len());
    for (id, bound, decision) in decisions {
        let res = update_in_batch(
            &tx,
            run,
            &mut events,
            id,
            &bound,
            CallUpdate::Decide(decision),
        );
        let state = match res {
            Ok(state) => state,
            Err(err) => {
                events.finish(&tx)?;
                tx.commit()?;
                return Err(err);
            }
        };
        let state = if state == CallState::Approved && decision == Decision::Deny {
            let res = update_in_batch(&tx, run, &mut events, id, &bound, CallUpdate::Invalidate);
            match res {
                Ok(state) => state,
                Err(err) => {
                    events.finish(&tx)?;
                    tx.commit()?;
                    return Err(err);
                }
            }
        } else {
            state
        };
        out.push(state);
    }
    events.finish(&tx)?;
    tx.commit()?;
    Ok(out)
}

pub(in crate::storage::sqlite) fn claim_and_start_batch(
    db: &mut Connection,
    run_id: i64,
    calls: Vec<(i64, BoundCall)>,
) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let mut events = EventBatch::open(&tx, run)?;
    for (id, bound) in calls {
        if let Err(err) = update_in_batch(&tx, run, &mut events, id, &bound, CallUpdate::Claim) {
            events.finish(&tx)?;
            tx.commit()?;
            return Err(err);
        }
        // Claim validated the binding and moved this call to Claimed under
        // the same immediate transaction. No other writer can interleave.
        if let Err(err) = change_in_batch(&tx, &mut events, id, "started", "dispatch_started") {
            events.finish(&tx)?;
            tx.commit()?;
            return Err(err);
        }
    }
    events.finish(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(in crate::storage::sqlite) fn record_batch(
    db: &mut Connection,
    run_id: i64,
    entries: Vec<ToolRecordEntry>,
) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let mut events = EventBatch::open(&tx, run)?;
    for entry in entries {
        if let Some(id) = entry.approval_id
            && let Err(err) = update_in_batch(
                &tx,
                run,
                &mut events,
                id,
                &entry.bound,
                CallUpdate::Record {
                    outcome: entry.outcome,
                    context_omitted: entry.context_omitted,
                },
            )
        {
            events.finish(&tx)?;
            tx.commit()?;
            return Err(err);
        }
        if let Some(dispatch) = entry.dispatch {
            events.push(&tx, "tool_dispatch", &dispatch)?;
        }
    }
    events.finish(&tx)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn record(
    db: &Connection,
    run: Run,
    id: i64,
    outcome: &ToolOutcome,
    context_omitted: bool,
) -> Result<()> {
    let mut events = EventBatch::open(db, run)?;
    record_in_batch(db, &mut events, id, outcome, context_omitted)?;
    events.finish(db)
}

pub(super) fn record_in_batch(
    db: &Connection,
    events: &mut EventBatch,
    id: i64,
    outcome: &ToolOutcome,
    context_omitted: bool,
) -> Result<()> {
    let encoded = serde_json::value::to_raw_value(outcome)?;
    let diff_digest = if let ToolOutcome::Applied { result } | ToolOutcome::Success { result } =
        outcome
        && let Some(patch) = result
            .get("diff")
            .and_then(Value::as_str)
            .filter(|patch| !patch.is_empty())
    {
        Some(artifact(db, patch.as_bytes())?)
    } else {
        None
    };
    let output_digest = if encoded.get().len() >= 8192 {
        Some(artifact(db, encoded.get().as_bytes())?)
    } else {
        None
    };
    #[derive(Serialize)]
    struct ToolRecordedArtifacts<'a> {
        #[serde(skip_serializing_if = "Option::is_none")]
        diff: Option<&'a str>,
        #[serde(skip_serializing_if = "Option::is_none")]
        output: Option<&'a str>,
    }
    #[derive(Serialize)]
    struct ToolRecordedPayload<'a> {
        id: i64,
        outcome: &'a serde_json::value::RawValue,
        context_omitted: bool,
        artifacts: ToolRecordedArtifacts<'a>,
    }
    let audit = events.push(
        db,
        "tool_recorded",
        &ToolRecordedPayload {
            id,
            outcome: &encoded,
            context_omitted,
            artifacts: ToolRecordedArtifacts {
                diff: diff_digest.as_deref(),
                output: output_digest.as_deref(),
            },
        },
    )?;
    if let Some(digest) = &diff_digest {
        db.prepare_cached("INSERT INTO artifact_refs VALUES (?1,?2,?3)")?
            .execute(params![audit, "diff", digest])?;
    }
    if let Some(digest) = &output_digest {
        db.prepare_cached("INSERT INTO artifact_refs VALUES (?1,?2,?3)")?
            .execute(params![audit, "output", digest])?;
    }
    let transcript = if context_omitted {
        serde_json::value::to_raw_value(&ToolOutcome::OutputOmitted)?
    } else {
        encoded
    };
    db.prepare_cached("UPDATE tool_calls SET state='recorded',outcome=?1 WHERE id=?2")?
        .execute(params![transcript.get(), id])?;
    Ok(())
}

pub(in crate::storage::sqlite) fn artifact(db: &Connection, bytes: &[u8]) -> Result<String> {
    let digest = format!("{:x}", Sha256::digest(bytes));
    let exists: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM artifacts WHERE digest=?1)")?
        .query_row([&digest], |row| row.get(0))?;
    if !exists {
        db.prepare_cached("INSERT OR IGNORE INTO artifacts(digest,bytes) VALUES (?1,?2)")?
            .execute(params![&digest, bytes])?;
    }
    Ok(digest)
}

pub(super) fn close_current(db: &Connection, run: Run, reconcile: bool) -> Result<Vec<Message>> {
    let mut events = EventBatch::open(db, run)?;
    let transcript = close_current_in_batch(db, run, &mut events, reconcile)?;
    events.finish(db)?;
    Ok(transcript)
}

pub(super) fn close_current_in_batch(
    db: &Connection,
    run: Run,
    events: &mut EventBatch,
    reconcile: bool,
) -> Result<Vec<Message>> {
    let Some((batch, assistant)) = open_batch(db, run)? else {
        return Ok(Vec::new());
    };
    let mut transcript = vec![serde_json::from_str(&assistant)?];
    for call in calls(db, batch)? {
        let outcome = match call.state {
            CallState::Recorded(outcome) => outcome,
            CallState::Denied => ToolOutcome::Denied,
            CallState::Invalidated => ToolOutcome::Skipped,
            CallState::Claimed | CallState::Started if reconcile => {
                let outcome = ToolOutcome::OutcomeUnknown;
                record_in_batch(db, events, call.id, &outcome, false)?;
                outcome
            }
            CallState::Pending | CallState::Approved if reconcile => {
                change_in_batch(db, events, call.id, "invalidated", "approval_invalidated")?;
                ToolOutcome::Skipped
            }
            _ => return Err(error("the batch has unresolved tool calls")),
        };
        transcript.push(tool_message(call.bound.call.id(), &outcome));
    }
    messages_in_batch(db, events, &transcript)?;
    db.prepare_cached("UPDATE batches SET closed=1 WHERE id=?")?
        .execute([batch])?;
    Ok(transcript)
}

pub(in crate::storage::sqlite) fn record_and_close_batch(
    db: &mut Connection,
    run_id: i64,
    entries: Vec<ToolRecordEntry>,
) -> Result<Vec<Message>> {
    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let mut events = EventBatch::open(&tx, run)?;
    for entry in entries {
        if let Some(id) = entry.approval_id
            && let Err(err) = update_in_batch(
                &tx,
                run,
                &mut events,
                id,
                &entry.bound,
                CallUpdate::Record {
                    outcome: entry.outcome,
                    context_omitted: entry.context_omitted,
                },
            )
        {
            events.finish(&tx)?;
            tx.commit()?;
            return Err(err);
        }
        if let Some(dispatch) = entry.dispatch {
            events.push(&tx, "tool_dispatch", &dispatch)?;
        }
    }
    let transcript = close_current_in_batch(&tx, run, &mut events, false)?;
    if transcript.is_empty() {
        return Err(error("there is no open tool batch"));
    }
    events.finish(&tx)?;
    tx.commit()?;
    Ok(transcript)
}

pub(in crate::storage::sqlite) fn close(db: &mut Connection, id: i64) -> Result<Vec<Message>> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let transcript = close_current(&tx, run, false)?;
    if transcript.is_empty() {
        return Err(error("there is no open tool batch"));
    }
    tx.commit()?;
    Ok(transcript)
}

pub(super) fn end(
    db: &Connection,
    run: Run,
    status: RunStatus,
    final_message: Option<Message>,
    reconcile_in_progress: bool,
) -> Result<()> {
    let pending = {
        let mut query = db.prepare_cached(
            "SELECT card FROM user_questions WHERE run_id=? AND status='pending'",
        )?;
        query
            .query_map([run.id], |row| row.get::<_, String>(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for card in pending {
        let mut card: QuestionCard = serde_json::from_str(&card)?;
        card.status = QuestionStatus::Cancelled;
        card.completed_at_ms = Some(optimal_core::planning::now_millis());
        question_state(db, run, &card, "cancelled")?;
    }
    close_current(db, run, true)?;
    reconcile_planning_on_end(db, run, status, reconcile_in_progress)?;
    if let Some(message) = final_message {
        messages(db, run, &[message])?;
    }
    let label = match status {
        RunStatus::Completed => "completed",
        RunStatus::Cancelled => "cancelled",
        RunStatus::Interrupted => "interrupted",
        RunStatus::Failed | RunStatus::Truncated => "failed",
        RunStatus::LimitReached => "limit_reached",
    };
    db.prepare_cached("UPDATE runs SET status=?1 WHERE id=?2")?
        .execute(params![label, run.id])?;
    event(db, run, "run_finished", &status)?;
    Ok(())
}

pub(in crate::storage::sqlite) fn finish(
    db: &mut Connection,
    id: i64,
    status: RunStatus,
    final_message: Option<Message>,
    reconcile_in_progress: bool,
) -> Result<Projection> {
    let valid = match (status, &final_message) {
        (RunStatus::Completed, Some(msg)) => msg.role == Role::Assistant,
        (RunStatus::Completed, None) => false,
        (RunStatus::Truncated, Some(msg)) => {
            msg.is_incomplete()
                && matches!(msg.content.as_slice(), [Content::Text { text }] if !text.trim().is_empty())
        }
        (_, message) => message.is_none(),
    };
    if !valid {
        return Err(error("invalid final message transaction"));
    }
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    if final_message.is_some() && open_batch(&tx, run)?.is_some() {
        return Err(error("cannot complete a run with an open tool batch"));
    }
    end(&tx, run, status, final_message, reconcile_in_progress)?;
    let projection = load_branch(&tx, run.branch)?;
    tx.commit()?;
    Ok(projection)
}

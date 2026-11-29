use super::*;
use crate::{model::Content, session::tool_message};
use rusqlite::Transaction;
use serde_json::json;
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

fn immediate(db: &mut Connection) -> Result<Transaction<'_>> {
    Ok(db.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

#[derive(Clone, Copy)]
struct Run {
    id: i64,
    branch: i64,
}

fn get_run(db: &Connection, id: i64) -> Result<(Run, String)> {
    db.query_row(
        "SELECT branch_id,status FROM runs WHERE id=?",
        [id],
        |row| {
            Ok((
                Run {
                    id,
                    branch: row.get(0)?,
                },
                row.get(1)?,
            ))
        },
    )
    .optional()?
    .ok_or_else(|| error("run was not found"))
}

fn active(db: &Connection, id: i64) -> Result<Run> {
    let (run, status) = get_run(db, id)?;
    if status == "active" {
        Ok(run)
    } else {
        Err(error("the run is no longer active"))
    }
}

fn event(db: &Connection, run: Run, kind: &str, payload: &impl Serialize) -> Result<i64> {
    let sequence: i64 = db.query_row(
        "UPDATE sessions SET next_sequence=next_sequence+1 WHERE id =
            (SELECT session_id FROM branches WHERE id=?)
         RETURNING next_sequence-1",
        [run.branch],
        |row| row.get(0),
    )?;
    let id = db.query_row(
        "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload)
         SELECT session_id,?1,head,?2,?3,?4 FROM branches WHERE id=?5 RETURNING id",
        params![
            run.id,
            sequence,
            kind,
            serde_json::to_string(payload)?,
            run.branch
        ],
        |row| row.get(0),
    )?;
    db.execute(
        "UPDATE branches SET head=?1 WHERE id=?2",
        params![id, run.branch],
    )?;
    Ok(id)
}

pub(super) fn preview(db: &mut Connection, id: i64) -> Result<i64> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let preview = event(&tx, run, "preview_started", &json!({}))?;
    tx.commit()?;
    Ok(preview)
}

pub(super) fn model_attempt(db: &mut Connection, id: i64, attempt: &ModelAttempt) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    event(&tx, run, "model_attempt", attempt)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn tool_dispatch(db: &mut Connection, id: i64, dispatch: &ToolDispatch) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    event(&tx, run, "tool_dispatch", dispatch)?;
    tx.commit()?;
    Ok(())
}

fn messages(db: &Connection, run: Run, messages: &[Message]) -> Result<()> {
    for message in messages {
        let id = event(db, run, "message", message)?;
        if let Some(usage) = &message.metadata.usage {
            db.execute(
                "INSERT INTO usage VALUES (?1,?2,?3,?4,?5,?6,?7,?8)",
                params![
                    id,
                    message.metadata.provider,
                    message.metadata.model,
                    message.metadata.request_id,
                    usage.prompt_tokens.to_string(),
                    usage.completion_tokens.to_string(),
                    usage.total_tokens.to_string(),
                    usage.cost.as_ref().map(ToString::to_string),
                ],
            )?;
        }
    }
    Ok(())
}

const BRANCH_TRAIL: &str = "WITH RECURSIVE trail(id,parent_id,kind,payload) AS (
    SELECT e.id,e.parent_id,e.kind,e.payload FROM events e
        JOIN branches b ON b.head=e.id WHERE b.id=?1
    UNION ALL
    SELECT e.id,e.parent_id,e.kind,e.payload FROM events e JOIN trail t ON e.id=t.parent_id
)";

#[derive(Default)]
pub(super) struct Projection {
    pub(super) history: Vec<Message>,
    pub(super) checkpoint: Option<Checkpoint>,
    pub(super) task_start: Option<usize>,
}

pub(super) fn load_branch(db: &Connection, branch: i64) -> Result<Projection> {
    let mut statement = db.prepare(&format!(
        "{BRANCH_TRAIL} SELECT kind,payload FROM trail
         WHERE kind IN ('message','compaction','run_started') ORDER BY id"
    ))?;
    let mut rows = statement.query([branch])?;
    let mut projection = Projection::default();
    let mut legacy_boundary = true;
    while let Some(row) = rows.next()? {
        let (kind, value): (String, String) = (row.get(0)?, row.get(1)?);
        match kind.as_str() {
            "message" => {
                let message: Message = serde_json::from_str(&value)?;
                if legacy_boundary && message.role == Role::User {
                    projection.task_start = Some(projection.history.len());
                    legacy_boundary = false;
                }
                projection.history.push(message);
            }
            "compaction" => {
                let saved: Checkpoint = serde_json::from_str(&value)?;
                if saved.through > projection.history.len() {
                    return Err(error("compaction boundary is outside its branch"));
                }
                projection.checkpoint = Some(saved);
            }
            "run_started" => {
                let payload: Value = serde_json::from_str(&value)?;
                legacy_boundary = payload.get("task_start").is_none();
                if let Some(start) = payload["task_start"].as_u64() {
                    let start =
                        usize::try_from(start).map_err(|_| error("invalid task boundary"))?;
                    if start > projection.history.len() {
                        return Err(error("task boundary is outside its branch"));
                    }
                    projection.task_start = Some(start);
                }
            }
            _ => unreachable!("branch projection filters event types"),
        }
    }
    Ok(projection)
}

pub(super) fn replay(db: &Connection, session: &str, after: i64) -> Result<Vec<Event>> {
    let session = db
        .query_row("SELECT id FROM sessions WHERE name=?", [session], |row| {
            row.get::<_, i64>(0)
        })
        .optional()?
        .ok_or_else(|| error("session was not found"))?;
    let mut statement = db.prepare(
        "SELECT e.id,e.sequence,e.run_id,b.name,e.kind,e.payload FROM events e
        JOIN runs r ON e.run_id=r.id JOIN branches b ON b.id=r.branch_id
        WHERE e.session_id=?1 AND e.sequence>?2 ORDER BY e.sequence",
    )?;
    let mut rows = statement.query(params![session, after])?;
    let mut events = Vec::new();
    while let Some(row) = rows.next()? {
        events.push(Event {
            id: row.get(0)?,
            sequence: row.get(1)?,
            run_id: row.get(2)?,
            branch: row.get(3)?,
            kind: row.get(4)?,
            payload: serde_json::from_str(&row.get::<_, String>(5)?)?,
        });
    }
    Ok(events)
}

type Beginning = (i64, Option<ToolBatch>, Projection);

pub(super) fn begin(
    db: &mut Connection,
    branch: i64,
    spec: RunSpec,
    resume: bool,
) -> Result<Beginning> {
    let tx = immediate(db)?;
    let previous = tx
        .query_row(
            "SELECT id,status,spec FROM runs WHERE branch_id=?
        ORDER BY id DESC LIMIT 1",
            [branch],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                ))
            },
        )
        .optional()?;
    if let Some((id, state, previous_spec)) = previous {
        if state == "active" {
            return Err(error("this branch already has an active run"));
        }
        if state == "waiting" {
            let run = Run { id, branch };
            if resume && serde_json::from_str::<RunSpec>(&previous_spec)? == spec {
                tx.execute("UPDATE runs SET status='active' WHERE id=?", [id])?;
                event(&tx, run, "run_resumed", &json!({}))?;
                let batch =
                    read_batch(&tx, run)?.ok_or_else(|| error("waiting run has no tool batch"))?;
                let projection = load_branch(&tx, branch)?;
                tx.commit()?;
                return Ok((id, Some(batch), projection));
            }
            end(&tx, run, RunStatus::Cancelled, None)?;
            if resume {
                tx.commit()?;
                return Err(error(
                    "the suspended run's model or operation scope changed",
                ));
            }
        }
        if resume && state == "completed" {
            return Err(error(
                "this run is already complete. Use session replay to read its answer",
            ));
        }
    }
    let id = tx.query_row(
        "INSERT INTO runs(branch_id,spec,status) VALUES (?1,?2,'active') RETURNING id",
        params![branch, serde_json::to_string(&spec)?],
        |row| row.get(0),
    )?;
    let mut projection = load_branch(&tx, branch)?;
    if !resume {
        projection.task_start = Some(projection.history.len());
    }
    let mut payload = serde_json::to_value(&spec)?;
    payload["task_start"] = json!(projection.task_start);
    event(&tx, Run { id, branch }, "run_started", &payload)?;
    tx.commit()?;
    Ok((id, None, projection))
}

pub(super) fn append(db: &mut Connection, id: i64, batch: &[Message]) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    if open_batch(&tx, run)?.is_some() {
        return Err(error(
            "a tool batch must be closed before appending messages",
        ));
    }
    messages(&tx, run, batch)?;
    tx.commit()?;
    Ok(())
}

fn open_batch(db: &Connection, run: Run) -> Result<Option<(i64, String)>> {
    Ok(db
        .query_row(
            "SELECT id,assistant FROM batches WHERE run_id=? AND closed=0",
            [run.id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

struct StoredCall {
    id: i64,
    bound: BoundCall,
    state: CallState,
}

fn from_row(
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

fn calls(db: &Connection, batch: i64) -> Result<Vec<StoredCall>> {
    let mut select = db.prepare(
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

fn read_batch(db: &Connection, run: Run) -> Result<Option<ToolBatch>> {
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

pub(super) fn propose(
    db: &mut Connection,
    id: i64,
    assistant: Message,
    calls: Vec<BoundCall>,
) -> Result<ToolBatch> {
    let raw = assistant
        .content
        .iter()
        .filter_map(|block| match block {
            crate::model::Content::ToolCall(call) => Some(call),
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
    let batch = tx.query_row(
        "INSERT INTO batches(run_id,assistant) VALUES (?1,?2) RETURNING id",
        params![id, serde_json::to_string(&assistant)?],
        |row| row.get::<_, i64>(0),
    )?;
    let mut bound_calls = Vec::with_capacity(calls.len());
    for (position, bound) in calls.into_iter().enumerate() {
        let id = tx.query_row(
            "INSERT INTO tool_calls(batch_id,position,binding,manual,state)
            VALUES (?1,?2,?3,?4,'pending') RETURNING id",
            params![
                batch,
                position,
                serde_json::to_string(&bound)?,
                bound.manual
            ],
            |row| row.get::<_, i64>(0),
        )?;
        event(
            &tx,
            run,
            "approval_pending",
            &json!({ "id": id, "operation": bound }),
        )?;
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

pub(super) fn pending(db: &mut Connection) -> Result<Vec<PendingApproval>> {
    let mut select = db.prepare(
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

fn decide(db: &Connection, run: Run, id: i64, decision: Decision) -> Result<CallState> {
    let (state, label, result) = match decision {
        Decision::Allow => ("approved", "allow", CallState::Approved),
        Decision::Deny => ("denied", "deny", CallState::Denied),
    };
    let changed = db.execute(
        "UPDATE tool_calls SET state=?1 WHERE id=?2 AND state='pending'",
        params![state, id],
    )?;
    if changed != 1 {
        return Err(error("the approval is no longer pending"));
    }
    let audit = event(
        db,
        run,
        "approval_resolved",
        &json!({ "id": id, "decision": decision }),
    )?;
    db.execute(
        "INSERT INTO permissions(approval_id,decision,event_id) VALUES (?1,?2,?3)",
        params![id, label, audit],
    )?;
    Ok(result)
}

pub(super) fn resolve(db: &mut Connection, id: i64, decision: Decision) -> Result<Decision> {
    let tx = immediate(db)?;
    let row = tx
        .query_row(
            "SELECT a.run_id,c.manual,c.state,a.closed
        FROM tool_calls c JOIN batches a ON a.id=c.batch_id WHERE c.id=?",
            [id],
            |row| {
                Ok((
                    row.get::<_, i64>(0)?,
                    row.get::<_, bool>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, bool>(3)?,
                ))
            },
        )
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
    let existing = tx
        .query_row(
            "SELECT decision FROM permissions WHERE approval_id=?",
            [id],
            |row| row.get::<_, String>(0),
        )
        .optional()?;
    let recorded = if let Some(value) = existing {
        if value == "allow" {
            Decision::Allow
        } else {
            Decision::Deny
        }
    } else if row.2 == "pending" && !row.3 && matches!(status.as_str(), "active" | "waiting") {
        decide(&tx, run, id, decision)?;
        decision
    } else {
        return Err(error("the approval is stale"));
    };
    tx.commit()?;
    Ok(recorded)
}

fn change(db: &Connection, run: Run, id: i64, state: &str, kind: &str) -> Result<()> {
    db.execute(
        "UPDATE tool_calls SET state=?1 WHERE id=?2",
        params![state, id],
    )?;
    event(db, run, kind, &json!({ "id": id }))?;
    Ok(())
}

pub(super) fn update(
    db: &mut Connection,
    run_id: i64,
    id: i64,
    bound: BoundCall,
    update: CallUpdate,
) -> Result<CallState> {
    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let row = tx
        .query_row(
            "SELECT c.binding,c.state,c.outcome FROM tool_calls c JOIN batches a
        ON a.id=c.batch_id WHERE c.id=?1 AND a.run_id=?2 AND a.closed=0",
            params![id, run_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| error("operation does not belong to the current batch"))?;
    let call = from_row(id, row.0, row.1, row.2)?;
    if call.bound != bound {
        if matches!(call.state, CallState::Pending | CallState::Approved) {
            change(&tx, run, id, "invalidated", "approval_invalidated")?;
            tx.commit()?;
        }
        return Err(error("operation no longer matches its approval binding"));
    }
    let state = match (update, call.state) {
        (CallUpdate::Inspect, state) => state,
        (CallUpdate::Decide(decision), CallState::Pending)
            if !bound.manual || decision == Decision::Deny =>
        {
            decide(&tx, run, id, decision)?
        }
        (
            CallUpdate::Decide(_),
            state @ (CallState::Approved | CallState::Denied | CallState::Invalidated),
        ) => state,
        (CallUpdate::Invalidate, CallState::Pending | CallState::Approved) => {
            change(&tx, run, id, "invalidated", "approval_invalidated")?;
            CallState::Invalidated
        }
        (
            CallUpdate::Invalidate,
            state @ (CallState::Denied | CallState::Invalidated | CallState::Recorded(_)),
        ) => state,
        (CallUpdate::Claim, CallState::Approved) => {
            change(&tx, run, id, "claimed", "dispatch_claimed")?;
            CallState::Claimed
        }
        (CallUpdate::Start, CallState::Claimed) => {
            change(&tx, run, id, "started", "dispatch_started")?;
            CallState::Started
        }
        (
            CallUpdate::Record {
                outcome,
                context_omitted,
            },
            CallState::Claimed | CallState::Started,
        ) => {
            record(&tx, run, id, &outcome, context_omitted)?;
            CallState::Recorded(if context_omitted {
                ToolOutcome::OutputOmitted
            } else {
                outcome
            })
        }
        _ => return Err(error("invalid or already performed dispatch transition")),
    };
    tx.commit()?;
    Ok(state)
}

fn record(
    db: &Connection,
    run: Run,
    id: i64,
    outcome: &ToolOutcome,
    context_omitted: bool,
) -> Result<()> {
    let encoded = serde_json::to_string(outcome)?;
    let mut refs = serde_json::Map::new();
    if let ToolOutcome::Applied { result } | ToolOutcome::Success { result } = outcome
        && let Some(patch) = result
            .get("diff")
            .and_then(Value::as_str)
            .filter(|patch| !patch.is_empty())
    {
        refs.insert("diff".into(), json!(artifact(db, patch.as_bytes())?));
    }
    if encoded.len() >= 8192 {
        refs.insert("output".into(), json!(artifact(db, encoded.as_bytes())?));
    }
    let audit = event(
        db,
        run,
        "tool_recorded",
        &json!({ "id": id, "outcome": outcome, "context_omitted": context_omitted, "artifacts": refs }),
    )?;
    for (kind, digest) in refs {
        db.execute(
            "INSERT INTO artifact_refs VALUES (?1,?2,?3)",
            params![audit, kind, digest.as_str()],
        )?;
    }
    let transcript = if context_omitted {
        serde_json::to_string(&ToolOutcome::OutputOmitted)?
    } else {
        encoded
    };
    db.execute(
        "UPDATE tool_calls SET state='recorded',outcome=?1 WHERE id=?2",
        params![transcript, id],
    )?;
    Ok(())
}

fn artifact(db: &Connection, bytes: &[u8]) -> Result<String> {
    let digest = format!("{:x}", Sha256::digest(bytes));
    db.execute(
        "INSERT OR IGNORE INTO artifacts(digest,bytes) VALUES (?1,?2)",
        params![digest, bytes],
    )?;
    Ok(digest)
}

fn close_current(db: &Connection, run: Run, reconcile: bool) -> Result<Vec<Message>> {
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
                record(db, run, call.id, &outcome, false)?;
                outcome
            }
            CallState::Pending | CallState::Approved if reconcile => {
                change(db, run, call.id, "invalidated", "approval_invalidated")?;
                ToolOutcome::Skipped
            }
            _ => return Err(error("the batch has unresolved tool calls")),
        };
        transcript.push(tool_message(call.bound.call.id(), &outcome));
    }
    messages(db, run, &transcript)?;
    db.execute("UPDATE batches SET closed=1 WHERE id=?", [batch])?;
    Ok(transcript)
}

pub(super) fn close(db: &mut Connection, id: i64) -> Result<Vec<Message>> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let transcript = close_current(&tx, run, false)?;
    if transcript.is_empty() {
        return Err(error("there is no open tool batch"));
    }
    tx.commit()?;
    Ok(transcript)
}

fn end(db: &Connection, run: Run, status: RunStatus, final_message: Option<Message>) -> Result<()> {
    close_current(db, run, true)?;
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
    db.execute(
        "UPDATE runs SET status=?1 WHERE id=?2",
        params![label, run.id],
    )?;
    event(db, run, "run_finished", &status)?;
    Ok(())
}

pub(super) fn finish(
    db: &mut Connection,
    id: i64,
    status: RunStatus,
    final_message: Option<Message>,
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
    end(&tx, run, status, final_message)?;
    let projection = load_branch(&tx, run.branch)?;
    tx.commit()?;
    Ok(projection)
}

pub(super) fn recover(db: &mut Connection) -> Result<()> {
    let tx = immediate(db)?;
    recover_branch(&tx, None)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn recover_branch(db: &Transaction<'_>, branch: Option<i64>) -> Result<()> {
    let active_runs = {
        let mut select = db.prepare(
            "SELECT id,branch_id FROM runs
             WHERE status='active' AND (?1 IS NULL OR branch_id=?1) ORDER BY id",
        )?;
        select
            .query_map([branch], |row| {
                Ok(Run {
                    id: row.get(0)?,
                    branch: row.get(1)?,
                })
            })?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for run in active_runs {
        let stored = match open_batch(db, run)? {
            Some((batch, _)) => calls(db, batch)?,
            None => Vec::new(),
        };
        let uncertain = stored
            .iter()
            .any(|call| matches!(call.state, CallState::Claimed | CallState::Started));
        let can_resume = stored
            .iter()
            .any(|call| matches!(call.state, CallState::Pending | CallState::Approved));
        if can_resume && !uncertain {
            db.execute("UPDATE runs SET status='waiting' WHERE id=?", [run.id])?;
            event(db, run, "run_waiting_for_resume", &json!({}))?;
        } else {
            end(db, run, RunStatus::Interrupted, None)?;
        }
    }
    Ok(())
}

pub(super) fn checkpoint(db: &mut Connection, id: i64, checkpoint: &Checkpoint) -> Result<()> {
    if checkpoint.through == 0 || checkpoint.summary.len() > 64 * 1024 {
        return Err(error("invalid compaction checkpoint"));
    }
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let through_id: i64 = tx.query_row(
        &format!(
            "{BRANCH_TRAIL} SELECT id FROM trail WHERE kind='message' ORDER BY id LIMIT 1 OFFSET ?2"
        ),
        params![run.branch, checkpoint.through - 1],
        |row| row.get(0),
    )?;
    let id = event(&tx, run, "compaction", checkpoint)?;
    tx.execute(
        "INSERT INTO compactions VALUES (?1,?2)",
        params![id, through_id],
    )?;
    tx.commit()?;
    Ok(())
}

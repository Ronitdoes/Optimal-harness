use super::*;
use crate::questions::{ASK_USER, Answers, QuestionCard, QuestionForm, QuestionStatus};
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
    db.prepare_cached("SELECT branch_id,status FROM runs WHERE id=?")?
        .query_row([id], |row| {
            Ok((
                Run {
                    id,
                    branch: row.get(0)?,
                },
                row.get(1)?,
            ))
        })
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
    event_raw(db, run, kind, &serde_json::to_string(payload)?)
}

fn event_raw(db: &Connection, run: Run, kind: &str, payload_json: &str) -> Result<i64> {
    let sequence: i64 = db
        .prepare_cached(
            "UPDATE sessions SET next_sequence=next_sequence+1 WHERE id =
                (SELECT session_id FROM branches WHERE id=?)
             RETURNING next_sequence-1",
        )?
        .query_row([run.branch], |row| row.get(0))?;
    let id = db
        .prepare_cached(
            "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload)
             SELECT session_id,?1,head,?2,?3,?4 FROM branches WHERE id=?5 RETURNING id",
        )?
        .query_row(
            params![run.id, sequence, kind, payload_json, run.branch],
            |row| row.get(0),
        )?;
    db.prepare_cached("UPDATE branches SET head=?1 WHERE id=?2")?
        .execute(params![id, run.branch])?;
    Ok(id)
}

pub(super) fn preview(db: &mut Connection, id: i64) -> Result<i64> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let preview = event_raw(&tx, run, "preview_started", "{}")?;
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

pub(super) fn claim_tool_correction(
    db: &mut Connection,
    id: i64,
    kind: CorrectionKind,
) -> Result<bool> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let claimed = match kind {
        CorrectionKind::Schema => {
            let used = tx
                .prepare_cached(
                    "SELECT EXISTS(SELECT 1 FROM events INDEXED BY events_by_run_kind_seq
                      WHERE run_id = ?1 AND kind = 'tool_correction')",
                )?
                .query_row([run.id], |row| row.get::<_, bool>(0))?;
            if !used {
                event_raw(&tx, run, "tool_correction", "{}")?;
            }
            !used
        }
        CorrectionKind::Parse => {
            let used_count = tx
                .prepare_cached(
                    "SELECT COUNT(*) FROM (
                         SELECT 1 FROM events INDEXED BY events_by_run_kind_seq
                         WHERE run_id = ?1 AND kind = 'tool_parse_correction'
                         LIMIT 2
                     )",
                )?
                .query_row([run.id], |row| row.get::<_, i64>(0))?;
            if used_count < 2 {
                event_raw(&tx, run, "tool_parse_correction", r#"{"kind":"parse"}"#)?;
                true
            } else {
                false
            }
        }
    };
    tx.commit()?;
    Ok(claimed)
}

pub(super) fn tool_dispatch(db: &mut Connection, id: i64, dispatch: &ToolDispatch) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    event(&tx, run, "tool_dispatch", dispatch)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn record_premature_stop_gate(
    db: &mut Connection,
    id: i64,
    gate_event: &PrematureStopGateEvent,
) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    event(&tx, run, "premature_stop_gate", gate_event)?;
    tx.commit()?;
    Ok(())
}

fn messages(db: &Connection, run: Run, messages: &[Message]) -> Result<()> {
    for message in messages {
        let id = event(db, run, "message", message)?;
        if let Some(usage) = &message.metadata.usage {
            db.prepare_cached("INSERT INTO usage VALUES (?1,?2,?3,?4,?5,?6,?7,?8)")?
                .execute(params![
                    id,
                    message.metadata.provider,
                    message.metadata.model,
                    message.metadata.request_id,
                    usage.prompt_tokens.to_string(),
                    usage.completion_tokens.to_string(),
                    usage.total_tokens.to_string(),
                    usage.cost.as_ref().map(ToString::to_string),
                ])?;
        }
    }
    Ok(())
}

const BRANCH_TRAIL: &str = "WITH RECURSIVE trail(id,parent_id) AS (
    SELECT e.id,e.parent_id FROM events e
        JOIN branches b ON b.head=e.id WHERE b.id=?1
    UNION ALL
    SELECT e.id,e.parent_id FROM events e JOIN trail t ON e.id=t.parent_id
)";

#[derive(Default)]
pub(super) struct Projection {
    pub(super) history: Vec<Message>,
    pub(super) checkpoint: Option<Checkpoint>,
    pub(super) task_start: Option<usize>,
}

pub(super) fn load_branch(db: &Connection, branch: i64) -> Result<Projection> {
    let (session_id, head, branch_count): (i64, Option<i64>, i64) = db
        .prepare_cached(
            "SELECT b.session_id, b.head,
                    (SELECT COUNT(*) FROM branches b2 WHERE b2.session_id = b.session_id)
             FROM branches b WHERE b.id = ?1",
        )?
        .query_row([branch], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)))?;
    let Some(head_id) = head else {
        return Ok(Projection::default());
    };
    let mut projection = Projection::default();
    let mut legacy_boundary = true;
    let mut consume = |kind: &str, value: &str| -> Result<()> {
        match kind {
            "message" => {
                let message: Message = serde_json::from_str(value)?;
                if legacy_boundary && message.role == Role::User {
                    projection.task_start = Some(projection.history.len());
                    legacy_boundary = false;
                }
                projection.history.push(message);
            }
            "compaction" => {
                let saved: Checkpoint = serde_json::from_str(value)?;
                if saved.through > projection.history.len() {
                    return Err(error("compaction boundary is outside its branch"));
                }
                projection.checkpoint = Some(saved);
            }
            "run_started" => {
                let payload: Value = serde_json::from_str(value)?;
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
        Ok(())
    };
    if branch_count == 1 {
        let mut statement = db.prepare_cached(
            "SELECT kind, payload FROM events
             WHERE session_id = ?1
               AND sequence <= (SELECT sequence FROM events WHERE id = ?2)
               AND kind IN ('message','compaction','run_started')
             ORDER BY sequence",
        )?;
        let mut rows = statement.query(params![session_id, head_id])?;
        while let Some(row) = rows.next()? {
            let kind = row
                .get_ref(0)?
                .as_str()
                .map_err(|_| error("invalid event kind"))?;
            let value = row
                .get_ref(1)?
                .as_str()
                .map_err(|_| error("invalid event payload"))?;
            consume(kind, value)?;
        }
    } else {
        let mut statement = db.prepare_cached(&format!(
            "{BRANCH_TRAIL} SELECT e.kind,e.payload FROM trail t
             JOIN events e ON e.id=t.id
             WHERE e.kind IN ('message','compaction','run_started') ORDER BY e.id"
        ))?;
        let mut rows = statement.query([branch])?;
        while let Some(row) = rows.next()? {
            let kind = row
                .get_ref(0)?
                .as_str()
                .map_err(|_| error("invalid event kind"))?;
            let value = row
                .get_ref(1)?
                .as_str()
                .map_err(|_| error("invalid event payload"))?;
            consume(kind, value)?;
        }
    }
    Ok(projection)
}

pub(super) fn replay(db: &Connection, session: &str, after: i64) -> Result<Vec<Event>> {
    let session = db
        .prepare_cached("SELECT id FROM sessions WHERE name=?")?
        .query_row([session], |row| row.get::<_, i64>(0))
        .optional()?
        .ok_or_else(|| error("session was not found"))?;
    let mut statement = db.prepare_cached(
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
    plan_id: Option<&str>,
) -> Result<Beginning> {
    let tx = immediate(db)?;
    let previous = tx
        .prepare_cached(
            "SELECT id,status,spec FROM runs WHERE branch_id=?
        ORDER BY id DESC LIMIT 1",
        )?
        .query_row([branch], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
            ))
        })
        .optional()?;
    if let Some((id, state, previous_spec)) = previous {
        if state == "active" {
            return Err(error("this branch already has an active run"));
        }
        if state == "waiting" {
            let run = Run { id, branch };
            if resume && serde_json::from_str::<RunSpec>(&previous_spec)? == spec {
                tx.prepare_cached("UPDATE runs SET status='active' WHERE id=?")?
                    .execute([id])?;
                event_raw(&tx, run, "run_resumed", "{}")?;
                let batch =
                    read_batch(&tx, run)?.ok_or_else(|| error("waiting run has no tool batch"))?;
                let projection = load_branch(&tx, branch)?;
                tx.commit()?;
                return Ok((id, Some(batch), projection));
            }
            end(&tx, run, RunStatus::Cancelled, None, true)?;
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
    let id = tx
        .prepare_cached(
            "INSERT INTO runs(branch_id,spec,status) VALUES (?1,?2,'active') RETURNING id",
        )?
        .query_row(params![branch, serde_json::to_string(&spec)?], |row| {
            row.get(0)
        })?;
    if let Some(plan_id) = plan_id {
        tx.prepare_cached("INSERT OR REPLACE INTO run_plans(run_id, plan_id) VALUES (?1, ?2)")?
            .execute(params![id, plan_id])?;
    }
    let mut projection = load_branch(&tx, branch)?;
    if !resume {
        projection.task_start = Some(projection.history.len());
    }
    #[derive(Serialize)]
    struct RunStartedPayload<'a> {
        #[serde(flatten)]
        spec: &'a RunSpec,
        task_start: Option<usize>,
    }
    event(
        &tx,
        Run { id, branch },
        "run_started",
        &RunStartedPayload {
            spec: &spec,
            task_start: projection.task_start,
        },
    )?;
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
        .prepare_cached("SELECT id,assistant FROM batches WHERE run_id=? AND closed=0")?
        .query_row([run.id], |row| Ok((row.get(0)?, row.get(1)?)))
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
                created_at_ms: crate::planning::now_millis(),
                completed_at_ms: None,
                form: QuestionForm::from_call(&bound.call).map_err(SessionError)?,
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

fn question_state(db: &Connection, run: Run, card: &QuestionCard, status: &str) -> Result<()> {
    db.prepare_cached("UPDATE user_questions SET status=?1,card=?2 WHERE id=?3")?
        .execute(params![status, serde_json::to_string(card)?, card.id])?;
    event(db, run, "question_updated", card)?;
    Ok(())
}

pub(super) fn answer_question(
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
    let answers = card.form.normalize_answers(answers).map_err(SessionError)?;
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
    card.completed_at_ms = Some(crate::planning::now_millis());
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

pub(super) fn question_answered(db: &Connection, run_id: i64, id: i64) -> Result<bool> {
    let state: String = db
        .prepare_cached("SELECT status FROM user_questions WHERE id=?1 AND run_id=?2")?
        .query_row(params![id, run_id], |row| row.get(0))?;
    match state.as_str() {
        "pending" => Ok(false),
        "answered" => Ok(true),
        _ => Err(error("These questions are no longer pending.")),
    }
}

pub(super) fn park_questions(db: &mut Connection, id: i64) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    tx.prepare_cached("UPDATE runs SET status='waiting' WHERE id=?")?
        .execute([id])?;
    event_raw(&tx, run, "run_waiting_for_resume", r#"{"questions":true}"#)?;
    tx.commit()?;
    Ok(())
}

#[cfg(feature = "service")]
fn dormant_question_run(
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
pub(super) fn latest_run_spec(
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
pub(super) fn waiting_question_run(
    db: &Connection,
    session: &str,
    branch: &str,
) -> Result<Option<(i64, RunSpec)>> {
    dormant_question_run(db, session, branch)?
        .map(|(id, spec)| Ok((id, serde_json::from_str(&spec)?)))
        .transpose()
}

#[cfg(feature = "service")]
pub(super) fn cancel_waiting_question_run(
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
pub(super) fn question_cards(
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

pub(super) fn pending(db: &mut Connection) -> Result<Vec<PendingApproval>> {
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

fn decide(db: &Connection, run: Run, id: i64, decision: Decision) -> Result<CallState> {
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
    let audit = event(
        db,
        run,
        "approval_resolved",
        &ApprovalResolvedPayload { id, decision },
    )?;
    db.prepare_cached("INSERT INTO permissions(approval_id,decision,event_id) VALUES (?1,?2,?3)")?
        .execute(params![id, label, audit])?;
    Ok(result)
}

pub(super) fn resolve(db: &mut Connection, id: i64, decision: Decision) -> Result<Decision> {
    let tx = immediate(db)?;
    let row = tx
        .prepare_cached(
            "SELECT a.run_id,c.manual,c.state,a.closed
        FROM tool_calls c JOIN batches a ON a.id=c.batch_id WHERE c.id=?",
        )?
        .query_row([id], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, bool>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, bool>(3)?,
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
    let existing = tx
        .prepare_cached("SELECT decision FROM permissions WHERE approval_id=?")?
        .query_row([id], |row| row.get::<_, String>(0))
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
    db.prepare_cached("UPDATE tool_calls SET state=?1 WHERE id=?2")?
        .execute(params![state, id])?;
    #[derive(Serialize)]
    struct IdPayload {
        id: i64,
    }
    event(db, run, kind, &IdPayload { id })?;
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
        .prepare_cached(
            "SELECT c.binding,c.state,c.outcome FROM tool_calls c JOIN batches a
        ON a.id=c.batch_id WHERE c.id=?1 AND a.run_id=?2 AND a.closed=0",
        )?
        .query_row(params![id, run_id], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })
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
    let output_digest = if encoded.len() >= 8192 {
        Some(artifact(db, encoded.as_bytes())?)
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
        outcome: &'a ToolOutcome,
        context_omitted: bool,
        artifacts: ToolRecordedArtifacts<'a>,
    }
    let audit = event(
        db,
        run,
        "tool_recorded",
        &ToolRecordedPayload {
            id,
            outcome,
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
        serde_json::to_string(&ToolOutcome::OutputOmitted)?
    } else {
        encoded
    };
    db.prepare_cached("UPDATE tool_calls SET state='recorded',outcome=?1 WHERE id=?2")?
        .execute(params![transcript, id])?;
    Ok(())
}

pub(super) fn artifact(db: &Connection, bytes: &[u8]) -> Result<String> {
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
    db.prepare_cached("UPDATE batches SET closed=1 WHERE id=?")?
        .execute([batch])?;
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

fn end(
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
        card.completed_at_ms = Some(crate::planning::now_millis());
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

pub(super) fn finish(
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

pub(super) fn recover(db: &mut Connection) -> Result<()> {
    let tx = immediate(db)?;
    recover_branch(&tx, None)?;
    tx.commit()?;
    Ok(())
}

pub(super) fn recover_branch(db: &Transaction<'_>, branch: Option<i64>) -> Result<()> {
    let active_runs = match branch {
        Some(branch_id) => {
            let mut select = db.prepare_cached(
                "SELECT id,branch_id FROM runs
                 WHERE branch_id=?1 AND status='active' ORDER BY id",
            )?;
            select
                .query_map([branch_id], |row| {
                    Ok(Run {
                        id: row.get(0)?,
                        branch: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        }
        None => {
            let mut select = db.prepare_cached(
                "SELECT id,branch_id FROM runs WHERE status='active' ORDER BY id",
            )?;
            select
                .query_map([], |row| {
                    Ok(Run {
                        id: row.get(0)?,
                        branch: row.get(1)?,
                    })
                })?
                .collect::<rusqlite::Result<Vec<_>>>()?
        }
    };
    for run in active_runs {
        let stored = match open_batch(db, run)? {
            Some((batch, _)) => calls(db, batch)?,
            None => Vec::new(),
        };
        let uncertain = stored
            .iter()
            .any(|call| matches!(call.state, CallState::Claimed | CallState::Started));
        let can_resume = stored.iter().any(|call| {
            matches!(call.state, CallState::Pending | CallState::Approved)
                || call.bound.call.name() == ASK_USER
                    && matches!(call.state, CallState::Recorded(_))
        });
        if can_resume && !uncertain {
            db.prepare_cached("UPDATE runs SET status='waiting' WHERE id=?")?
                .execute([run.id])?;
            let questions = stored.iter().any(|call| call.bound.call.name() == ASK_USER);
            event_raw(
                db,
                run,
                "run_waiting_for_resume",
                if questions {
                    r#"{"questions":true}"#
                } else {
                    r#"{"questions":false}"#
                },
            )?;
        } else {
            end(db, run, RunStatus::Interrupted, None, true)?;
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
    let (session_id, head, branch_count): (i64, Option<i64>, i64) = tx
        .prepare_cached(
            "SELECT b.session_id, b.head,
                    (SELECT COUNT(*) FROM branches b2 WHERE b2.session_id = b.session_id)
             FROM branches b WHERE b.id = ?1",
        )?
        .query_row([run.branch], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?))
        })?;
    let head_id = head.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let through_id: i64 = if branch_count == 1 {
        tx.prepare_cached(
            "SELECT id FROM events
             WHERE session_id = ?1
               AND sequence <= (SELECT sequence FROM events WHERE id = ?2)
               AND kind = 'message'
             ORDER BY sequence LIMIT 1 OFFSET ?3",
        )?
        .query_row(
            params![session_id, head_id, checkpoint.through - 1],
            |row| row.get(0),
        )?
    } else {
        tx.prepare_cached(&format!(
            "{BRANCH_TRAIL} SELECT e.id FROM trail t
             JOIN events e ON e.id = t.id
             WHERE e.kind = 'message'
             ORDER BY e.id LIMIT 1 OFFSET ?2"
        ))?
        .query_row(params![run.branch, checkpoint.through - 1], |row| {
            row.get(0)
        })?
    };
    let id = event(&tx, run, "compaction", checkpoint)?;
    tx.prepare_cached("INSERT INTO compactions VALUES (?1,?2)")?
        .execute(params![id, through_id])?;
    tx.commit()?;
    Ok(())
}

#[cfg(feature = "service")]
pub(super) fn record_run_baseline(
    db: &mut Connection,
    run_id: i64,
    path: &str,
    bytes: Option<&[u8]>,
) -> Result<()> {
    let tx = immediate(db)?;
    let digest = bytes.map(|bytes| artifact(&tx, bytes)).transpose()?;
    let existed = i64::from(digest.is_some());
    tx.prepare_cached(
        "INSERT OR IGNORE INTO run_baselines(run_id,path,existed,digest) VALUES (?1,?2,?3,?4)",
    )?
    .execute(params![run_id, path, existed, digest])?;
    tx.commit()?;
    Ok(())
}

#[cfg(feature = "service")]
pub(super) fn load_run_baselines(db: &Connection, run_id: i64) -> Result<RunBaselines> {
    let mut query = db.prepare_cached(
        "SELECT rb.path, rb.existed, a.bytes
         FROM run_baselines rb
         LEFT JOIN artifacts a ON a.digest = rb.digest
         WHERE rb.run_id = ?1
         ORDER BY rb.path",
    )?;
    let mut rows = query.query([run_id])?;
    let mut baselines = Vec::new();
    while let Some(row) = rows.next()? {
        let path: String = row.get(0)?;
        let existed: i64 = row.get(1)?;
        let bytes: Option<Vec<u8>> = if existed != 0 {
            Some(
                row.get::<_, Option<Vec<u8>>>(2)?
                    .ok_or_else(|| error("run baseline artifact is missing"))?,
            )
        } else {
            None
        };
        baselines.push((path, bytes));
    }
    Ok(baselines)
}

#[cfg(feature = "service")]
pub(super) fn record_run_summary(
    db: &mut Connection,
    run_id: i64,
    mut summary: crate::presentation::diff::RunEditSummary,
    combined_diff: &str,
) -> Result<()> {
    let tx = immediate(db)?;
    let (branch, session_id, run_status): (i64, i64, String) = tx
        .query_row(
            "SELECT r.branch_id, b.session_id, r.status
             FROM runs r JOIN branches b ON b.id = r.branch_id
             WHERE r.id = ?",
            [run_id],
            |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        )
        .optional()?
        .ok_or_else(|| error("run was not found"))?;
    let workspace: String = tx
        .query_row(
            "SELECT COALESCE(json_extract(config, '$.workspace'), '')
             FROM desktop_sessions WHERE session_id = ?",
            [session_id],
            |row| row.get(0),
        )
        .optional()?
        .unwrap_or_default();
    let digest = artifact(&tx, combined_diff.as_bytes())?;
    summary.run_id = run_id;
    summary.diff_artifact = digest.clone();
    if summary.status.is_none() {
        summary.status = Some(run_status.clone());
    }
    if summary.workspace.is_none() && !workspace.is_empty() {
        summary.workspace = Some(workspace.clone());
    }
    let event_id = event(&tx, Run { id: run_id, branch }, "run_summary", &summary)?;
    let seq: i64 = tx
        .prepare_cached("SELECT sequence FROM events WHERE id=?")?
        .query_row([event_id], |r| r.get(0))?;
    tx.prepare_cached("INSERT INTO artifact_refs VALUES (?1,'run_diff',?2)")?
        .execute(params![event_id, digest])?;
    let summary_json = serde_json::to_string(&summary)?;
    let undone = i64::from(summary.undone);
    tx.prepare_cached(
        "INSERT INTO run_checkpoints(
             run_id, session_id, branch_id, workspace, execution_status,
             summary_json, diff_artifact, undone, created_sequence
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)
         ON CONFLICT(run_id) DO UPDATE SET
             execution_status = excluded.execution_status,
             summary_json = excluded.summary_json,
             diff_artifact = excluded.diff_artifact,
             undone = excluded.undone",
    )?
    .execute(params![
        run_id,
        session_id,
        branch,
        workspace,
        summary.status.as_deref().unwrap_or(&run_status),
        summary_json,
        digest,
        undone,
        seq,
    ])?;
    tx.commit()?;
    Ok(())
}

#[cfg(feature = "service")]
fn bytes_sha256_opt(bytes: Option<&[u8]>) -> Option<String> {
    bytes.map(|b| format!("{:x}", Sha256::digest(b)))
}

#[cfg(feature = "service")]
pub(super) fn load_run_undo_plan(
    db: &Connection,
    key: &SessionKey,
    run_id: i64,
) -> Result<RunUndoPlan> {
    use crate::presentation::diff::{RunEditSummary, RunFileStatus};
    use crate::protocol::desktop::{UndoConflict, UndoTurnInfo};
    use std::collections::{BTreeMap, HashMap};

    let branch: i64 = db
        .prepare_cached(
            "SELECT b.id FROM branches b JOIN sessions s ON s.id = b.session_id
             WHERE s.name = ?1 AND b.name = ?2",
        )?
        .query_row(params![key.session, key.branch], |row| row.get(0))
        .optional()?
        .ok_or_else(|| error("session branch was not found"))?;
    let config_json: String = db
        .prepare_cached(
            "SELECT d.config FROM desktop_sessions d JOIN branches b ON b.session_id = d.session_id
             WHERE b.id = ?1",
        )?
        .query_row([branch], |row| row.get(0))
        .optional()?
        .ok_or_else(|| error("session configuration was not found"))?;
    let config: SessionConfig = serde_json::from_str(&config_json)?;

    let target: Option<(i64, i64)> = db
        .prepare_cached(
            "SELECT created_sequence, undone FROM run_checkpoints WHERE branch_id = ?1 AND run_id = ?2",
        )?
        .query_row(params![branch, run_id], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    let (target_seq, undone) = match target {
        Some(row) => row,
        None => return Err(error("no file changes were recorded for this run")),
    };
    if undone != 0 {
        return Err(error("changes from this run have already been undone"));
    }

    let mut stmt = db.prepare_cached(
        "SELECT run_id, summary_json
         FROM run_checkpoints
         WHERE branch_id = ?1 AND undone = 0 AND created_sequence >= ?2
         ORDER BY created_sequence DESC",
    )?;
    let mut rows = stmt.query(params![branch, target_seq])?;
    let mut chain: Vec<(i64, RunEditSummary)> = Vec::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let json: String = row.get(1)?;
        let summary: RunEditSummary = serde_json::from_str(&json)?;
        chain.push((id, summary));
    }
    drop(rows);
    drop(stmt);

    let chain_ids: Vec<i64> = chain.iter().map(|(cid, _)| *cid).collect();
    let mut baselines_by_run: HashMap<i64, HashMap<String, Option<Vec<u8>>>> =
        HashMap::with_capacity(chain_ids.len());
    if !chain_ids.is_empty() {
        let chain_ids_json = serde_json::to_string(&chain_ids)?;
        let mut base_stmt = db.prepare_cached(
            "SELECT rb.run_id, rb.path, rb.existed, a.bytes
             FROM run_baselines rb
             LEFT JOIN artifacts a ON a.digest = rb.digest
             WHERE rb.run_id IN (SELECT value FROM json_each(?1))",
        )?;
        let mut base_rows = base_stmt.query([&chain_ids_json])?;
        while let Some(row) = base_rows.next()? {
            let cid: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            let existed: i64 = row.get(2)?;
            let bytes: Option<Vec<u8>> = if existed != 0 {
                Some(
                    row.get::<_, Option<Vec<u8>>>(3)?
                        .ok_or_else(|| error("run baseline artifact is missing"))?,
                )
            } else {
                None
            };
            baselines_by_run.entry(cid).or_default().insert(path, bytes);
        }
    }

    struct PathTrack {
        old_path: Option<String>,
        added: usize,
        removed: usize,
        expected_current_sha256: Option<String>,
        expected_next_pre_sha256: Option<String>,
        target_baseline: Option<Vec<u8>>,
        snapshot_omitted: bool,
        touched_status: RunFileStatus,
    }

    let mut turns = Vec::with_capacity(chain.len());
    let mut reverted_run_ids = Vec::with_capacity(chain.len());
    let mut tracks: BTreeMap<String, PathTrack> = BTreeMap::new();
    let mut chain_conflicts: Vec<UndoConflict> = Vec::new();

    for (cid, summary) in chain {
        reverted_run_ids.push(cid);
        turns.push(UndoTurnInfo {
            run_id: cid,
            status: summary.status.clone(),
            file_count: summary.files.len(),
            total_added: summary.total_added,
            total_removed: summary.total_removed,
        });
        let baselines = baselines_by_run.remove(&cid).unwrap_or_default();

        for file in &summary.files {
            if file.status == RunFileStatus::Renamed
                && let Some(old_path) = &file.old_path
            {
                let old_baseline = baselines.get(old_path).cloned().unwrap_or(None);
                let old_pre_sha =
                    bytes_sha256_opt(old_baseline.as_deref()).or(file.pre_sha256.clone());
                if let Some(track) = tracks.get_mut(old_path) {
                    if track.expected_next_pre_sha256.is_some() {
                        chain_conflicts.push(UndoConflict {
                            path: old_path.clone(),
                            reason: format!(
                                "Recreated or modified externally between turn #{cid} and a subsequent turn."
                            ),
                        });
                    }
                    track.target_baseline = old_baseline;
                    track.expected_next_pre_sha256 = old_pre_sha;
                    track.snapshot_omitted |= file.snapshot_omitted;
                } else {
                    tracks.insert(
                        old_path.clone(),
                        PathTrack {
                            old_path: Some(file.path.clone()),
                            added: 0,
                            removed: 0,
                            expected_current_sha256: None,
                            expected_next_pre_sha256: old_pre_sha,
                            target_baseline: old_baseline,
                            snapshot_omitted: file.snapshot_omitted,
                            touched_status: RunFileStatus::Deleted,
                        },
                    );
                }

                let dst_baseline = baselines.get(&file.path).cloned().unwrap_or(None);
                let dst_pre_sha = bytes_sha256_opt(dst_baseline.as_deref());
                if let Some(track) = tracks.get_mut(&file.path) {
                    if track.expected_next_pre_sha256 != file.post_sha256 {
                        chain_conflicts.push(UndoConflict {
                            path: file.path.clone(),
                            reason: format!(
                                "Modified externally after turn #{cid} before a subsequent turn."
                            ),
                        });
                    }
                    track.added += file.added;
                    track.removed += file.removed;
                    track.old_path = Some(old_path.clone());
                    track.target_baseline = dst_baseline;
                    track.expected_next_pre_sha256 = dst_pre_sha;
                    track.snapshot_omitted |= file.snapshot_omitted;
                } else {
                    tracks.insert(
                        file.path.clone(),
                        PathTrack {
                            old_path: Some(old_path.clone()),
                            added: file.added,
                            removed: file.removed,
                            expected_current_sha256: file.post_sha256.clone(),
                            expected_next_pre_sha256: dst_pre_sha,
                            target_baseline: dst_baseline,
                            snapshot_omitted: file.snapshot_omitted,
                            touched_status: RunFileStatus::Renamed,
                        },
                    );
                }
                continue;
            }

            let base_opt = baselines.get(&file.path);
            let missing_backup = base_opt.is_none() && file.status != RunFileStatus::Created;
            let base_bytes = base_opt.cloned().flatten();
            let pre_sha = file
                .pre_sha256
                .clone()
                .or_else(|| bytes_sha256_opt(base_bytes.as_deref()));

            if let Some(track) = tracks.get_mut(&file.path) {
                if track.expected_next_pre_sha256 != file.post_sha256 {
                    chain_conflicts.push(UndoConflict {
                        path: file.path.clone(),
                        reason: format!(
                            "Modified externally between turn #{cid} and a subsequent turn."
                        ),
                    });
                }
                track.added += file.added;
                track.removed += file.removed;
                track.target_baseline = base_bytes;
                track.expected_next_pre_sha256 = pre_sha;
                track.snapshot_omitted |= file.snapshot_omitted || missing_backup;
            } else {
                tracks.insert(
                    file.path.clone(),
                    PathTrack {
                        old_path: None,
                        added: file.added,
                        removed: file.removed,
                        expected_current_sha256: file.post_sha256.clone(),
                        expected_next_pre_sha256: pre_sha,
                        target_baseline: base_bytes,
                        snapshot_omitted: file.snapshot_omitted || missing_backup,
                        touched_status: file.status,
                    },
                );
            }
        }
    }

    let items = tracks
        .into_iter()
        .map(|(path, track)| {
            let action = match (track.target_baseline.is_some(), track.touched_status) {
                (_, RunFileStatus::Renamed) if track.target_baseline.is_none() => "delete",
                (false, _) => "delete",
                (true, _) => "restore",
            }
            .to_owned();
            CascadeRestoreItem {
                path,
                old_path: track.old_path,
                action,
                added: track.added,
                removed: track.removed,
                expected_current_sha256: track.expected_current_sha256,
                target_baseline: track.target_baseline,
                snapshot_omitted: track.snapshot_omitted,
            }
        })
        .collect();

    Ok(RunUndoPlan {
        config,
        target_run_id: run_id,
        reverted_run_ids,
        turns,
        items,
        chain_conflicts,
    })
}

#[cfg(feature = "service")]
pub(super) fn record_runs_undone(
    db: &mut Connection,
    key: &SessionKey,
    run_ids: &[i64],
) -> Result<()> {
    let tx = immediate(db)?;
    let branch: i64 = tx
        .prepare_cached(
            "SELECT b.id FROM branches b JOIN sessions s ON s.id = b.session_id
             WHERE s.name = ?1 AND b.name = ?2",
        )?
        .query_row(params![key.session, key.branch], |row| row.get(0))
        .optional()?
        .ok_or_else(|| error("session branch was not found"))?;
    #[derive(Serialize)]
    struct RunUndonePayload {
        run_id: i64,
    }
    for &run_id in run_ids {
        let run_branch: i64 = tx
            .prepare_cached("SELECT branch_id FROM runs WHERE id=?")?
            .query_row([run_id], |row| row.get(0))
            .optional()?
            .ok_or_else(|| error("run was not found"))?;
        if run_branch != branch {
            return Err(error("run does not belong to this branch"));
        }
        tx.prepare_cached(
            "UPDATE run_checkpoints SET undone = 1 WHERE run_id = ?1 AND branch_id = ?2",
        )?
        .execute(params![run_id, branch])?;
        event(
            &tx,
            Run { id: run_id, branch },
            "run_undone",
            &RunUndonePayload { run_id },
        )?;
    }
    tx.commit()?;
    Ok(())
}

const INLINE_PLAN_EVENT_BYTES: usize = 32 * 1024;

fn branch_session_and_next_sequence(db: &Connection, branch: i64) -> Result<(i64, i64)> {
    db.prepare_cached(
        "SELECT s.id, s.next_sequence
         FROM branches b JOIN sessions s ON s.id = b.session_id
         WHERE b.id = ?1",
    )?
    .query_row([branch], |row| Ok((row.get(0)?, row.get(1)?)))
    .optional()?
    .ok_or_else(|| error("branch session was not found"))
}

fn load_task_list_tx(
    db: &Connection,
    branch: i64,
    list_id: &str,
) -> Result<crate::planning::TaskList> {
    let (run_id, created_sequence, last_sequence, phase, created_at_ms, updated_at_ms): (
        i64,
        i64,
        i64,
        Option<String>,
        i64,
        i64,
    ) = db
        .prepare_cached(
            "SELECT run_id, created_sequence, last_sequence, phase, created_at_ms, updated_at_ms
             FROM task_lists WHERE branch_id = ?1 AND id = ?2",
        )?
        .query_row(params![branch, list_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
            ))
        })
        .optional()?
        .ok_or_else(|| error("task list was not found"))?;
    let mut stmt = db.prepare_cached(
        "SELECT id, position, description, status, failure_reason, created_at_ms, updated_at_ms
         FROM task_items WHERE branch_id = ?1 AND list_id = ?2 ORDER BY position ASC",
    )?;
    let mut rows = stmt.query(params![branch, list_id])?;
    let mut tasks = Vec::new();
    while let Some(row) = rows.next()? {
        let status_str: String = row.get(3)?;
        let status = crate::planning::TaskStatus::parse(&status_str)
            .ok_or_else(|| error("invalid stored task status"))?;
        tasks.push(crate::planning::TaskItem {
            id: row.get(0)?,
            position: usize::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
            description: row.get(2)?,
            status,
            failure_reason: row.get(4)?,
            created_at_ms: row.get(5)?,
            updated_at_ms: row.get(6)?,
        });
    }
    Ok(crate::planning::TaskList {
        id: list_id.to_owned(),
        run_id,
        created_sequence,
        last_sequence,
        phase,
        created_at_ms,
        updated_at_ms,
        tasks,
    })
}

pub(super) fn apply_task_command(
    db: &mut Connection,
    run_id: i64,
    command: crate::planning::TaskCommand,
) -> Result<crate::planning::TaskList> {
    use crate::planning::{MAX_TASKS_PER_LIST, TaskCommand, TaskStatus, now_millis};

    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let (session_id, next_seq) = branch_session_and_next_sequence(&tx, run.branch)?;
    let now = now_millis();

    let list_id = match command {
        TaskCommand::Create { phase, tasks } => {
            if tasks.len() > MAX_TASKS_PER_LIST {
                return Err(error("task list exceeds maximum item count"));
            }
            let existing_count: i64 = tx
                .prepare_cached(
                    "SELECT COUNT(*) FROM task_lists WHERE branch_id = ?1 AND run_id = ?2",
                )?
                .query_row(params![run.branch, run.id], |row| row.get(0))?;
            let list_index = existing_count + 1;
            let list_id = format!("tl-{}-{list_index}", run.id);
            tx.prepare_cached(
                "INSERT INTO task_lists(id, session_id, branch_id, run_id, created_sequence, last_sequence, phase, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?7)",
            )?
            .execute(params![list_id, session_id, run.branch, run.id, next_seq, phase, now])?;
            let mut insert_item = tx.prepare_cached(
                "INSERT INTO task_items(branch_id, list_id, id, position, description, status, failure_reason, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            )?;
            for (pos, spec) in tasks.into_iter().enumerate() {
                let item_id = format!("t-{}-{list_index}-{}", run.id, pos + 1);
                insert_item.execute(params![
                    run.branch,
                    list_id,
                    item_id,
                    pos as i64,
                    spec.description,
                    spec.status.as_str(),
                    spec.failure_reason,
                    now
                ])?;
            }
            list_id
        }
        TaskCommand::Add { list_id, tasks } => {
            let list_id = resolve_target_list_id(&tx, run, list_id.as_deref(), false)?;
            let current = load_task_list_tx(&tx, run.branch, &list_id)?;
            if current.tasks.len() + tasks.len() > MAX_TASKS_PER_LIST {
                return Err(error("task list exceeds maximum item count"));
            }
            let prefix = list_id.replacen("tl-", "t-", 1);
            let mut next_num = current.tasks.len() + 1;
            let mut insert_item = tx.prepare_cached(
                "INSERT INTO task_items(branch_id, list_id, id, position, description, status, failure_reason, created_at_ms, updated_at_ms)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            )?;
            for (next_pos, spec) in (current.tasks.len()..).zip(tasks) {
                let mut item_id = format!("{prefix}-{next_num}");
                while current.tasks.iter().any(|t| t.id == item_id) {
                    next_num += 1;
                    item_id = format!("{prefix}-{next_num}");
                }
                insert_item.execute(params![
                    run.branch,
                    list_id,
                    item_id,
                    next_pos as i64,
                    spec.description,
                    spec.status.as_str(),
                    spec.failure_reason,
                    now
                ])?;
                next_num += 1;
            }
            drop(insert_item);
            tx.prepare_cached(
                "UPDATE task_lists SET last_sequence = ?1, updated_at_ms = ?2 WHERE branch_id = ?3 AND id = ?4",
            )?
            .execute(params![next_seq, now, run.branch, list_id])?;
            list_id
        }
        TaskCommand::Update { list_id, updates } => {
            let list_id = resolve_target_list_id(&tx, run, list_id.as_deref(), true)?;
            let current = load_task_list_tx(&tx, run.branch, &list_id)?;
            let mut update_item = tx.prepare_cached(
                "UPDATE task_items SET description = ?1, status = ?2, failure_reason = ?3, updated_at_ms = ?4
                 WHERE branch_id = ?5 AND list_id = ?6 AND id = ?7",
            )?;
            for patch in updates {
                let existing = current
                    .tasks
                    .iter()
                    .find(|t| t.id == patch.id)
                    .ok_or_else(|| error("task id was not found in the active task list"))?;
                let description = patch
                    .description
                    .unwrap_or_else(|| existing.description.clone());
                let status = patch.status.unwrap_or(existing.status);
                let failure_reason = if let Some(reason) = patch.failure_reason {
                    Some(reason)
                } else if status != TaskStatus::Failed {
                    None
                } else {
                    existing.failure_reason.clone()
                };
                update_item.execute(params![
                    description,
                    status.as_str(),
                    failure_reason,
                    now,
                    run.branch,
                    list_id,
                    patch.id
                ])?;
            }
            drop(update_item);
            tx.prepare_cached(
                "UPDATE task_lists SET last_sequence = ?1, updated_at_ms = ?2 WHERE branch_id = ?3 AND id = ?4",
            )?
            .execute(params![next_seq, now, run.branch, list_id])?;
            list_id
        }
        TaskCommand::Reorder { list_id, task_ids } => {
            let list_id = resolve_target_list_id(&tx, run, list_id.as_deref(), false)?;
            let current = load_task_list_tx(&tx, run.branch, &list_id)?;
            let unique: std::collections::HashSet<&str> =
                task_ids.iter().map(String::as_str).collect();
            if task_ids.len() != current.tasks.len()
                || unique.len() != task_ids.len()
                || !task_ids
                    .iter()
                    .all(|id| current.tasks.iter().any(|t| &t.id == id))
            {
                return Err(error(
                    "task_ids must contain every unique task in the target list",
                ));
            }
            let mut update_pos = tx.prepare_cached(
                "UPDATE task_items SET position = ?1, updated_at_ms = ?2
                 WHERE branch_id = ?3 AND list_id = ?4 AND id = ?5",
            )?;
            for (pos, task_id) in task_ids.into_iter().enumerate() {
                update_pos.execute(params![pos as i64, now, run.branch, list_id, task_id])?;
            }
            drop(update_pos);
            tx.prepare_cached(
                "UPDATE task_lists SET last_sequence = ?1, updated_at_ms = ?2 WHERE branch_id = ?3 AND id = ?4",
            )?
            .execute(params![next_seq, now, run.branch, list_id])?;
            list_id
        }
    };

    let list = load_task_list_tx(&tx, run.branch, &list_id)?;
    event(&tx, run, "task_list_updated", &list)?;
    tx.commit()?;
    Ok(list)
}

pub(super) fn current_run_open_tasks(
    db: &Connection,
    run_id: i64,
) -> Result<Option<crate::planning::OpenTaskSummary>> {
    use crate::planning::{OPEN_TASK_EXAMPLE_LIMIT, OpenTask, OpenTaskSummary, TaskStatus};

    let (run, status) = get_run(db, run_id)?;
    if status != "active" {
        return Ok(None);
    }

    let has_current: bool = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM task_lists WHERE branch_id = ?1 AND run_id = ?2)",
        )?
        .query_row(params![run.branch, run.id], |row| row.get(0))?;

    let (target_run, from_prior_run) = if has_current {
        (run.id, false)
    } else {
        let prior_run: Option<i64> = db
            .prepare_cached(
                "SELECT tl.run_id
                 FROM task_lists tl
                 WHERE tl.branch_id = ?1
                   AND NOT EXISTS (SELECT 1 FROM runs r WHERE r.id = tl.run_id AND r.status = 'active')
                 ORDER BY tl.created_sequence DESC
                 LIMIT 1",
            )?
            .query_row([run.branch], |row| row.get(0))
            .optional()?;
        match prior_run {
            Some(prior) => (prior, true),
            None => return Ok(Some(OpenTaskSummary::default())),
        }
    };

    let mut summary = OpenTaskSummary {
        from_prior_run,
        ..Default::default()
    };
    {
        let mut stmt = db.prepare_cached(
            "SELECT ti.status, COUNT(*)
             FROM task_lists tl
             JOIN task_items ti ON ti.branch_id = tl.branch_id AND ti.list_id = tl.id
             WHERE tl.branch_id = ?1 AND tl.run_id = ?2 AND ti.status IN ('pending', 'in_progress')
             GROUP BY ti.status",
        )?;
        let rows = stmt.query_map(params![run.branch, target_run], |row| {
            Ok((row.get::<_, String>(0)?, row.get::<_, i64>(1)?))
        })?;
        for row in rows {
            let (status_str, count) = row?;
            let count = usize::try_from(count).unwrap_or(usize::MAX);
            match TaskStatus::parse(&status_str) {
                Some(TaskStatus::Pending) => summary.pending = count,
                Some(TaskStatus::InProgress) => summary.in_progress = count,
                _ => return Err(error("unexpected open task status in SQLite store")),
            }
        }
    }

    if summary.total() > 0 {
        let mut stmt = db.prepare_cached(
            "SELECT ti.id, ti.status, ti.description, tl.id
             FROM task_lists tl
             JOIN task_items ti ON ti.branch_id = tl.branch_id AND ti.list_id = tl.id
             WHERE tl.branch_id = ?1 AND tl.run_id = ?2 AND ti.status IN ('pending', 'in_progress')
             ORDER BY tl.created_sequence ASC, ti.position ASC
             LIMIT ?3",
        )?;
        let rows = stmt.query_map(
            params![run.branch, target_run, OPEN_TASK_EXAMPLE_LIMIT as i64],
            |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, String>(1)?,
                    row.get::<_, String>(2)?,
                    row.get::<_, String>(3)?,
                ))
            },
        )?;
        for row in rows {
            let (id, status_str, description, list_id) = row?;
            let status = TaskStatus::parse(&status_str)
                .ok_or_else(|| error("invalid task status in SQLite store"))?;
            if summary.list_id.is_none() {
                summary.list_id = Some(list_id);
            }
            summary.examples.push(OpenTask {
                id,
                status,
                description,
            });
        }
    } else {
        summary.from_prior_run = false;
    }

    Ok(Some(summary))
}

pub(super) fn current_run_has_task_list(db: &Connection, run_id: i64) -> Result<Option<bool>> {
    let (run, status) = get_run(db, run_id)?;
    if status != "active" {
        return Ok(None);
    }
    let has: bool = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM task_lists WHERE branch_id = ?1 AND run_id = ?2)",
        )?
        .query_row(params![run.branch, run.id], |row| row.get(0))?;
    Ok(Some(has))
}

pub(super) fn current_run_has_plan(db: &Connection, run_id: i64) -> Result<Option<bool>> {
    let (run, status) = get_run(db, run_id)?;
    if status != "active" {
        return Ok(None);
    }
    let has: bool = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM implementation_plans WHERE branch_id = ?1 AND run_id = ?2)",
        )?
        .query_row(params![run.branch, run.id], |row| row.get(0))?;
    Ok(Some(has))
}

fn resolve_target_list_id(
    db: &Connection,
    run: Run,
    list_id: Option<&str>,
    allow_prior_fallback: bool,
) -> Result<String> {
    match list_id {
        Some(id) => {
            let owner: Option<i64> = db
                .prepare_cached("SELECT run_id FROM task_lists WHERE branch_id = ?1 AND id = ?2")?
                .query_row(params![run.branch, id], |row| row.get(0))
                .optional()?;
            match owner {
                Some(owner_run) if owner_run == run.id => Ok(id.to_owned()),
                // An earlier turn's list is a historical record the model may still need to
                // correct. It stays protected only while its own run is still the active one.
                Some(owner_run) if !owning_run_is_active(db, owner_run)? => Ok(id.to_owned()),
                Some(_) => Err(error(
                    "task list belongs to another turn and cannot be modified",
                )),
                None => Err(error("task list was not found")),
            }
        }
        None => {
            let current = db
                .prepare_cached(
                    "SELECT id FROM task_lists WHERE branch_id = ?1 AND run_id = ?2
                     ORDER BY created_sequence DESC LIMIT 1",
                )?
                .query_row(params![run.branch, run.id], |row| row.get(0))
                .optional()?;
            let found = match current {
                Some(id) => Some(id),
                None if allow_prior_fallback => db
                    .prepare_cached(
                        "SELECT tl.id FROM task_lists tl
                         WHERE tl.branch_id = ?1
                           AND NOT EXISTS (
                               SELECT 1 FROM runs r WHERE r.id = tl.run_id AND r.status = 'active'
                           )
                         ORDER BY tl.created_sequence DESC LIMIT 1",
                    )?
                    .query_row([run.branch], |row| row.get(0))
                    .optional()?,
                None => None,
            };
            found.ok_or_else(|| error("no active task list exists in this turn; create one first"))
        }
    }
}

fn owning_run_is_active(db: &Connection, run_id: i64) -> Result<bool> {
    let status: Option<String> = db
        .prepare_cached("SELECT status FROM runs WHERE id = ?1")?
        .query_row([run_id], |row| row.get(0))
        .optional()?;
    Ok(status.as_deref() == Some("active"))
}

pub(super) fn apply_plan_command(
    db: &mut Connection,
    run_id: i64,
    command: crate::planning::PlanCommand,
) -> Result<crate::planning::ImplementationPlan> {
    use crate::planning::{ImplementationPlan, PlanStatus, now_millis};

    let tx = immediate(db)?;
    let run = active(&tx, run_id)?;
    let (session_id, _) = branch_session_and_next_sequence(&tx, run.branch)?;
    let now = now_millis();

    let mut prior_stmt = tx.prepare_cached(
        "SELECT id, run_id, created_sequence, title, content_artifact, feedback, created_at_ms
         FROM implementation_plans
         WHERE branch_id = ?1 AND status IN ('drafting','awaiting_approval')
         ORDER BY created_sequence ASC",
    )?;
    type PriorPlanRow = (String, i64, i64, String, String, Option<String>, i64);
    let prior_rows: Vec<PriorPlanRow> = prior_stmt
        .query_map([run.branch], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(prior_stmt);

    for (old_id, old_run_id, created_seq, old_title, old_digest, feedback, created_at) in prior_rows
    {
        let (_, seq) = branch_session_and_next_sequence(&tx, run.branch)?;
        tx.prepare_cached(
            "UPDATE implementation_plans SET status = 'revised', last_sequence = ?1, updated_at_ms = ?2
             WHERE branch_id = ?3 AND id = ?4",
        )?
        .execute(params![seq, now, run.branch, old_id])?;
        let revised = ImplementationPlan {
            id: old_id,
            run_id: old_run_id,
            created_sequence: created_seq,
            last_sequence: seq,
            title: old_title,
            content: String::new(),
            content_artifact: Some(old_digest),
            status: PlanStatus::Revised,
            feedback,
            created_at_ms: created_at,
            updated_at_ms: now,
        };
        event(&tx, run, "plan_updated", &revised)?;
    }

    let (_, seq) = branch_session_and_next_sequence(&tx, run.branch)?;
    let digest = artifact(&tx, command.content.as_bytes())?;
    let plan_id = format!("plan-{}-{seq}", run.id);
    tx.prepare_cached(
        "INSERT INTO implementation_plans(
             id, session_id, branch_id, run_id, created_sequence, last_sequence,
             title, content_artifact, status, feedback, created_at_ms, updated_at_ms
         ) VALUES (?1, ?2, ?3, ?4, ?5, ?5, ?6, ?7, ?8, NULL, ?9, ?9)",
    )?
    .execute(params![
        plan_id,
        session_id,
        run.branch,
        run.id,
        seq,
        command.title,
        digest,
        command.status.as_str(),
        now
    ])?;

    let inline_content = if command.content.len() <= INLINE_PLAN_EVENT_BYTES {
        command.content.clone()
    } else {
        String::new()
    };
    let event_plan = ImplementationPlan {
        id: plan_id.clone(),
        run_id: run.id,
        created_sequence: seq,
        last_sequence: seq,
        title: command.title.clone(),
        content: inline_content,
        content_artifact: Some(digest.clone()),
        status: command.status,
        feedback: None,
        created_at_ms: now,
        updated_at_ms: now,
    };
    let event_id = event(&tx, run, "plan_updated", &event_plan)?;
    tx.prepare_cached("INSERT INTO artifact_refs VALUES (?1,'plan_markdown',?2)")?
        .execute(params![event_id, digest])?;
    tx.commit()?;

    Ok(ImplementationPlan {
        content: command.content,
        ..event_plan
    })
}

fn reconcile_planning_on_end(
    db: &Connection,
    run: Run,
    status: RunStatus,
    reconcile_in_progress: bool,
) -> Result<()> {
    use crate::planning::{ImplementationPlan, PlanStatus, TaskStatus, now_millis};

    let now = now_millis();
    let list_ids: Vec<String> = if status == RunStatus::Completed && !reconcile_in_progress {
        Vec::new()
    } else {
        let mut stmt = db.prepare_cached(
            "SELECT DISTINCT tl.id
             FROM task_lists tl
             JOIN task_items ti ON ti.branch_id = tl.branch_id AND ti.list_id = tl.id
             WHERE tl.branch_id = ?1 AND tl.run_id = ?2 AND ti.status = 'in_progress'
             ORDER BY tl.created_sequence ASC",
        )?;
        stmt.query_map(params![run.branch, run.id], |row| row.get(0))?
            .collect::<rusqlite::Result<Vec<_>>>()?
    };

    for list_id in list_ids {
        let (_, seq) = branch_session_and_next_sequence(db, run.branch)?;
        let (next_status, reason) = match status {
            // A run that reached a final answer closes out its own declared steps
            // instead of rewinding them to `pending`, which renders as "not started".
            RunStatus::Completed => (TaskStatus::Completed, None),
            RunStatus::Cancelled => (TaskStatus::Failed, Some("Execution cancelled")),
            RunStatus::Interrupted => (TaskStatus::Failed, Some("Execution interrupted")),
            RunStatus::Failed => (TaskStatus::Failed, Some("Execution failed")),
            RunStatus::Truncated => (TaskStatus::Failed, Some("Response truncated")),
            RunStatus::LimitReached => (TaskStatus::Failed, Some("Run limit reached")),
        };
        db.prepare_cached(
            "UPDATE task_items SET status = ?1, failure_reason = ?2, updated_at_ms = ?3
             WHERE branch_id = ?4 AND list_id = ?5 AND status = 'in_progress'",
        )?
        .execute(params![
            next_status.as_str(),
            reason,
            now,
            run.branch,
            list_id
        ])?;
        db.prepare_cached(
            "UPDATE task_lists SET last_sequence = ?1, updated_at_ms = ?2
             WHERE branch_id = ?3 AND id = ?4",
        )?
        .execute(params![seq, now, run.branch, list_id])?;
        let list = load_task_list_tx(db, run.branch, &list_id)?;
        event(db, run, "task_list_updated", &list)?;
    }

    let drafting_plans: Vec<(String, i64, String, String, i64)> = {
        let mut stmt = db.prepare_cached(
            "SELECT id, created_sequence, title, content_artifact, created_at_ms
             FROM implementation_plans
             WHERE branch_id = ?1 AND run_id = ?2 AND status = 'drafting'
             ORDER BY created_sequence ASC",
        )?;
        stmt.query_map(params![run.branch, run.id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
            ))
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?
    };
    for (plan_id, created_seq, title, digest, created_at) in drafting_plans {
        let (_, seq) = branch_session_and_next_sequence(db, run.branch)?;
        let reason = "Drafting interrupted".to_owned();
        db.prepare_cached(
            "UPDATE implementation_plans SET status = 'rejected', feedback = ?1, last_sequence = ?2, updated_at_ms = ?3
             WHERE branch_id = ?4 AND id = ?5",
        )?
        .execute(params![reason, seq, now, run.branch, plan_id])?;
        let plan = ImplementationPlan {
            id: plan_id,
            run_id: run.id,
            created_sequence: created_seq,
            last_sequence: seq,
            title,
            content: String::new(),
            content_artifact: Some(digest),
            status: PlanStatus::Rejected,
            feedback: Some(reason),
            created_at_ms: created_at,
            updated_at_ms: now,
        };
        event(db, run, "plan_updated", &plan)?;
    }
    Ok(())
}

#[cfg(feature = "service")]
pub(super) fn resolve_plan(
    db: &mut Connection,
    key: &SessionKey,
    plan_id: &str,
    action: &crate::planning::PlanAction,
) -> Result<crate::planning::ImplementationPlan> {
    use crate::planning::{ImplementationPlan, PlanAction, PlanStatus, now_millis};

    let tx = immediate(db)?;
    let branch: i64 = tx
        .prepare_cached(
            "SELECT b.id FROM branches b JOIN sessions s ON s.id = b.session_id
             WHERE s.name = ?1 AND b.name = ?2",
        )?
        .query_row(params![key.session, key.branch], |row| row.get(0))
        .optional()?
        .ok_or_else(|| error("session branch was not found"))?;
    type ApprovalPlanRow = (i64, i64, String, String, String, Option<String>, i64);
    let row: Option<ApprovalPlanRow> = tx
        .prepare_cached(
            "SELECT run_id, created_sequence, title, content_artifact, status, feedback, created_at_ms
             FROM implementation_plans WHERE branch_id = ?1 AND id = ?2",
        )?
        .query_row(params![branch, plan_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
            ))
        })
        .optional()?;
    let (plan_run_id, created_seq, title, digest, status_str, _old_feedback, created_at) =
        row.ok_or_else(|| error("implementation plan was not found"))?;
    if status_str != PlanStatus::AwaitingApproval.as_str() {
        return Err(error(
            "this implementation plan is no longer awaiting approval",
        ));
    }

    // Ensure the event references a run whose branch_id matches `branch` (important for forked branches).
    let local_run_id: i64 = tx
        .prepare_cached("SELECT id FROM runs WHERE branch_id = ?1 ORDER BY id DESC LIMIT 1")?
        .query_row([branch], |row| row.get(0))
        .optional()?
        .unwrap_or_else(|| {
            tx.query_row(
                "INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{}','completed') RETURNING id",
                [branch],
                |row| row.get(0),
            )
            .expect("synthetic completed run for forked plan resolution")
        });

    let (_, seq) = branch_session_and_next_sequence(&tx, branch)?;
    let now = now_millis();
    let (next_status, feedback) = match action {
        PlanAction::Approve => (PlanStatus::ProceededWith, None),
        PlanAction::Reject { reason } => (
            PlanStatus::Rejected,
            reason
                .as_deref()
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(str::to_owned),
        ),
        PlanAction::RequestRevision { feedback } => {
            let trimmed = feedback.trim();
            if trimmed.is_empty() {
                return Err(error("enter revision feedback"));
            }
            (PlanStatus::Revised, Some(trimmed.to_owned()))
        }
    };

    tx.prepare_cached(
        "UPDATE implementation_plans SET status = ?1, feedback = ?2, last_sequence = ?3, updated_at_ms = ?4
         WHERE branch_id = ?5 AND id = ?6",
    )?
    .execute(params![
        next_status.as_str(),
        feedback,
        seq,
        now,
        branch,
        plan_id
    ])?;

    let plan = ImplementationPlan {
        id: plan_id.to_owned(),
        run_id: plan_run_id,
        created_sequence: created_seq,
        last_sequence: seq,
        title,
        content: String::new(),
        content_artifact: Some(digest),
        status: next_status,
        feedback,
        created_at_ms: created_at,
        updated_at_ms: now,
    };
    event(
        &tx,
        Run {
            id: local_run_id,
            branch,
        },
        "plan_updated",
        &plan,
    )?;
    tx.commit()?;
    Ok(plan)
}

#[cfg(feature = "service")]
pub(super) fn load_plan(
    db: &Connection,
    key: &SessionKey,
    plan_id: &str,
) -> Result<crate::planning::ImplementationPlan> {
    use crate::planning::{ImplementationPlan, PlanStatus};

    type StoredPlanRow = (
        i64,
        i64,
        i64,
        String,
        String,
        String,
        Option<String>,
        i64,
        i64,
        Vec<u8>,
    );
    let row: Option<StoredPlanRow> = db
        .prepare_cached(
            "SELECT p.run_id, p.created_sequence, p.last_sequence, p.title, p.content_artifact,
                    p.status, p.feedback, p.created_at_ms, p.updated_at_ms, a.bytes
             FROM implementation_plans p
             JOIN branches b ON b.id = p.branch_id
             JOIN sessions s ON s.id = b.session_id
             JOIN artifacts a ON a.digest = p.content_artifact
             WHERE s.name = ?1 AND b.name = ?2 AND p.id = ?3",
        )?
        .query_row(params![key.session, key.branch, plan_id], |row| {
            Ok((
                row.get(0)?,
                row.get(1)?,
                row.get(2)?,
                row.get(3)?,
                row.get(4)?,
                row.get(5)?,
                row.get(6)?,
                row.get(7)?,
                row.get(8)?,
                row.get(9)?,
            ))
        })
        .optional()?;
    let (
        run_id,
        created_sequence,
        last_sequence,
        title,
        digest,
        status_str,
        feedback,
        created_at_ms,
        updated_at_ms,
        bytes,
    ) = row.ok_or_else(|| error("implementation plan was not found"))?;
    let status = PlanStatus::parse(&status_str).ok_or_else(|| error("invalid plan status"))?;
    Ok(ImplementationPlan {
        id: plan_id.to_owned(),
        run_id,
        created_sequence,
        last_sequence,
        title,
        content: String::from_utf8_lossy(&bytes).into_owned(),
        content_artifact: Some(digest),
        status,
        feedback,
        created_at_ms,
        updated_at_ms,
    })
}

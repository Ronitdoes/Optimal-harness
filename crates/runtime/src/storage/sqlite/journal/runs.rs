use super::*;

pub(in crate::storage::sqlite) fn model_attempt(
    db: &mut Connection,
    id: i64,
    attempt: &ModelAttempt,
) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    event(&tx, run, "model_attempt", attempt)?;
    tx.commit()?;
    Ok(())
}

pub(in crate::storage::sqlite) fn record_tool_correction(
    db: &mut Connection,
    id: i64,
    correction: ToolCorrection,
) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    correction_event(&tx, run, &correction)?;
    tx.commit()?;
    Ok(())
}

pub(in crate::storage::sqlite) fn record_rejected_proposal(
    db: &mut Connection,
    id: i64,
    proposal: RejectedProposal,
) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let prior_batch_id: Option<i64> = tx.query_row(
        "SELECT MAX(id) FROM batches WHERE run_id=? AND closed=1",
        [id],
        |row| row.get(0),
    )?;
    let mut payload = serde_json::to_value(&proposal)?;
    payload["prior_batch_id"] = json!(prior_batch_id);
    let previous: Option<(i64, String)> = tx
        .query_row(
            "SELECT b.id,json_group_array(c.id ORDER BY c.position)
         FROM batches b JOIN tool_calls c ON c.batch_id=b.id
         WHERE b.run_id=? AND b.closed=1 AND c.state='recorded'
           AND json_extract(c.outcome,'$.status') NOT IN ('skipped','denied')
         GROUP BY b.id ORDER BY b.id DESC LIMIT 1",
            [id],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?;
    payload["prior_executed_batch_id"] = json!(previous.as_ref().map(|row| row.0));
    payload["prior_result_ids"] = match previous {
        Some((_, ids)) => serde_json::from_str(&ids)?,
        None => json!([]),
    };
    event(&tx, run, "tool_proposal_rejected", &payload)?;
    for correction in &proposal.corrections {
        correction_event(&tx, run, correction)?;
    }
    tx.commit()?;
    Ok(())
}

fn correction_event(tx: &Transaction<'_>, run: Run, correction: &ToolCorrection) -> Result<()> {
    let name = if correction.kind == CorrectionKind::Parse {
        "tool_parse_correction"
    } else {
        "tool_correction"
    };
    event(tx, run, name, correction)?;
    Ok(())
}

pub(in crate::storage::sqlite) fn tool_dispatch(
    db: &mut Connection,
    id: i64,
    dispatch: &ToolDispatch,
) -> Result<()> {
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    event(&tx, run, "tool_dispatch", dispatch)?;
    tx.commit()?;
    Ok(())
}

pub(in crate::storage::sqlite) fn record_premature_stop_gate(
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

pub(super) fn messages(db: &Connection, run: Run, messages: &[Message]) -> Result<()> {
    let mut events = EventBatch::open(db, run)?;
    messages_in_batch(db, &mut events, messages)?;
    events.finish(db)
}

pub(super) fn messages_in_batch(
    db: &Connection,
    events: &mut EventBatch,
    messages: &[Message],
) -> Result<()> {
    for message in messages {
        let id = events.push(db, "message", message)?;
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

pub(in crate::storage::sqlite) const BRANCH_TRAIL: &str = "WITH RECURSIVE trail(id,parent_id) AS (
    SELECT e.id,e.parent_id FROM events e
        JOIN branches b ON b.head=e.id WHERE b.id=?1
    UNION ALL
    SELECT e.id,e.parent_id FROM events e JOIN trail t ON e.id=t.parent_id
)";

#[derive(Default)]
pub(in crate::storage::sqlite) struct Projection {
    pub(in crate::storage::sqlite) history: Vec<Message>,
    pub(in crate::storage::sqlite) checkpoints: Vec<Checkpoint>,
    pub(in crate::storage::sqlite) task_start: Option<usize>,
}

pub(in crate::storage::sqlite) fn load_branch(db: &Connection, branch: i64) -> Result<Projection> {
    let (session_id, head, branch_count, rewound): (i64, Option<i64>, i64, i64) = db
        .prepare_cached(
            "SELECT b.session_id, b.head,
                    (SELECT COUNT(*) FROM branches b2 WHERE b2.session_id = b.session_id),
                    b.rewound
             FROM branches b WHERE b.id = ?1",
        )?
        .query_row([branch], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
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
                projection.checkpoints.push(saved);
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
    if branch_count == 1 && rewound == 0 {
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

pub(in crate::storage::sqlite) fn replay<T: serde::de::DeserializeOwned>(
    db: &Connection,
    session: &str,
    after: i64,
) -> Result<Vec<Event<T>>> {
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
            payload: serde_json::from_str(
                row.get_ref(5)?
                    .as_str()
                    .map_err(|_| error("invalid event payload"))?,
            )?,
        });
    }
    Ok(events)
}

type Beginning = (i64, Option<ToolBatch>, Projection);

pub(in crate::storage::sqlite) fn begin(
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
        .prepare_cached("INSERT INTO runs(branch_id,spec,status) VALUES (?1,?2,'active')")?
        .insert(params![branch, serde_json::to_string(&spec)?])?;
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

pub(in crate::storage::sqlite) fn begin_with_prompt(
    db: &mut Connection,
    branch: i64,
    spec: RunSpec,
    plan_id: Option<&str>,
    prompt: Message,
) -> Result<Beginning> {
    let tx = immediate(db)?;
    let previous = tx
        .prepare_cached(
            "SELECT id,status FROM runs WHERE branch_id=?
        ORDER BY id DESC LIMIT 1",
        )?
        .query_row([branch], |row| {
            Ok((row.get::<_, i64>(0)?, row.get::<_, String>(1)?))
        })
        .optional()?;
    if let Some((id, state)) = previous {
        if state == "active" {
            return Err(error("this branch already has an active run"));
        }
        if state == "waiting" {
            let run = Run { id, branch };
            end(&tx, run, RunStatus::Cancelled, None, true)?;
        }
    }
    let id = tx
        .prepare_cached("INSERT INTO runs(branch_id,spec,status) VALUES (?1,?2,'active')")?
        .insert(params![branch, serde_json::to_string(&spec)?])?;
    if let Some(plan_id) = plan_id {
        tx.prepare_cached("INSERT OR REPLACE INTO run_plans(run_id, plan_id) VALUES (?1, ?2)")?
            .execute(params![id, plan_id])?;
    }
    let mut projection = load_branch(&tx, branch)?;
    projection.task_start = Some(projection.history.len());
    let run = Run { id, branch };
    #[derive(Serialize)]
    struct RunStartedPayload<'a> {
        #[serde(flatten)]
        spec: &'a RunSpec,
        task_start: Option<usize>,
    }
    let mut events = EventBatch::open(&tx, run)?;
    events.push(
        &tx,
        "run_started",
        &RunStartedPayload {
            spec: &spec,
            task_start: projection.task_start,
        },
    )?;
    messages_in_batch(&tx, &mut events, std::slice::from_ref(&prompt))?;
    events.finish(&tx)?;
    projection.history.push(prompt);
    tx.commit()?;
    Ok((id, None, projection))
}

pub(in crate::storage::sqlite) fn append(
    db: &mut Connection,
    id: i64,
    batch: &[Message],
) -> Result<()> {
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

use super::*;

pub(in crate::storage::sqlite) fn apply_plan_command(
    db: &mut Connection,
    run_id: i64,
    command: optimal_core::planning::PlanCommand,
) -> Result<optimal_core::planning::ImplementationPlan> {
    use optimal_core::planning::{ImplementationPlan, PlanStatus, now_millis};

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

pub(super) fn reconcile_planning_on_end(
    db: &Connection,
    run: Run,
    status: RunStatus,
    reconcile_in_progress: bool,
) -> Result<()> {
    use optimal_core::planning::{ImplementationPlan, PlanStatus, TaskStatus, now_millis};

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
pub(in crate::storage::sqlite) fn resolve_plan(
    db: &mut Connection,
    key: &SessionKey,
    plan_id: &str,
    action: &optimal_core::planning::PlanAction,
) -> Result<optimal_core::planning::ImplementationPlan> {
    use optimal_core::planning::{ImplementationPlan, PlanAction, PlanStatus, now_millis};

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
pub(in crate::storage::sqlite) fn load_plan(
    db: &Connection,
    key: &SessionKey,
    plan_id: &str,
) -> Result<optimal_core::planning::ImplementationPlan> {
    use optimal_core::planning::{ImplementationPlan, PlanStatus};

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

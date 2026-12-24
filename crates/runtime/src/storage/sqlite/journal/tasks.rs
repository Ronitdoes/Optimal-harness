use super::*;

pub(super) const INLINE_PLAN_EVENT_BYTES: usize = 32 * 1024;

pub(super) fn branch_session_and_next_sequence(db: &Connection, branch: i64) -> Result<(i64, i64)> {
    db.prepare_cached(
        "SELECT s.id, s.next_sequence
         FROM branches b JOIN sessions s ON s.id = b.session_id
         WHERE b.id = ?1",
    )?
    .query_row([branch], |row| Ok((row.get(0)?, row.get(1)?)))
    .optional()?
    .ok_or_else(|| error("branch session was not found"))
}

pub(super) fn load_task_list_tx(
    db: &Connection,
    branch: i64,
    list_id: &str,
) -> Result<optimal_core::planning::TaskList> {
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
        let status = optimal_core::planning::TaskStatus::parse(&status_str)
            .ok_or_else(|| error("invalid stored task status"))?;
        tasks.push(optimal_core::planning::TaskItem {
            id: row.get(0)?,
            position: usize::try_from(row.get::<_, i64>(1)?).unwrap_or(0),
            description: row.get(2)?,
            status,
            failure_reason: row.get(4)?,
            created_at_ms: row.get(5)?,
            updated_at_ms: row.get(6)?,
        });
    }
    Ok(optimal_core::planning::TaskList {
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

pub(in crate::storage::sqlite) fn apply_task_command(
    db: &mut Connection,
    run_id: i64,
    command: optimal_core::planning::TaskCommand,
) -> Result<optimal_core::planning::TaskList> {
    use optimal_core::planning::{MAX_TASKS_PER_LIST, TaskCommand, TaskStatus, now_millis};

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
            let list_id = resolve_target_list_id(&tx, run, list_id.as_deref(), true)?;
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
                let existing =
                    current
                        .tasks
                        .iter()
                        .find(|t| t.id == patch.id)
                        .ok_or_else(|| {
                            error(&format!(
                                "task id `{}` was not found in the active task list",
                                patch.id
                            ))
                        })?;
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
            let list_id = resolve_target_list_id(&tx, run, list_id.as_deref(), true)?;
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

pub(in crate::storage::sqlite) fn current_run_open_tasks(
    db: &Connection,
    run_id: i64,
) -> Result<Option<optimal_core::planning::OpenTaskSummary>> {
    use optimal_core::planning::{OPEN_TASK_EXAMPLE_LIMIT, OpenTask, OpenTaskSummary, TaskStatus};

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

pub(in crate::storage::sqlite) fn current_run_has_task_list(
    db: &Connection,
    run_id: i64,
) -> Result<Option<bool>> {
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

pub(in crate::storage::sqlite) fn current_run_has_plan(
    db: &Connection,
    run_id: i64,
) -> Result<Option<bool>> {
    let (run, status) = get_run(db, run_id)?;
    if status != "active" {
        return Ok(None);
    }
    let has: bool = db
        .prepare_cached(
            "SELECT EXISTS(SELECT 1 FROM implementation_plans WHERE branch_id = ?1 AND run_id = ?2 AND status='awaiting_approval')",
        )?
        .query_row(params![run.branch, run.id], |row| row.get(0))?;
    Ok(Some(has))
}

pub(super) fn resolve_target_list_id(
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

pub(super) fn owning_run_is_active(db: &Connection, run_id: i64) -> Result<bool> {
    let status: Option<String> = db
        .prepare_cached("SELECT status FROM runs WHERE id = ?1")?
        .query_row([run_id], |row| row.get(0))
        .optional()?;
    Ok(status.as_deref() == Some("active"))
}

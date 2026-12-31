use super::*;

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn interrupt_restored_runs(tx: &Transaction<'_>) -> Result<()> {
    let mut query = tx.prepare(
        "SELECT id,branch_id FROM runs WHERE status IN ('active','waiting') ORDER BY id",
    )?;
    let runs = query
        .query_map([], |row| {
            Ok(Run {
                id: row.get(0)?,
                branch: row.get(1)?,
            })
        })?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    for run in runs {
        end(tx, run, RunStatus::Interrupted, None, true)?;
    }
    Ok(())
}

pub(in crate::storage::sqlite) fn recover(db: &mut Connection) -> Result<()> {
    let has_active: bool = db
        .prepare_cached("SELECT EXISTS(SELECT 1 FROM runs WHERE status='active')")?
        .query_row([], |row| row.get(0))?;
    if !has_active {
        return Ok(());
    }
    let tx = immediate(db)?;
    recover_branch(&tx, None)?;
    tx.commit()?;
    Ok(())
}

pub(in crate::storage::sqlite) fn recover_branch(
    db: &Transaction<'_>,
    branch: Option<i64>,
) -> Result<()> {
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
        let child = db
            .prepare_cached("SELECT 1 FROM subagents WHERE branch_id=?")?
            .exists([run.branch])?;
        let desktop_only = stored
            .iter()
            .any(|entry| entry.bound.call.requires_desktop_approval());
        if can_resume && !uncertain && !child && !desktop_only {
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

pub(in crate::storage::sqlite) fn checkpoint(
    db: &mut Connection,
    id: i64,
    checkpoint: &Checkpoint,
) -> Result<()> {
    if checkpoint.through == 0 || checkpoint.summary.len() > 64 * 1024 {
        return Err(error("invalid compaction checkpoint"));
    }
    let tx = immediate(db)?;
    let run = active(&tx, id)?;
    let (session_id, head, branch_count, rewound): (i64, Option<i64>, i64, i64) = tx
        .prepare_cached(
            "SELECT b.session_id, b.head,
                    (SELECT COUNT(*) FROM branches b2 WHERE b2.session_id = b.session_id),
                    b.rewound
             FROM branches b WHERE b.id = ?1",
        )?
        .query_row([run.branch], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    let head_id = head.ok_or(rusqlite::Error::QueryReturnedNoRows)?;
    let through_id: i64 = if branch_count == 1 && rewound == 0 {
        tx.prepare_cached(
            "SELECT id FROM events
             WHERE session_id = ?1
               AND sequence <= (SELECT sequence FROM events WHERE id = ?2)
               AND kind = 'message'
             ORDER BY sequence LIMIT 1 OFFSET ?3",
        )?
        .query_row(
            params![session_id, head_id, (checkpoint.through - 1) as i64],
            |row| row.get(0),
        )?
    } else {
        tx.prepare_cached(&format!(
            "{BRANCH_TRAIL} SELECT e.id FROM trail t
             JOIN events e ON e.id = t.id
             WHERE e.kind = 'message'
             ORDER BY e.id LIMIT 1 OFFSET ?2"
        ))?
        .query_row(
            params![run.branch, (checkpoint.through - 1) as i64],
            |row| row.get(0),
        )?
    };
    let id = event(&tx, run, "compaction", checkpoint)?;
    tx.prepare_cached("INSERT INTO compactions VALUES (?1,?2)")?
        .execute(params![id, through_id])?;
    tx.commit()?;
    Ok(())
}

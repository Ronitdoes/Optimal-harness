use super::*;

#[cfg(all(unix, feature = "workspace", feature = "service"))]
pub(in crate::storage::sqlite) fn unix_edits(
    db: &mut Connection,
    run_id: i64,
    edits: Vec<optimal_workspace::EditRecord>,
    terminal: bool,
) -> Result<Vec<optimal_workspace::EditRecord>> {
    let tx = immediate(db)?;
    for edit in edits {
        let prior: Option<(String, Option<Vec<u8>>)> = tx
            .prepare_cached(
                "SELECT unix_root,unix_after FROM run_baselines WHERE run_id=?1 AND path=?2",
            )?
            .query_row(params![run_id, edit.path], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        if let Some((root, after)) = prior {
            let conflict = root != edit.root || after != edit.before;
            tx.execute("UPDATE run_baselines SET unix_after=?3,unix_conflict=unix_conflict OR ?4 WHERE run_id=?1 AND path=?2",
                params![run_id,edit.path,edit.after,conflict])?;
        } else {
            let digest = edit
                .before
                .as_deref()
                .map(|bytes| artifact(&tx, bytes))
                .transpose()?;
            tx.execute("INSERT INTO run_baselines(run_id,path,existed,digest,unix_root,unix_mode,unix_after)
                VALUES (?1,?2,?3,?4,?5,?6,?7)", params![run_id,edit.path,digest.is_some(),digest,edit.root,edit.mode,edit.after])?;
        }
    }
    let mut result = Vec::new();
    if terminal {
        let mut statement = tx.prepare_cached(
            "SELECT path,unix_root,unix_mode,existed,a.bytes,unix_after
             FROM run_baselines rb LEFT JOIN artifacts a ON rb.digest=a.digest
             WHERE run_id=?1 AND unix_root IS NOT NULL ORDER BY path",
        )?;
        let mut rows = statement.query([run_id])?;
        while let Some(row) = rows.next()? {
            result.push(optimal_workspace::EditRecord {
                path: row.get(0)?,
                root: row.get(1)?,
                mode: row.get(2)?,
                before: if row.get::<_, bool>(3)? {
                    Some(row.get(4)?)
                } else {
                    None
                },
                after: row.get(5)?,
            });
        }
    }
    tx.commit()?;
    Ok(result)
}

#[cfg(all(any(windows, test), feature = "service"))]
pub(in crate::storage::sqlite) fn record_run_baseline(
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

#[cfg(all(windows, feature = "service"))]
pub(in crate::storage::sqlite) fn record_run_baselines_batch(
    db: &mut Connection,
    run_id: i64,
    entries: &[(String, Option<Vec<u8>>)],
) -> Result<()> {
    if entries.is_empty() {
        return Ok(());
    }
    let tx = immediate(db)?;
    for (path, bytes) in entries {
        let digest = bytes
            .as_deref()
            .map(|bytes| artifact(&tx, bytes))
            .transpose()?;
        let existed = i64::from(digest.is_some());
        tx.prepare_cached(
            "INSERT OR IGNORE INTO run_baselines(run_id,path,existed,digest) VALUES (?1,?2,?3,?4)",
        )?
        .execute(params![run_id, path, existed, digest])?;
    }
    tx.commit()?;
    Ok(())
}

#[cfg(all(windows, feature = "service"))]
pub(in crate::storage::sqlite) fn load_run_baselines(
    db: &Connection,
    run_id: i64,
) -> Result<RunBaselines> {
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
pub(in crate::storage::sqlite) fn record_run_summary(
    db: &mut Connection,
    run_id: i64,
    mut summary: optimal_core::presentation::diff::RunEditSummary,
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
    #[cfg(unix)]
    tx.execute(
        "UPDATE run_baselines SET unix_after=NULL WHERE run_id=?1",
        [run_id],
    )?;
    tx.commit()?;
    Ok(())
}

#[cfg(feature = "service")]
pub(super) fn bytes_sha256_opt(bytes: Option<&[u8]>) -> Option<String> {
    bytes.map(|b| optimal_core::hex_lower(Sha256::digest(b).as_slice()))
}

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn load_run_undo_plan(
    db: &Connection,
    key: &SessionKey,
    run_id: i64,
) -> Result<RunUndoPlan> {
    use crate::protocol::desktop::{UndoConflict, UndoTurnInfo};
    use optimal_core::presentation::diff::{RunEditSummary, RunFileStatus};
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
    #[cfg(unix)]
    let mut unix_metadata = HashMap::new();
    let mut baselines_by_run: HashMap<i64, HashMap<String, Option<Vec<u8>>>> =
        HashMap::with_capacity(chain_ids.len());
    if !chain_ids.is_empty() {
        let chain_ids_json = serde_json::to_string(&chain_ids)?;
        let fields = if cfg!(unix) {
            ", rb.unix_root, rb.unix_mode, rb.unix_conflict"
        } else {
            ""
        };
        let mut base_stmt = db.prepare_cached(&format!(
            "SELECT rb.run_id, rb.path, rb.existed, a.bytes{fields}
             FROM run_baselines rb
             LEFT JOIN artifacts a ON a.digest = rb.digest
             WHERE rb.run_id IN (SELECT value FROM json_each(?1))",
        ))?;
        let mut base_rows = base_stmt.query([&chain_ids_json])?;
        while let Some(row) = base_rows.next()? {
            let cid: i64 = row.get(0)?;
            let path: String = row.get(1)?;
            #[cfg(unix)]
            unix_metadata.insert(
                (cid, path.clone()),
                (
                    row.get::<_, Option<String>>(4)?,
                    row.get::<_, Option<u32>>(5)?,
                    row.get::<_, bool>(6)?,
                ),
            );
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
    #[cfg(unix)]
    let mut restore_metadata = HashMap::new();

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
            #[cfg(unix)]
            {
                let (root, mode, conflict) = unix_metadata
                    .remove(&(cid, file.path.clone()))
                    .unwrap_or_default();
                let newer = restore_metadata.insert(file.path.clone(), (root.clone(), mode));
                if conflict
                    || root.is_none()
                    || mode.is_none()
                    || newer.is_some_and(|(last, _)| last != root)
                    || summary.workspace.as_ref() != Some(&config.workspace)
                {
                    chain_conflicts.push(UndoConflict{path:file.path.clone(),reason:"The project or file changed between edits, or the Unix backup is incomplete.".into()});
                }
            }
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
            #[cfg(unix)]
            let (unix_root, unix_mode) = restore_metadata.remove(&path).unwrap_or_default();
            CascadeRestoreItem {
                #[cfg(unix)]
                unix_root,
                #[cfg(unix)]
                unix_mode,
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
pub(in crate::storage::sqlite) fn record_runs_undone(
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

#[cfg(feature = "service")]
struct RevertTarget {
    branch_id: i64,
    session_id: i64,
    rewind_from_seq: i64,
    rewind_head: Option<i64>,
    prompt_text: String,
}

#[cfg(feature = "service")]
struct RevertMessageRow {
    branch_id: i64,
    session_id: i64,
    msg_seq: i64,
    msg_parent: Option<i64>,
    run_id: Option<i64>,
    payload: String,
}

#[cfg(feature = "service")]
fn resolve_revert_target(db: &Connection, key: &SessionKey, event_id: i64) -> Result<RevertTarget> {
    let row = db
        .prepare_cached(
            "SELECT b.id, b.session_id, e.sequence, e.parent_id, e.run_id, e.payload
             FROM sessions s
             JOIN branches b ON b.session_id = s.id
             JOIN desktop_history_events h ON h.branch_id = b.id
             JOIN events e ON e.id = h.event_id
             WHERE s.name = ?1 AND b.name = ?2 AND e.id = ?3 AND e.kind = 'message'",
        )?
        .query_row(params![key.session, key.branch, event_id], |row| {
            Ok(RevertMessageRow {
                branch_id: row.get(0)?,
                session_id: row.get(1)?,
                msg_seq: row.get(2)?,
                msg_parent: row.get(3)?,
                run_id: row.get(4)?,
                payload: row.get(5)?,
            })
        })
        .optional()?;
    let Some(RevertMessageRow {
        branch_id,
        session_id,
        msg_seq,
        msg_parent,
        run_id,
        payload,
    }) = row
    else {
        return Err(error("message was not found on this branch"));
    };
    let message: Message = serde_json::from_str(&payload)?;
    if !message.is_user_prompt() {
        return Err(error("only user messages can be reverted"));
    }
    let text_parts = if message.metadata.attachments.is_empty() {
        message.content.len()
    } else {
        1
    };
    let prompt_text = message
        .content
        .iter()
        .take(text_parts)
        .filter_map(|part| match part {
            optimal_core::model::Content::Text { text } if !text.is_empty() => Some(text.as_str()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join("\n\n");
    let (rewind_from_seq, rewind_head) = if let Some(run_id) = run_id {
        let first: Option<(i64, Option<i64>)> = db
            .prepare_cached(
                "SELECT sequence, parent_id
                 FROM events
                 WHERE run_id = ?1 AND session_id = ?2
                 ORDER BY sequence ASC
                 LIMIT 1",
            )?
            .query_row(params![run_id, session_id], |row| {
                Ok((row.get(0)?, row.get(1)?))
            })
            .optional()?;
        first.unwrap_or((msg_seq, msg_parent))
    } else {
        (msg_seq, msg_parent)
    };
    Ok(RevertTarget {
        branch_id,
        session_id,
        rewind_from_seq,
        rewind_head,
        prompt_text,
    })
}

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn load_revert_message_plan(
    db: &Connection,
    key: &SessionKey,
    event_id: i64,
) -> Result<RevertMessagePlan> {
    let target = resolve_revert_target(db, key, event_id)?;
    let earliest_checkpoint_run: Option<i64> = db
        .prepare_cached(
            "SELECT run_id
             FROM run_checkpoints
             WHERE branch_id = ?1 AND undone = 0 AND created_sequence >= ?2
             ORDER BY created_sequence ASC
             LIMIT 1",
        )?
        .query_row(params![target.branch_id, target.rewind_from_seq], |row| {
            row.get(0)
        })
        .optional()?;
    let undo_plan = match earliest_checkpoint_run {
        Some(checkpoint_run_id) => Some(load_run_undo_plan(db, key, checkpoint_run_id)?),
        None => None,
    };
    Ok(RevertMessagePlan {
        target_event_id: event_id,
        prompt_text: target.prompt_text,
        undo_plan,
    })
}

#[cfg(feature = "service")]
pub(in crate::storage::sqlite) fn rewind_branch_to_event(
    db: &mut Connection,
    key: &SessionKey,
    event_id: i64,
) -> Result<(String, i64)> {
    let tx = immediate(db)?;
    let target = resolve_revert_target(&tx, key, event_id)?;
    let active_run: bool = tx
        .prepare_cached("SELECT 1 FROM runs WHERE branch_id = ?1 AND status = 'active' LIMIT 1")?
        .exists([target.branch_id])?;
    if active_run {
        return Err(error("stop the active run before reverting a message"));
    }
    tx.prepare_cached("UPDATE branches SET head = ?1, rewound = 1 WHERE id = ?2")?
        .execute(params![target.rewind_head, target.branch_id])?;
    tx.prepare_cached(
        "WITH RECURSIVE affected(id) AS (
            SELECT c.branch_id FROM subagents c JOIN branches b ON b.id=c.branch_id
            JOIN events e ON e.id=b.head WHERE c.parent_id=?1 AND e.sequence>=?2
            UNION ALL SELECT c.branch_id FROM subagents c JOIN affected a ON c.parent_id=a.id
        ) DELETE FROM subagents WHERE branch_id IN (SELECT id FROM affected)",
    )?
    .execute(params![target.branch_id, target.rewind_from_seq])?;
    tx.prepare_cached(
        "UPDATE runs SET status = 'cancelled'
         WHERE branch_id = ?1
           AND status IN ('waiting', 'active')
           AND id IN (
               SELECT DISTINCT run_id FROM events
               WHERE session_id = ?2 AND run_id IS NOT NULL AND sequence >= ?3
           )",
    )?
    .execute(params![
        target.branch_id,
        target.session_id,
        target.rewind_from_seq
    ])?;
    for statement in [
        "DELETE FROM desktop_history_events WHERE branch_id = ?1 AND sequence >= ?2",
        "DELETE FROM user_questions WHERE branch_id = ?1 AND sequence >= ?2",
        "DELETE FROM task_lists WHERE branch_id = ?1 AND created_sequence >= ?2",
        "DELETE FROM implementation_plans WHERE branch_id = ?1 AND created_sequence >= ?2",
        "DELETE FROM run_checkpoints WHERE branch_id = ?1 AND created_sequence >= ?2",
    ] {
        tx.prepare_cached(statement)?
            .execute(params![target.branch_id, target.rewind_from_seq])?;
    }
    let through: i64 = tx
        .prepare_cached("SELECT next_sequence - 1 FROM sessions WHERE id = ?1")?
        .query_row([target.session_id], |row| row.get(0))?;
    tx.commit()?;
    Ok((target.prompt_text, through))
}

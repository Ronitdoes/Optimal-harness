use super::*;
use crate::model::Content;
use crate::protocol::desktop::{
    Approval, Frame, HISTORY_PAGE_BYTES, HistoryCursor, HistoryItem, HistoryPage, HistoryState,
    MAX_HISTORY_LIMIT, MIN_HISTORY_LIMIT, PromptContext, RunCompletion,
};

#[cfg(test)]
mod tests;

const MAX_ITEM_BYTES: usize = 7 * 1024 * 1024;
const INLINE_TOOL_BYTES: usize = 64 * 1024;

fn check_limit(limit: usize) -> Result<()> {
    if (MIN_HISTORY_LIMIT..=MAX_HISTORY_LIMIT).contains(&limit) {
        Ok(())
    } else {
        Err(error("invalid desktop history batch size"))
    }
}

fn find_branch(db: &Connection, key: &SessionKey) -> Result<Option<(i64, i64)>> {
    Ok(db
        .query_row(
            "SELECT b.id,s.next_sequence-1 FROM branches b JOIN sessions s ON s.id=b.session_id
         WHERE s.name=?1 AND b.name=?2",
            params![key.session, key.branch],
            |row| Ok((row.get(0)?, row.get(1)?)),
        )
        .optional()?)
}

impl Database {
    pub async fn history(
        &self,
        key: SessionKey,
        cursor: HistoryCursor,
        limit: usize,
    ) -> Result<Option<HistoryPage>> {
        check_limit(limit)?;
        self.work(move |db| {
            let tx = db.transaction()?;
            find_branch(&tx, &key)?
                .map(|(branch, _)| page(&tx, branch, cursor, limit))
                .transpose()
        })
        .await
    }

    pub(crate) async fn history_snapshot(
        &self,
        key: SessionKey,
        around: Option<i64>,
        limit: usize,
    ) -> Result<Option<(i64, HistoryPage, HistoryState)>> {
        check_limit(limit)?;
        self.work(move |db| {
            let tx = db.transaction()?;
            let Some((branch, through)) = find_branch(&tx, &key)? else {
                return Ok(None);
            };
            let cursor = around.map_or(HistoryCursor::Latest, |sequence| HistoryCursor::Around {
                sequence,
            });
            Ok(Some((
                through,
                page(&tx, branch, cursor, limit)?,
                state(&tx, branch)?,
            )))
        })
        .await
    }

    pub(crate) async fn history_detail(
        &self,
        key: SessionKey,
        sequence: i64,
        event_id: i64,
    ) -> Result<Option<HistoryItem>> {
        self.work(move |db| {
            let tx = db.transaction()?;
            let Some((branch, _)) = find_branch(&tx, &key)? else {
                return Ok(None);
            };
            let row_data: Option<(Option<i64>, String)> = tx
                .query_row(
                    "SELECT e.run_id, e.payload FROM desktop_history_events h JOIN events e ON e.id=h.event_id
                     WHERE h.branch_id=?1 AND h.sequence=?2 AND h.event_id=?3 AND h.kind='message'",
                    params![branch, sequence, event_id],
                    |row| Ok((row.get(0)?, row.get(1)?)),
                )
                .optional()?;
            row_data
                .map(|(run_id, payload)| project(event_id, sequence, run_id, &payload, false))
                .transpose()
        })
        .await
    }

    // A limited seek decides whether a disconnected client can catch up incrementally.
    pub(crate) async fn window_needs_snapshot(
        &self,
        key: SessionKey,
        after: i64,
        limit: usize,
    ) -> Result<bool> {
        check_limit(limit)?;
        self.work(move |db| {
            let Some((branch, through)) = find_branch(db, &key)? else {
                return Ok(true);
            };
            if !(0..=through).contains(&after) {
                return Ok(true);
            }
            Ok(db.query_row(
                "SELECT count(*) FROM (SELECT 1 FROM desktop_history_events
                 WHERE branch_id=?1 AND sequence>?2 LIMIT ?3)",
                params![branch, after, 2 * limit + 1],
                |row| row.get::<_, usize>(0),
            )? > 2 * limit)
        })
        .await
    }

    pub(crate) async fn window_events(
        &self,
        key: SessionKey,
        after: i64,
        through: i64,
    ) -> Result<Vec<(i64, Option<Frame>)>> {
        self.work(move |db| {
            let Some((branch, _)) = find_branch(db, &key)? else { return Ok(Vec::new()) };
            let mut query = db.prepare_cached(
                "SELECT h.event_id,h.sequence,h.kind,e.run_id,b.name,
                    CASE WHEN h.kind='tool_recorded' THEN json_object('artifacts',json_object('diff',json_extract(e.payload,'$.artifacts.diff')))
                         WHEN h.origin<>h.branch_id AND h.kind NOT IN ('message','tool_recorded') THEN NULL
                         ELSE e.payload END
                 FROM desktop_history_events h JOIN events e ON e.id=h.event_id JOIN branches b ON b.id=h.origin
                 WHERE h.branch_id=?1 AND h.sequence>?2 AND h.sequence<=?3 ORDER BY h.sequence LIMIT 16",
            )?;
            let mut rows = query.query(params![branch, after, through])?;
            let mut result = Vec::new();
            let mut used = 0;
            while let Some(row) = rows.next()? {
                let id = row.get(0)?;
                let sequence = row.get(1)?;
                let kind: String = row.get(2)?;
                let run_id: Option<i64> = row.get(3)?;
                let payload: Option<String> = row.get(5)?;
                let frame = match payload {
                    Some(payload) if kind == "message" => {
                        let item = project(id, sequence, run_id, &payload, true)?;
                        used += item.bytes;
                        Some(Frame::WindowCommit { item })
                    }
                    Some(payload) => {
                        used += payload.len();
                        Some(Frame::Durable {
                            event: Event {
                                id,
                                sequence,
                                run_id,
                                branch: row.get(4)?,
                                kind: kind.clone(),
                                payload: serde_json::from_str(&payload)?,
                            },
                        })
                    }
                    None => None,
                };
                if used > HISTORY_PAGE_BYTES && !result.is_empty() {
                    break;
                }
                result.push((sequence, frame));
                if kind == "run_finished"
                    && let Some(run_id) = run_id
                    && let Some(info) = run_completion(db, run_id)?
                {
                    result.push((sequence, Some(Frame::RunTiming { run_id, info })));
                }
            }
            Ok(result)
        }).await
    }
}

const LAST: &str = "SELECT sequence,event_id FROM desktop_history_events
    WHERE branch_id=?1 AND kind='message' ORDER BY sequence DESC LIMIT 1";

fn page(db: &Connection, branch: i64, cursor: HistoryCursor, limit: usize) -> Result<HistoryPage> {
    let newest: Option<i64> = db.query_row(LAST, [branch], |row| row.get(0)).optional()?;
    let Some(last) = newest else {
        return Ok(HistoryPage::default());
    };
    let items = match cursor {
        HistoryCursor::Latest => read_side(db, branch, last, limit, HISTORY_PAGE_BYTES, false)?,
        HistoryCursor::Before { sequence } => read_side(
            db,
            branch,
            sequence.saturating_sub(1),
            limit,
            HISTORY_PAGE_BYTES,
            false,
        )?,
        HistoryCursor::After { sequence } => read_side(
            db,
            branch,
            sequence.saturating_add(1),
            limit,
            HISTORY_PAGE_BYTES,
            true,
        )?,
        HistoryCursor::Around { sequence } => {
            let sequence = sequence.clamp(1, last);
            let newer = read_side(
                db,
                branch,
                sequence,
                limit.div_ceil(2),
                HISTORY_PAGE_BYTES / 2,
                true,
            )?;
            let remaining =
                HISTORY_PAGE_BYTES.saturating_sub(newer.iter().map(|item| item.bytes).sum());
            let mut older = read_side(
                db,
                branch,
                sequence - 1,
                limit.saturating_sub(newer.len()),
                remaining,
                false,
            )?;
            if older.iter().map(|item| item.bytes).sum::<usize>() > remaining {
                older.clear();
            }
            older.extend(newer);
            older
        }
    };
    // An outside cursor returns an empty page with the opposite boundary intact.
    let oldest = items
        .first()
        .map(|item| item.sequence)
        .or_else(|| match cursor {
            HistoryCursor::After { sequence } => Some(sequence.saturating_add(1)),
            _ => None,
        });
    let has_older = oldest
        .map(|oldest| {
            db.query_row(
                "SELECT EXISTS(SELECT 1 FROM desktop_history_events
         WHERE branch_id=?1 AND kind='message' AND sequence<?2)",
                params![branch, oldest],
                |row| row.get(0),
            )
        })
        .transpose()?
        .unwrap_or(false);
    let has_newer = items
        .last()
        .map_or(matches!(cursor, HistoryCursor::Before { .. }), |item| {
            item.sequence < last
        });
    let run_ids: std::collections::BTreeSet<i64> =
        items.iter().filter_map(|item| item.run_id).collect();
    let runs = run_completions(db, &run_ids)?;
    let run_summaries = load_run_summaries(db, branch, &run_ids)?;
    let min_seq = match cursor {
        HistoryCursor::After { sequence } => sequence.saturating_add(1),
        _ if !has_older => 0,
        _ => items.first().map_or(0, |item| item.sequence),
    };
    let max_seq = match cursor {
        HistoryCursor::Before { sequence } => sequence.saturating_sub(1),
        _ if !has_newer => i64::MAX,
        _ => items.last().map_or(i64::MAX, |item| item.sequence),
    };
    let task_lists = load_task_lists_in_range(db, branch, min_seq, max_seq)?;
    let plans = load_plans_in_range(db, branch, min_seq, max_seq)?;
    let questions = journal::question_cards(db, branch, min_seq, max_seq, false)?;
    Ok(HistoryPage {
        items,
        has_older,
        has_newer,
        newest,
        runs,
        run_summaries,
        task_lists,
        plans,
        questions,
    })
}

fn read_side(
    db: &Connection,
    branch: i64,
    bound: i64,
    limit: usize,
    budget: usize,
    ascending: bool,
) -> Result<Vec<HistoryItem>> {
    if limit == 0 || budget == 0 {
        return Ok(Vec::new());
    }
    let (comparison, direction) = if ascending {
        (">=", "ASC")
    } else {
        ("<=", "DESC")
    };
    let sql = format!(
        "SELECT h.event_id,h.sequence,e.run_id,e.payload FROM desktop_history_events h INDEXED BY desktop_history_by_kind
         JOIN events e ON e.id=h.event_id WHERE h.branch_id=?1 AND h.kind='message' AND h.sequence{comparison}?2
         ORDER BY h.sequence {direction} LIMIT ?3"
    );
    let mut query = db.prepare_cached(&sql)?;
    let mut rows = query.query(params![branch, bound, limit])?;
    let mut items = Vec::new();
    let mut used = 0;
    while let Some(row) = rows.next()? {
        let item = project(
            row.get(0)?,
            row.get(1)?,
            row.get(2)?,
            row.get_ref(3)?
                .as_str()
                .map_err(|_| error("invalid message payload"))?,
            true,
        )?;
        if used + item.bytes > budget && !items.is_empty() {
            break;
        }
        used += item.bytes;
        items.push(item);
    }
    if !ascending {
        items.reverse();
    }
    Ok(items)
}

fn project(
    event_id: i64,
    sequence: i64,
    run_id: Option<i64>,
    payload: &str,
    inline: bool,
) -> Result<HistoryItem> {
    let mut message: Message = serde_json::from_str(payload)?;
    message.metadata.continuation = None;
    if inline && payload.len() > INLINE_TOOL_BYTES {
        archive_details(&mut message);
    }
    let bytes = encoded_size(&message)?;
    let bytes = if bytes > MAX_ITEM_BYTES {
        archive_details(&mut message);
        message.content.retain_mut(|block| match block {
            Content::ToolCall(call) => {
                call.arguments.clear();
                true
            }
            Content::ToolResult { .. } => true,
            _ => false,
        });
        message.content.push(Content::Text {
            text: "This message exceeds the desktop display limit.".into(),
        });
        encoded_size(&message)?
    } else {
        bytes
    };
    Ok(HistoryItem {
        event_id,
        sequence,
        run_id,
        message,
        bytes,
    })
}

fn load_run_summaries(
    db: &Connection,
    branch: i64,
    run_ids: &std::collections::BTreeSet<i64>,
) -> Result<std::collections::BTreeMap<i64, crate::presentation::diff::RunEditSummary>> {
    let mut map = std::collections::BTreeMap::new();
    let mut stmt = db.prepare_cached(
        "SELECT summary_json, undone, execution_status
         FROM run_checkpoints
         WHERE branch_id = ?1 AND run_id = ?2",
    )?;
    for &run_id in run_ids {
        if let Some((payload, undone, status)) = stmt
            .query_row(params![branch, run_id], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, String>(2)?,
                ))
            })
            .optional()?
        {
            let mut summary: crate::presentation::diff::RunEditSummary =
                serde_json::from_str(&payload)?;
            summary.undone = undone;
            if summary.status.is_none() {
                summary.status = Some(status);
            }
            map.insert(run_id, summary);
        }
    }
    Ok(map)
}

fn run_completions(
    db: &Connection,
    run_ids: &std::collections::BTreeSet<i64>,
) -> Result<std::collections::BTreeMap<i64, RunCompletion>> {
    let mut map = std::collections::BTreeMap::new();
    for &run_id in run_ids {
        if let Some(info) = run_completion(db, run_id)? {
            map.insert(run_id, info);
        }
    }
    Ok(map)
}

fn run_completion(db: &Connection, run_id: i64) -> Result<Option<RunCompletion>> {
    let status: Option<String> = db
        .query_row("SELECT status FROM runs WHERE id=?1", [run_id], |row| {
            row.get(0)
        })
        .optional()?;
    if status.as_deref() != Some("completed") {
        return Ok(None);
    }

    let mut active_ms = 0u64;
    let mut segment_start: Option<i64> = None;
    let mut timing_stmt = db.prepare_cached(
        "SELECT kind, CAST(ROUND((julianday(created_at) - 2440587.5) * 86400000.0) AS INTEGER)
         FROM events
         WHERE run_id=?1 AND kind IN ('run_started','run_waiting_for_resume','run_resumed','run_finished')
         ORDER BY sequence ASC",
    )?;
    let mut timing_rows = timing_stmt.query([run_id])?;
    while let Some(row) = timing_rows.next()? {
        let kind: String = row.get(0)?;
        let ts_ms: i64 = row.get(1)?;
        match kind.as_str() {
            "run_started" | "run_resumed" => {
                if segment_start.is_none() {
                    segment_start = Some(ts_ms);
                }
            }
            "run_waiting_for_resume" | "run_finished" => {
                if let Some(start) = segment_start.take() {
                    active_ms = active_ms.saturating_add(ts_ms.saturating_sub(start).max(0) as u64);
                }
            }
            _ => {}
        }
    }

    let mut msg_stmt = db.prepare_cached(
        "SELECT id, json_extract(payload, '$.role'), payload
         FROM events
         WHERE run_id=?1 AND kind='message'
         ORDER BY sequence ASC",
    )?;
    let mut msg_rows = msg_stmt.query([run_id])?;
    let mut messages: Vec<(i64, String, String)> = Vec::new();
    while let Some(row) = msg_rows.next()? {
        let id: i64 = row.get(0)?;
        let role: Option<String> = row.get(1)?;
        let payload: String = row.get(2)?;
        messages.push((id, role.unwrap_or_default(), payload));
    }

    let final_event_id = messages
        .iter()
        .rev()
        .find(|(_, role, _)| role == "assistant")
        .map(|(id, _, _)| *id);

    let has_intermediate = match final_event_id {
        Some(final_id) => {
            let prior_non_user = messages
                .iter()
                .any(|(id, role, _)| *id != final_id && role != "user");
            if prior_non_user {
                true
            } else if let Some((_, _, payload)) =
                messages.iter().find(|(id, _, _)| *id == final_id)
            {
                serde_json::from_str::<Message>(payload).is_ok_and(|msg| {
                    msg.content.iter().any(|part| {
                        matches!(part, Content::Reasoning { text } if !text.trim().is_empty())
                    })
                })
            } else {
                false
            }
        }
        None => false,
    };

    Ok(Some(RunCompletion {
        active_ms,
        final_event_id,
        has_intermediate,
    }))
}

fn encoded_size(message: &Message) -> Result<usize> {
    struct Size(usize);
    impl std::io::Write for Size {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0 += bytes.len();
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut size = Size(96);
    serde_json::to_writer(&mut size, message)?;
    Ok(size.0)
}

fn archive_details(message: &mut Message) {
    for block in &mut message.content {
        if let Content::ToolResult { result, .. } = block {
            crate::presentation::diff::archive(result);
        }
    }
}

fn state(db: &Connection, branch: i64) -> Result<HistoryState> {
    let mut state = HistoryState {
        pending_questions: journal::question_cards(db, branch, 0, i64::MAX, true)?,
        ..HistoryState::default()
    };
    let last_run: Option<(i64, Option<String>)> = db.query_row(
        "SELECT id,json_extract(spec,'$.model') FROM runs WHERE branch_id=? ORDER BY id DESC LIMIT 1",
        [branch], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    if let Some((run, model)) = last_run {
        state.run_model = model;
        if let Some((payload, undone, status)) = db
            .query_row(
                "SELECT summary_json, undone, execution_status
                 FROM run_checkpoints
                 WHERE branch_id = ?1 AND run_id = ?2",
                params![branch, run],
                |row| {
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, i64>(1)? != 0,
                        row.get::<_, String>(2)?,
                    ))
                },
            )
            .optional()?
        {
            let mut summary: crate::presentation::diff::RunEditSummary =
                serde_json::from_str(&payload)?;
            summary.undone = undone;
            if summary.status.is_none() {
                summary.status = Some(status);
            }
            state.latest_run_summary = Some(summary.clone());
            state.run_summaries.insert(run, summary);
        }
        let mut pending = db.prepare_cached(
            "SELECT c.id,c.binding FROM tool_calls c
            JOIN batches b ON b.id=c.batch_id JOIN runs r ON r.id=b.run_id
            WHERE b.run_id=? AND b.closed=0 AND c.manual=1 AND c.state='pending'
                AND r.status IN ('active','waiting') ORDER BY c.id",
        )?;
        let mut rows = pending.query([run])?;
        while let Some(row) = rows.next()? {
            let id = row.get(0)?;
            let bound: BoundCall = serde_json::from_str(
                row.get_ref(1)?
                    .as_str()
                    .map_err(|_| error("invalid approval binding"))?,
            )?;
            state.pending.insert(
                id,
                Approval {
                    id,
                    operation: bound.call,
                },
            );
        }
    }
    let local = |summary| -> Result<Option<(String, String, Option<String>)>> {
        Ok(db.query_row(
            "SELECT h.kind,e.payload,json_extract(r.spec,'$.model') FROM desktop_history_events h
             JOIN events e ON e.id=h.event_id JOIN runs r ON r.id=e.run_id
             WHERE h.branch_id=?1 AND h.origin=?1 AND h.summary=?2 ORDER BY h.sequence DESC LIMIT 1",
            params![branch, summary], |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
        ).optional()?)
    };
    if let Some((kind, payload, _)) = local("status")? {
        state.durable_status = match kind.as_str() {
            "run_finished" => serde_json::from_str::<Value>(&payload)?
                .as_str()
                .map(str::to_owned),
            "run_waiting_for_resume" => Some(if serde_json::from_str::<Value>(&payload)?["questions"] == true {
                crate::protocol::desktop::QUESTION_CONTINUATION_STATUS
            } else {
                "Waiting for approval or Continue"
            }.into()),
            _ => Some("running".into()),
        };
    }
    if let Some((_, payload, model)) = local("context")? {
        state.prompt_context = PromptContext::from_attempt(&serde_json::from_str(&payload)?, model);
    }
    if let Some((_, payload, _)) = local("decision")? {
        #[derive(Deserialize)]
        struct Recorded {
            id: i64,
            decision: Decision,
        }
        let decision: Recorded = serde_json::from_str(&payload)?;
        state.latest_decision = Some((decision.id, decision.decision));
    }
    state.latest_diff = db.query_row(
        "SELECT sequence,event_id FROM desktop_history_events WHERE branch_id=? AND summary='diff_message'
         ORDER BY sequence DESC LIMIT 1", [branch], |row| Ok((row.get(0)?, row.get(1)?)),
    ).optional()?;
    state.diff_artifact = db.query_row(
        "SELECT json_extract(e.payload,'$.artifacts.diff') FROM desktop_history_events h JOIN events e ON e.id=h.event_id
         WHERE h.branch_id=? AND h.summary='diff_artifact' ORDER BY h.sequence DESC LIMIT 1",
        [branch], |row| row.get(0),
    ).optional()?;
    state.retired_preview = db.query_row(
        "SELECT retired FROM desktop_history_events WHERE branch_id=? AND retired IS NOT NULL ORDER BY retired DESC LIMIT 1",
        [branch], |row| row.get(0),
    ).optional()?.unwrap_or_default();
    state.active_plan = load_active_plan(db, branch)?;
    Ok(state)
}

fn load_task_lists_in_range(
    db: &Connection,
    branch: i64,
    min_seq: i64,
    max_seq: i64,
) -> Result<Vec<crate::planning::TaskList>> {
    use crate::planning::{TaskItem, TaskList, TaskStatus};

    if min_seq > max_seq {
        return Ok(Vec::new());
    }
    let mut list_stmt = db.prepare_cached(
        "SELECT id, run_id, created_sequence, last_sequence, phase, created_at_ms, updated_at_ms
         FROM task_lists
         WHERE branch_id = ?1 AND created_sequence >= ?2 AND created_sequence <= ?3
         ORDER BY created_sequence ASC",
    )?;
    let mut item_stmt = db.prepare_cached(
        "SELECT id, position, description, status, failure_reason, created_at_ms, updated_at_ms
         FROM task_items
         WHERE branch_id = ?1 AND list_id = ?2
         ORDER BY position ASC",
    )?;
    let mut rows = list_stmt.query(params![branch, min_seq, max_seq])?;
    let mut lists = Vec::new();
    while let Some(row) = rows.next()? {
        let id: String = row.get(0)?;
        let mut item_rows = item_stmt.query(params![branch, id])?;
        let mut tasks = Vec::new();
        while let Some(item) = item_rows.next()? {
            let status_str: String = item.get(3)?;
            let status = TaskStatus::parse(&status_str)
                .ok_or_else(|| error("invalid stored task status"))?;
            tasks.push(TaskItem {
                id: item.get(0)?,
                position: usize::try_from(item.get::<_, i64>(1)?).unwrap_or(0),
                description: item.get(2)?,
                status,
                failure_reason: item.get(4)?,
                created_at_ms: item.get(5)?,
                updated_at_ms: item.get(6)?,
            });
        }
        lists.push(TaskList {
            id,
            run_id: row.get(1)?,
            created_sequence: row.get(2)?,
            last_sequence: row.get(3)?,
            phase: row.get(4)?,
            created_at_ms: row.get(5)?,
            updated_at_ms: row.get(6)?,
            tasks,
        });
    }
    Ok(lists)
}

fn load_plans_in_range(
    db: &Connection,
    branch: i64,
    min_seq: i64,
    max_seq: i64,
) -> Result<Vec<crate::planning::ImplementationPlan>> {
    use crate::planning::{ImplementationPlan, PlanStatus};

    if min_seq > max_seq {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached(
        "SELECT id, run_id, created_sequence, last_sequence, title, content_artifact,
                status, feedback, created_at_ms, updated_at_ms
         FROM implementation_plans
         WHERE branch_id = ?1 AND created_sequence >= ?2 AND created_sequence <= ?3
         ORDER BY created_sequence ASC",
    )?;
    let mut rows = stmt.query(params![branch, min_seq, max_seq])?;
    let mut plans = Vec::new();
    while let Some(row) = rows.next()? {
        let status_str: String = row.get(6)?;
        let status =
            PlanStatus::parse(&status_str).ok_or_else(|| error("invalid stored plan status"))?;
        plans.push(ImplementationPlan {
            id: row.get(0)?,
            run_id: row.get(1)?,
            created_sequence: row.get(2)?,
            last_sequence: row.get(3)?,
            title: row.get(4)?,
            content: String::new(),
            content_artifact: row.get(5)?,
            status,
            feedback: row.get(7)?,
            created_at_ms: row.get(8)?,
            updated_at_ms: row.get(9)?,
        });
    }
    Ok(plans)
}

fn load_active_plan(
    db: &Connection,
    branch: i64,
) -> Result<Option<crate::planning::ImplementationPlan>> {
    use crate::planning::{ImplementationPlan, PlanStatus};

    db.query_row(
        "SELECT id, run_id, created_sequence, last_sequence, title, content_artifact,
                status, feedback, created_at_ms, updated_at_ms
         FROM implementation_plans
         WHERE branch_id = ?1 AND status = 'awaiting_approval'
         ORDER BY created_sequence DESC LIMIT 1",
        [branch],
        |row| {
            let status_str: String = row.get(6)?;
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, i64>(1)?,
                row.get::<_, i64>(2)?,
                row.get::<_, i64>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                status_str,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, i64>(8)?,
                row.get::<_, i64>(9)?,
            ))
        },
    )
    .optional()?
    .map(
        |(
            id,
            run_id,
            created_sequence,
            last_sequence,
            title,
            content_artifact,
            status_str,
            feedback,
            created_at_ms,
            updated_at_ms,
        )| {
            let status = PlanStatus::parse(&status_str)
                .ok_or_else(|| error("invalid stored plan status"))?;
            Ok(ImplementationPlan {
                id,
                run_id,
                created_sequence,
                last_sequence,
                title,
                content: String::new(),
                content_artifact,
                status,
                feedback,
                created_at_ms,
                updated_at_ms,
            })
        },
    )
    .transpose()
}

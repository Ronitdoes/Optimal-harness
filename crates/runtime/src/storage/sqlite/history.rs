use super::*;
use crate::protocol::desktop::{
    Approval, Frame, HISTORY_PAGE_BYTES, HistoryCursor, HistoryItem, HistoryPage, HistoryState,
    MAX_HISTORY_LIMIT, MIN_HISTORY_LIMIT, PromptContext, RunCompletion,
};
use optimal_core::model::Content;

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
        .prepare_cached(
            "SELECT b.id,s.next_sequence-1 FROM branches b JOIN sessions s ON s.id=b.session_id
             WHERE s.name=?1 AND b.name=?2",
        )?
        .query_row(params![key.session, key.branch], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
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
        self.read_work(move |db| {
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
        self.read_work(move |db| {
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
        self.read_work(move |db| {
            let row_data: Option<(Option<i64>, String)> = db
                .prepare_cached(
                    "SELECT e.run_id, e.payload
                     FROM sessions s
                     JOIN branches b ON b.session_id=s.id
                     JOIN desktop_history_events h ON h.branch_id=b.id
                     JOIN events e ON e.id=h.event_id
                     WHERE s.name=?1 AND b.name=?2 AND h.sequence=?3 AND h.event_id=?4 AND h.kind='message'",
                )?
                .query_row(params![key.session, key.branch, sequence, event_id], |row| {
                    Ok((row.get(0)?, row.get(1)?))
                })
                .optional()?;
            row_data
                .map(|(run_id, payload)| project(event_id, sequence, run_id, &payload, false))
                .transpose()
        })
        .await
    }

    pub(crate) async fn window_needs_snapshot(
        &self,
        key: SessionKey,
        after: i64,
        limit: usize,
    ) -> Result<bool> {
        check_limit(limit)?;
        self.read_work(move |db| {
            let Some((branch, through)) = find_branch(db, &key)? else {
                return Ok(true);
            };
            if !(0..=through).contains(&after) {
                return Ok(true);
            }
            Ok(db
                .prepare_cached(
                    "SELECT count(*) FROM (SELECT 1 FROM desktop_history_events
                     WHERE branch_id=?1 AND sequence>?2 LIMIT ?3)",
                )?
                .query_row(params![branch, after, (2 * limit + 1) as i64], |row| {
                    row.get::<_, i64>(0)
                })?
                > (2 * limit) as i64)
        })
        .await
    }

    pub(crate) async fn window_events(
        &self,
        key: SessionKey,
        after: i64,
        through: i64,
    ) -> Result<Vec<(i64, Option<Frame>)>> {
        self.read_work(move |db| {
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
    let newest: Option<i64> = db
        .prepare_cached(LAST)?
        .query_row([branch], |row| row.get(0))
        .optional()?;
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
    let oldest = items
        .first()
        .map(|item| item.sequence)
        .or_else(|| match cursor {
            HistoryCursor::After { sequence } => Some(sequence.saturating_add(1)),
            _ => None,
        });
    let has_older = oldest
        .map(|oldest| {
            db.prepare_cached(
                "SELECT EXISTS(SELECT 1 FROM desktop_history_events
                 WHERE branch_id=?1 AND kind='message' AND sequence<?2)",
            )?
            .query_row(params![branch, oldest], |row| row.get(0))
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
    let mut rows = query.query(params![branch, bound, limit as i64])?;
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
    let had_continuation = message.metadata.continuation.take().is_some();
    let archived = inline && payload.len() > INLINE_TOOL_BYTES;
    if archived {
        archive_details(&mut message);
    }
    let bytes = if !archived && !had_continuation && payload.len() + 96 <= MAX_ITEM_BYTES {
        payload.len() + 96
    } else {
        encoded_size(&message)?
    };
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
) -> Result<std::collections::BTreeMap<i64, optimal_core::presentation::diff::RunEditSummary>> {
    let mut map = std::collections::BTreeMap::new();
    if run_ids.is_empty() {
        return Ok(map);
    }
    let ids_json = serde_json::to_string(run_ids)?;
    let mut stmt = db.prepare_cached(
        "SELECT run_id, summary_json, undone, execution_status
         FROM run_checkpoints
         WHERE branch_id = ?1 AND run_id IN (SELECT value FROM json_each(?2))",
    )?;
    let mut rows = stmt.query(params![branch, ids_json])?;
    while let Some(row) = rows.next()? {
        let run_id: i64 = row.get(0)?;
        let payload: String = row.get(1)?;
        let undone = row.get::<_, i64>(2)? != 0;
        let status: String = row.get(3)?;
        let mut summary: optimal_core::presentation::diff::RunEditSummary =
            serde_json::from_str(&payload)?;
        summary.undone = undone;
        if summary.status.is_none() {
            summary.status = Some(status);
        }
        map.insert(run_id, summary);
    }
    Ok(map)
}

fn run_completions(
    db: &Connection,
    run_ids: &std::collections::BTreeSet<i64>,
) -> Result<std::collections::BTreeMap<i64, RunCompletion>> {
    let mut map = std::collections::BTreeMap::new();
    if run_ids.is_empty() {
        return Ok(map);
    }
    let ids_json = serde_json::to_string(run_ids)?;
    let mut timing_stmt = db.prepare_cached(
        "SELECT r.id, e.kind, CAST(ROUND((julianday(e.created_at) - 2440587.5) * 86400000.0) AS INTEGER)
         FROM runs r
         LEFT JOIN events e
             ON e.run_id = r.id
             AND e.kind IN ('run_started','run_waiting_for_resume','run_resumed','run_finished')
         WHERE r.id IN (SELECT value FROM json_each(?1))
           AND r.status = 'completed'
         ORDER BY r.id ASC, e.sequence ASC",
    )?;
    let mut active_by_run: std::collections::BTreeMap<i64, u64> = std::collections::BTreeMap::new();
    let mut current_run: Option<i64> = None;
    let mut segment_start: Option<i64> = None;
    let mut active_ms = 0u64;
    let mut timing_rows = timing_stmt.query([&ids_json])?;
    while let Some(row) = timing_rows.next()? {
        let run_id: i64 = row.get(0)?;
        if current_run != Some(run_id) {
            if let Some(prev) = current_run {
                active_by_run.insert(prev, active_ms);
            }
            current_run = Some(run_id);
            segment_start = None;
            active_ms = 0;
        }
        let kind: Option<String> = row.get(1)?;
        let ts_ms: Option<i64> = row.get(2)?;
        if let (Some(kind), Some(ts_ms)) = (kind, ts_ms) {
            match kind.as_str() {
                "run_started" | "run_resumed" => {
                    if segment_start.is_none() {
                        segment_start = Some(ts_ms);
                    }
                }
                "run_waiting_for_resume" | "run_finished" => {
                    if let Some(start) = segment_start.take() {
                        active_ms =
                            active_ms.saturating_add(ts_ms.saturating_sub(start).max(0) as u64);
                    }
                }
                _ => {}
            }
        }
    }
    if let Some(prev) = current_run {
        active_by_run.insert(prev, active_ms);
    }
    drop(timing_rows);
    drop(timing_stmt);

    if active_by_run.is_empty() {
        return Ok(map);
    }

    let completed_ids: Vec<i64> = active_by_run.keys().copied().collect();
    let completed_json = serde_json::to_string(&completed_ids)?;
    let mut msg_stmt = db.prepare_cached(
        "WITH completed(run_id, exhausted) AS (
             SELECT r.id, EXISTS(
                 SELECT 1
                 FROM events e INDEXED BY events_by_run_kind_seq
                 WHERE e.run_id = r.id AND e.kind = 'premature_stop_gate'
                   AND json_extract(e.payload, '$.action') = 'accepted'
                   AND json_extract(e.payload, '$.reason') = 'budget_exhausted'
             )
             FROM runs r
             WHERE r.id IN (SELECT value FROM json_each(?1))
         ),
         chosen(run_id, final_id) AS (
             SELECT c.run_id,
                 CASE WHEN c.exhausted THEN COALESCE(
                     (
                         SELECT e.id
                         FROM events e INDEXED BY events_by_run_kind_seq
                         WHERE e.run_id = c.run_id AND e.kind = 'message'
                           AND json_extract(e.payload, '$.role') = 'assistant'
                           AND e.sequence > COALESCE((
                               SELECT MAX(p.sequence)
                               FROM events p INDEXED BY events_by_run_kind_seq
                               WHERE p.run_id = c.run_id AND p.kind = 'message'
                                 AND json_extract(p.payload, '$.role') IN ('user', 'tool')
                           ), -1)
                         ORDER BY e.sequence ASC LIMIT 1
                     ),
                     (
                         SELECT e.id
                         FROM events e INDEXED BY events_by_run_kind_seq
                         WHERE e.run_id = c.run_id AND e.kind = 'message'
                           AND json_extract(e.payload, '$.role') = 'assistant'
                         ORDER BY e.sequence DESC LIMIT 1
                     )
                 ) ELSE (
                     SELECT e.id
                     FROM events e INDEXED BY events_by_run_kind_seq
                     WHERE e.run_id = c.run_id AND e.kind = 'message'
                       AND json_extract(e.payload, '$.role') = 'assistant'
                     ORDER BY e.sequence DESC LIMIT 1
                 ) END
             FROM completed c
         )
         SELECT
             c.run_id,
             c.final_id,
             CASE WHEN c.final_id IS NOT NULL THEN EXISTS(
                 SELECT 1
                 FROM events e INDEXED BY events_by_run_kind_seq
                 WHERE e.run_id = c.run_id AND e.kind = 'message'
                   AND e.sequence < (SELECT fe.sequence FROM events fe WHERE fe.id = c.final_id)
                   AND json_extract(e.payload, '$.role') != 'user'
             ) ELSE 0 END
         FROM chosen c",
    )?;

    let mut reasoning_event_to_run: std::collections::BTreeMap<i64, i64> =
        std::collections::BTreeMap::new();
    let mut msg_rows = msg_stmt.query([&completed_json])?;
    while let Some(row) = msg_rows.next()? {
        let run_id: i64 = row.get(0)?;
        let final_event_id: Option<i64> = row.get(1)?;
        let prior_non_user: bool = row.get(2)?;
        let active_ms = active_by_run.get(&run_id).copied().unwrap_or(0);
        if let Some(final_id) = final_event_id
            && !prior_non_user
        {
            reasoning_event_to_run.insert(final_id, run_id);
        }
        map.insert(
            run_id,
            RunCompletion {
                active_ms,
                final_event_id,
                has_intermediate: final_event_id.is_some() && prior_non_user,
            },
        );
    }
    drop(msg_rows);
    drop(msg_stmt);

    let mut rescued_stmt = db.prepare_cached(
        "SELECT DISTINCT run_id
         FROM events INDEXED BY events_by_run_kind_seq
         WHERE run_id IN (SELECT value FROM json_each(?1))
           AND kind = 'premature_stop_gate'
           AND json_extract(payload, '$.action') = 'rescued'",
    )?;
    let rescued_runs: Vec<i64> = rescued_stmt
        .query_map([&completed_json], |row| row.get(0))?
        .collect::<rusqlite::Result<Vec<_>>>()?;
    drop(rescued_stmt);
    for run_id in rescued_runs {
        if let Some(promoted_id) = rescued_final_event_id(db, run_id)?
            && let Some(info) = map.get_mut(&run_id)
            && info.final_event_id != Some(promoted_id)
        {
            info.final_event_id = Some(promoted_id);
            info.has_intermediate = true;
            reasoning_event_to_run.insert(promoted_id, run_id);
        }
    }

    if !reasoning_event_to_run.is_empty() {
        let event_ids: Vec<i64> = reasoning_event_to_run.keys().copied().collect();
        let event_ids_json = serde_json::to_string(&event_ids)?;
        let mut reason_stmt = db.prepare_cached(
            "SELECT id, payload
             FROM events
             WHERE id IN (SELECT value FROM json_each(?1))
               AND instr(payload, '\"reasoning\"') > 0",
        )?;
        let mut reason_rows = reason_stmt.query([&event_ids_json])?;
        while let Some(row) = reason_rows.next()? {
            let event_id: i64 = row.get(0)?;
            let payload: String = row.get(1)?;
            if serde_json::from_str::<Message>(&payload).is_ok_and(|msg| {
                msg.content.iter().any(
                    |part| matches!(part, Content::Reasoning { text } if !text.trim().is_empty()),
                )
            }) && let Some(&run_id) = reasoning_event_to_run.get(&event_id)
                && let Some(info) = map.get_mut(&run_id)
            {
                info.has_intermediate = true;
            }
        }
    }

    Ok(map)
}

fn run_completion(db: &Connection, run_id: i64) -> Result<Option<RunCompletion>> {
    let status: Option<String> = db
        .prepare_cached("SELECT status FROM runs WHERE id=?1")?
        .query_row([run_id], |row| row.get(0))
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

    let gate_exhausted: bool = db
        .prepare_cached(
            "SELECT EXISTS(
                 SELECT 1
                 FROM events INDEXED BY events_by_run_kind_seq
                 WHERE run_id=?1 AND kind='premature_stop_gate'
                   AND json_extract(payload, '$.action') = 'accepted'
                   AND json_extract(payload, '$.reason') = 'budget_exhausted'
             )",
        )?
        .query_row([run_id], |row| row.get(0))?;

    let final_event_id: Option<i64> = if gate_exhausted {
        db.prepare_cached(
            "SELECT e.id
             FROM events e INDEXED BY events_by_run_kind_seq
             WHERE e.run_id=?1 AND e.kind='message'
               AND json_extract(e.payload, '$.role') = 'assistant'
               AND e.sequence > COALESCE((
                   SELECT MAX(p.sequence)
                   FROM events p INDEXED BY events_by_run_kind_seq
                   WHERE p.run_id=?1 AND p.kind='message'
                     AND json_extract(p.payload, '$.role') IN ('user', 'tool')
               ), -1)
             ORDER BY e.sequence ASC LIMIT 1",
        )?
        .query_row([run_id], |row| row.get(0))
        .optional()?
    } else {
        None
    };

    let final_event_id = match final_event_id {
        Some(id) => Some(id),
        None => match rescued_final_event_id(db, run_id)? {
            Some(id) => Some(id),
            None => db
                .prepare_cached(
                    "SELECT id
                     FROM events INDEXED BY events_by_run_kind_seq
                     WHERE run_id=?1 AND kind='message'
                       AND json_extract(payload, '$.role') = 'assistant'
                     ORDER BY sequence DESC LIMIT 1",
                )?
                .query_row([run_id], |row| row.get(0))
                .optional()?,
        },
    };

    let has_intermediate = match final_event_id {
        Some(final_id) => {
            let prior_non_user: bool = db
                .prepare_cached(
                    "SELECT EXISTS(
                         SELECT 1
                         FROM events INDEXED BY events_by_run_kind_seq
                         WHERE run_id=?1 AND kind='message'
                           AND sequence < (SELECT sequence FROM events WHERE id = ?2)
                           AND json_extract(payload, '$.role') != 'user'
                     )",
                )?
                .query_row(params![run_id, final_id], |row| row.get(0))?;
            if prior_non_user {
                true
            } else if let Some(payload) = db
                .prepare_cached(
                    "SELECT payload FROM events WHERE id=?1 AND instr(payload, '\"reasoning\"') > 0",
                )?
                .query_row([final_id], |row| row.get::<_, String>(0))
                .optional()?
            {
                serde_json::from_str::<Message>(&payload).is_ok_and(|msg| {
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

fn rescued_final_event_id(db: &Connection, run_id: i64) -> Result<Option<i64>> {
    let mut stmt = db.prepare_cached(
        "SELECT id, sequence, kind, payload
         FROM events INDEXED BY events_by_run_kind_seq
         WHERE run_id = ?1 AND kind IN ('premature_stop_gate', 'message')
         ORDER BY sequence ASC",
    )?;
    let mut rows = stmt.query([run_id])?;
    let mut last_rescued_seq: Option<i64> = None;
    let mut candidate: Option<(usize, i64)> = None;
    let mut messages: Vec<(i64, i64, Message)> = Vec::new();
    let mut internal_calls: std::collections::HashSet<String> = std::collections::HashSet::new();
    while let Some(row) = rows.next()? {
        let id: i64 = row.get(0)?;
        let seq: i64 = row.get(1)?;
        let kind: String = row.get(2)?;
        let payload: String = row.get(3)?;
        if kind == "premature_stop_gate" {
            if let Ok(value) = serde_json::from_str::<Value>(&payload)
                && value["action"] == "rescued"
            {
                last_rescued_seq = Some(seq);
            }
            continue;
        }
        let Ok(msg) = serde_json::from_str::<Message>(&payload) else {
            continue;
        };
        for part in &msg.content {
            if let Content::ToolCall(call) = part
                && matches!(
                    call.name.as_str(),
                    optimal_core::planning::MANAGE_TASKS_TOOL
                        | optimal_core::planning::SUBMIT_PLAN_TOOL
                        | optimal_core::questions::ASK_USER
                )
            {
                internal_calls.insert(call.id.clone());
            }
        }
        let idx = messages.len();
        if last_rescued_seq.is_some()
            && msg.role == Role::Assistant
            && msg.metadata.finish_reason == Some(optimal_core::model::FinishReason::Stop)
            && !msg
                .content
                .iter()
                .any(|part| matches!(part, Content::ToolCall(_)))
            && msg
                .content
                .iter()
                .any(|part| matches!(part, Content::Text { text } if !text.trim().is_empty()))
        {
            candidate = Some((idx, id));
        }
        messages.push((id, seq, msg));
    }
    let Some((candidate_idx, candidate_id)) = candidate else {
        return Ok(None);
    };
    let only_internal_after = messages[candidate_idx + 1..].iter().all(|(_, _, msg)| {
        msg.content.iter().all(|part| match part {
            Content::ToolCall(call) => matches!(
                call.name.as_str(),
                optimal_core::planning::MANAGE_TASKS_TOOL
                    | optimal_core::planning::SUBMIT_PLAN_TOOL
                    | optimal_core::questions::ASK_USER
            ),
            Content::ToolResult { call_id, .. } => internal_calls.contains(call_id.as_str()),
            _ => true,
        })
    });
    if !only_internal_after {
        return Ok(None);
    }
    let had_internal_follow_up = messages[candidate_idx + 1..].iter().any(|(_, _, msg)| {
        msg.content
            .iter()
            .any(|part| matches!(part, Content::ToolCall(_) | Content::ToolResult { .. }))
    });
    Ok(had_internal_follow_up.then_some(candidate_id))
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
            optimal_core::presentation::diff::archive(result);
        }
    }
}

fn state(db: &Connection, branch: i64) -> Result<HistoryState> {
    let mut state = HistoryState {
        pending_questions: journal::question_cards(db, branch, 0, i64::MAX, true)?,
        ..HistoryState::default()
    };
    let last_run: Option<(i64, Option<String>)> = db
        .prepare_cached(
            "SELECT id,json_extract(spec,'$.model') FROM runs WHERE branch_id=? ORDER BY id DESC LIMIT 1",
        )?
        .query_row([branch], |row| Ok((row.get(0)?, row.get(1)?)))
        .optional()?;
    if let Some((run, model)) = last_run {
        state.run_model = model;
        if let Some((payload, undone, status)) = db
            .prepare_cached(
                "SELECT summary_json, undone, execution_status
                 FROM run_checkpoints
                 WHERE branch_id = ?1 AND run_id = ?2",
            )?
            .query_row(params![branch, run], |row| {
                Ok((
                    row.get::<_, String>(0)?,
                    row.get::<_, i64>(1)? != 0,
                    row.get::<_, String>(2)?,
                ))
            })
            .optional()?
        {
            let mut summary: optimal_core::presentation::diff::RunEditSummary =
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
    let mut local_stmt = db.prepare_cached(
        "SELECT tag, kind, payload, model FROM (
             SELECT 'status' AS tag, h.kind, e.payload, NULL AS model
             FROM desktop_history_events h JOIN events e ON e.id=h.event_id
             WHERE h.branch_id=?1 AND h.origin=?1 AND h.summary='status'
             ORDER BY h.sequence DESC LIMIT 1
         )
         UNION ALL
         SELECT tag, kind, payload, model FROM (
             SELECT 'context' AS tag, h.kind, e.payload, json_extract(r.spec,'$.model') AS model
             FROM desktop_history_events h JOIN events e ON e.id=h.event_id JOIN runs r ON r.id=e.run_id
             WHERE h.branch_id=?1 AND h.origin=?1 AND h.summary='context'
             ORDER BY h.sequence DESC LIMIT 1
         )
         UNION ALL
         SELECT tag, kind, payload, model FROM (
             SELECT 'decision' AS tag, h.kind, e.payload, NULL AS model
             FROM desktop_history_events h JOIN events e ON e.id=h.event_id
             WHERE h.branch_id=?1 AND h.origin=?1 AND h.summary='decision'
             ORDER BY h.sequence DESC LIMIT 1
         )",
    )?;
    let mut local_rows = local_stmt.query([branch])?;
    while let Some(row) = local_rows.next()? {
        let tag: String = row.get(0)?;
        let kind: String = row.get(1)?;
        let payload: String = row.get(2)?;
        let model: Option<String> = row.get(3)?;
        match tag.as_str() {
            "status" => {
                state.durable_status = match kind.as_str() {
                    "run_finished" => serde_json::from_str::<Value>(&payload)?
                        .as_str()
                        .map(str::to_owned),
                    "run_waiting_for_resume" => Some(
                        if serde_json::from_str::<Value>(&payload)?["questions"] == true {
                            crate::protocol::desktop::QUESTION_CONTINUATION_STATUS
                        } else {
                            crate::protocol::desktop::APPROVAL_CONTINUATION_STATUS
                        }
                        .into(),
                    ),
                    _ => Some("running".into()),
                };
            }
            "context" => {
                state.prompt_context =
                    PromptContext::from_attempt(&serde_json::from_str(&payload)?, model);
            }
            "decision" => {
                #[derive(Deserialize)]
                struct Recorded {
                    id: i64,
                    decision: Decision,
                }
                let decision: Recorded = serde_json::from_str(&payload)?;
                state.latest_decision = Some((decision.id, decision.decision));
            }
            _ => {}
        }
    }
    let (diff_seq, diff_event_id, diff_artifact, retired_preview): (
        Option<i64>,
        Option<i64>,
        Option<String>,
        Option<i64>,
    ) = db
        .prepare_cached(
            "SELECT
                 (SELECT sequence FROM desktop_history_events
                  WHERE branch_id=?1 AND summary='diff_message' ORDER BY sequence DESC LIMIT 1),
                 (SELECT event_id FROM desktop_history_events
                  WHERE branch_id=?1 AND summary='diff_message' ORDER BY sequence DESC LIMIT 1),
                 (SELECT json_extract(e.payload,'$.artifacts.diff')
                  FROM desktop_history_events h JOIN events e ON e.id=h.event_id
                  WHERE h.branch_id=?1 AND h.summary='diff_artifact' ORDER BY h.sequence DESC LIMIT 1),
                 (SELECT retired FROM desktop_history_events
                  WHERE branch_id=?1 AND retired IS NOT NULL ORDER BY retired DESC LIMIT 1)",
        )?
        .query_row([branch], |row| {
            Ok((row.get(0)?, row.get(1)?, row.get(2)?, row.get(3)?))
        })?;
    state.latest_diff = diff_seq.zip(diff_event_id);
    state.diff_artifact = diff_artifact;
    state.retired_preview = retired_preview.unwrap_or_default();
    state.active_plan = load_active_plan(db, branch)?;
    state.subagents = super::subagents::branch_children(db, branch)?;
    Ok(state)
}

fn load_task_lists_in_range(
    db: &Connection,
    branch: i64,
    min_seq: i64,
    max_seq: i64,
) -> Result<Vec<optimal_core::planning::TaskList>> {
    use optimal_core::planning::{TaskItem, TaskList, TaskStatus};

    if min_seq > max_seq {
        return Ok(Vec::new());
    }
    let mut stmt = db.prepare_cached(
        "SELECT tl.id, tl.run_id, tl.created_sequence, tl.last_sequence, tl.phase,
                tl.created_at_ms, tl.updated_at_ms,
                ti.id, ti.position, ti.description, ti.status, ti.failure_reason,
                ti.created_at_ms, ti.updated_at_ms
         FROM task_lists tl
         LEFT JOIN task_items ti ON ti.branch_id = tl.branch_id AND ti.list_id = tl.id
         WHERE tl.branch_id = ?1 AND tl.created_sequence >= ?2 AND tl.created_sequence <= ?3
         ORDER BY tl.created_sequence ASC, ti.position ASC",
    )?;
    let mut rows = stmt.query(params![branch, min_seq, max_seq])?;
    let mut lists: Vec<TaskList> = Vec::new();
    while let Some(row) = rows.next()? {
        let list_id: String = row.get(0)?;
        if lists.last().is_none_or(|last| last.id != list_id) {
            lists.push(TaskList {
                id: list_id,
                run_id: row.get(1)?,
                created_sequence: row.get(2)?,
                last_sequence: row.get(3)?,
                phase: row.get(4)?,
                created_at_ms: row.get(5)?,
                updated_at_ms: row.get(6)?,
                tasks: Vec::new(),
            });
        }
        if let Some(item_id) = row.get::<_, Option<String>>(7)? {
            let status_str: String = row.get(10)?;
            let status = TaskStatus::parse(&status_str)
                .ok_or_else(|| error("invalid stored task status"))?;
            lists.last_mut().expect("pushed list").tasks.push(TaskItem {
                id: item_id,
                position: usize::try_from(row.get::<_, i64>(8)?).unwrap_or(0),
                description: row.get(9)?,
                status,
                failure_reason: row.get(11)?,
                created_at_ms: row.get(12)?,
                updated_at_ms: row.get(13)?,
            });
        }
    }
    Ok(lists)
}

fn load_plans_in_range(
    db: &Connection,
    branch: i64,
    min_seq: i64,
    max_seq: i64,
) -> Result<Vec<optimal_core::planning::ImplementationPlan>> {
    use optimal_core::planning::{ImplementationPlan, PlanStatus};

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
) -> Result<Option<optimal_core::planning::ImplementationPlan>> {
    use optimal_core::planning::{ImplementationPlan, PlanStatus};

    db.prepare_cached(
        "SELECT id, run_id, created_sequence, last_sequence, title, content_artifact,
                status, feedback, created_at_ms, updated_at_ms
         FROM implementation_plans INDEXED BY implementation_plans_awaiting
         WHERE branch_id = ?1 AND status = 'awaiting_approval'
         ORDER BY created_sequence DESC LIMIT 1",
    )?
    .query_row([branch], |row| {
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
    })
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

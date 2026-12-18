use super::*;
use optimal_core::questions::{ASK_USER, Answers, QuestionCard, QuestionForm, QuestionStatus};
use optimal_core::{model::Content, session::tool_message};
use rusqlite::Transaction;
use serde_json::json;
use sha2::{Digest, Sha256};

#[cfg(test)]
mod tests;

fn immediate(db: &mut Connection) -> Result<Transaction<'_>> {
    Ok(db.transaction_with_behavior(TransactionBehavior::Immediate)?)
}

#[derive(Clone, Copy)]
pub(super) struct Run {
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
             SELECT session_id,?1,head,?2,?3,?4 FROM branches WHERE id=?5",
        )?
        .insert(params![run.id, sequence, kind, payload_json, run.branch])?;
    db.prepare_cached("UPDATE branches SET head=?1 WHERE id=?2")?
        .execute(params![id, run.branch])?;
    Ok(id)
}

pub(super) struct EventBatch {
    run: Run,
    session_id: i64,
    head: Option<i64>,
    next_sequence: i64,
    dirty: bool,
}

impl EventBatch {
    pub(super) fn open(db: &Connection, run: Run) -> Result<Self> {
        let (session_id, head, next_sequence): (i64, Option<i64>, i64) = db
            .prepare_cached(
                "SELECT b.session_id, b.head, s.next_sequence
                 FROM branches b JOIN sessions s ON s.id=b.session_id
                 WHERE b.id=?1",
            )?
            .query_row([run.branch], |row| {
                Ok((row.get(0)?, row.get(1)?, row.get(2)?))
            })?;
        Ok(Self {
            run,
            session_id,
            head,
            next_sequence,
            dirty: false,
        })
    }

    pub(super) fn next_sequence(&self) -> i64 {
        self.next_sequence
    }

    pub(super) fn push(
        &mut self,
        db: &Connection,
        kind: &str,
        payload: &impl Serialize,
    ) -> Result<i64> {
        self.push_raw(db, kind, &serde_json::to_string(payload)?)
    }

    pub(super) fn push_raw(
        &mut self,
        db: &Connection,
        kind: &str,
        payload_json: &str,
    ) -> Result<i64> {
        let seq = self.next_sequence;
        let id = db
            .prepare_cached(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload)
                 VALUES (?1,?2,?3,?4,?5,?6)",
            )?
            .insert(params![
                self.session_id,
                self.run.id,
                self.head,
                seq,
                kind,
                payload_json
            ])?;
        self.head = Some(id);
        self.next_sequence = seq + 1;
        self.dirty = true;
        Ok(id)
    }

    pub(super) fn finish(self, db: &Connection) -> Result<()> {
        if self.dirty {
            db.prepare_cached("UPDATE sessions SET next_sequence=?1 WHERE id=?2")?
                .execute(params![self.next_sequence, self.session_id])?;
            db.prepare_cached("UPDATE branches SET head=?1 WHERE id=?2")?
                .execute(params![self.head, self.run.branch])?;
        }
        Ok(())
    }
}

mod runs;
pub(super) use runs::*;
mod tools;
pub(super) use tools::*;
mod questions;
pub(super) use questions::*;
mod approvals;
pub(super) use approvals::*;
mod recovery;
pub(super) use recovery::*;
#[cfg(feature = "service")]
mod undo;
#[cfg(feature = "service")]
pub(super) use undo::*;
mod tasks;
pub(super) use tasks::*;
mod plans;
pub(super) use plans::*;

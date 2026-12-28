use super::*;
use optimal_core::subagent::Settings;

#[derive(Clone)]
pub(crate) struct ChildRecord {
    pub key: SessionKey,
    pub name: String,
    pub settings: Settings,
    pub state: String,
    pub result: Option<Value>,
}

impl Database {
    pub(crate) async fn children(&self, parent: SessionKey) -> Result<Vec<ChildRecord>> {
        self.read_work(move |db| {
            let id = branch_id(db, &parent.session, &parent.branch)?;
            let mut query = db.prepare_cached(
                "SELECT b.name,c.name,c.settings,c.state,c.result FROM subagents c
                 JOIN branches b ON b.id=c.branch_id WHERE c.parent_id=? ORDER BY c.name",
            )?;
            let mut rows = query.query([id])?;
            let mut children = Vec::new();
            while let Some(row) = rows.next()? {
                let mut state: String = row.get(3)?;
                if state == "running" {
                    state = "interrupted".into();
                }
                children.push(ChildRecord {
                    key: SessionKey {
                        session: parent.session.clone(),
                        branch: row.get(0)?,
                    },
                    name: row.get(1)?,
                    settings: serde_json::from_str(&row.get::<_, String>(2)?)?,
                    state,
                    result: row
                        .get::<_, Option<String>>(4)?
                        .as_deref()
                        .map(serde_json::from_str)
                        .transpose()?,
                });
            }
            Ok(children)
        })
        .await
    }

    pub(crate) async fn start_child(
        &self,
        parent: SessionKey,
        name: String,
        settings: Settings,
    ) -> Result<ChildRecord> {
        self.work(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id = branch_id(&tx, &parent.session, &parent.branch)?;
            let existing = tx.query_row(
                "SELECT branch_id FROM subagents WHERE parent_id=?1 AND name=?2",
                params![id, name], |row| row.get::<_,i64>(0),
            ).optional()?;
            let encoded = serde_json::to_string(&settings)?;
            let child = if let Some(child) = existing {
                tx.execute("UPDATE subagents SET settings=?1,state='running',result=NULL WHERE branch_id=?2",params![encoded,child])?;
                child
            } else {
                let child = tx.query_row(
                    "INSERT INTO branches(session_id,name)
                     SELECT session_id,char(31)||hex(randomblob(16)) FROM branches WHERE id=? RETURNING id",
                    [id], |row| row.get::<_,i64>(0),
                )?;
                tx.execute("INSERT INTO subagents(branch_id,parent_id,name,settings,state) VALUES (?1,?2,?3,?4,'running')",
                    params![child,id,name,encoded])?;
                child
            };
            let branch = tx.query_row("SELECT name FROM branches WHERE id=?", [child], |row| row.get(0))?;
            tx.commit()?;
            Ok(ChildRecord {
                key: SessionKey {session: parent.session, branch},
                name, settings, state: "running".into(), result: None,
            })
        }).await
    }

    pub(crate) async fn save_child(&self, child: ChildRecord) -> Result<()> {
        self.work(move |db| {
            let id = branch_id(db, &child.key.session, &child.key.branch)?;
            let changed = db.execute(
                "UPDATE subagents SET settings=?1,state=?2,result=?3 WHERE branch_id=?4",
                params![
                    serde_json::to_string(&child.settings)?,
                    child.state,
                    child.result.map(|v| v.to_string()),
                    id
                ],
            )?;
            if changed != 1 {
                return Err(error("subagent is no longer attached"));
            }
            Ok(())
        })
        .await
    }

    pub(crate) async fn close_child(&self, key: SessionKey) -> Result<()> {
        self.work(move |db| {
            let id = branch_id(db, &key.session, &key.branch)?;
            db.execute(
                "WITH RECURSIVE closed(id) AS (
                    VALUES(?1) UNION ALL SELECT branch_id FROM subagents JOIN closed ON parent_id=closed.id
                 ) DELETE FROM subagents WHERE branch_id IN (SELECT id FROM closed)", [id],
            )?;
            Ok(())
        }).await
    }
}

pub(crate) fn branch_children(
    db: &Connection,
    parent: i64,
) -> Result<Vec<crate::protocol::desktop::SubagentSummary>> {
    let mut query = db.prepare_cached(
        "SELECT s.name, b.name, c.name, json_extract(c.settings, '$.model'), c.state,
                json_extract(c.result, '$.duration_ms')
         FROM subagents c
         JOIN branches b ON b.id = c.branch_id
         JOIN sessions s ON s.id = b.session_id
         WHERE c.parent_id = ?1
         ORDER BY c.name",
    )?;
    let mut rows = query.query([parent])?;
    let mut children = Vec::new();
    while let Some(row) = rows.next()? {
        let mut state: String = row.get(4)?;
        if state == "running" {
            state = "interrupted".into();
        }
        children.push(crate::protocol::desktop::SubagentSummary {
            key: SessionKey {
                session: row.get(0)?,
                branch: row.get(1)?,
            },
            name: row.get(2)?,
            model: row.get::<_, Option<String>>(3)?.unwrap_or_default(),
            state,
            duration_ms: row.get::<_, Option<i64>>(5)?.map(|v| v.max(0) as u64),
            started_at_ms: None,
        });
    }
    Ok(children)
}

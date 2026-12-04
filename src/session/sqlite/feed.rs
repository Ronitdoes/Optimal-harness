use super::*;

#[cfg(test)]
mod deletion_tests {
    use super::*;

    #[tokio::test]
    async fn deleting_a_session_removes_its_branches_and_preserves_shared_artifacts() {
        let dir = tempfile::tempdir().unwrap();
        let db = Database::open(dir.path().join("delete.sqlite"))
            .await
            .unwrap();
        db.work(|db| {
            db.execute_batch("
                INSERT INTO sessions(id,name) VALUES (1,'remove'),(2,'keep');
                INSERT INTO branches(id,session_id,name) VALUES (1,1,'main'),(2,1,'fork'),(3,2,'main');
                INSERT INTO runs(id,branch_id,spec,status) VALUES (1,1,'{}','completed'),(2,3,'{}','completed');
                INSERT INTO events(id,session_id,run_id,sequence,kind,payload) VALUES
                    (1,1,1,1,'run_started','{}'),(2,1,1,2,'run_finished','{}'),(3,2,2,1,'run_started','{}');
                UPDATE branches SET head=2 WHERE session_id=1;
                UPDATE branches SET head=3 WHERE session_id=2;
                INSERT INTO desktop_sessions VALUES (1,'{}');
                INSERT INTO batches(id,run_id,assistant,closed) VALUES (1,1,'{}',1);
                INSERT INTO tool_calls(id,batch_id,position,binding,manual,state) VALUES (1,1,0,'{}',1,'approved');
                INSERT INTO permissions VALUES (1,'allow',1);
                INSERT INTO usage(event_id,prompt_tokens,completion_tokens,total_tokens) VALUES (1,'1','1','2');
                INSERT INTO compactions VALUES (2,1);
                INSERT INTO artifacts VALUES ('shared',x'01'),('private',x'02');
                INSERT INTO artifact_refs VALUES (1,'patch','shared'),(2,'patch','private'),(3,'patch','shared');
            ")?;
            Ok(())
        }).await.unwrap();

        let lease = db.take_owner().await.unwrap();
        assert!(db.delete_session("remove").await.is_err());
        drop(lease);
        db.delete_session("remove").await.unwrap();
        db.delete_session("remove").await.unwrap();
        let entries = db.navigation().await.unwrap();
        assert_eq!(entries.len(), 1);
        assert_eq!(entries[0].key.session, "keep");
        assert_eq!(db.artifact("shared").await.unwrap(), Some(vec![1]));
        assert_eq!(db.artifact("private").await.unwrap(), None);
        db.work(|db| {
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM events", [], |row| row
                    .get::<_, i64>(0))?,
                1
            );
            assert!(db.execute("DELETE FROM events WHERE id=3", []).is_err());
            assert_eq!(
                db.query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |row| {
                    row.get::<_, i64>(0)
                })?,
                0
            );
            Ok(())
        })
        .await
        .unwrap();
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct SessionKey {
    pub session: String,
    pub branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfig {
    pub workspace: String,
    pub model: String,
    #[serde(
        default = "default_provider",
        skip_serializing_if = "is_default_provider"
    )]
    pub provider: String,
    #[serde(default)]
    pub tokens: crate::model::TokenLimits,
    #[serde(
        default,
        skip_serializing_if = "crate::model::ReasoningSetting::is_auto"
    )]
    pub reasoning: crate::model::ReasoningSetting,
    pub allow_write: bool,
    pub allow_shell: bool,
    #[serde(default)]
    pub full_control: bool,
    pub protected: Vec<String>,
}

fn default_provider() -> String {
    "openrouter".into()
}

fn is_default_provider(provider: &String) -> bool {
    provider == "openrouter"
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEntry {
    pub key: SessionKey,
    pub config: Option<SessionConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub active: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct FeedHead {
    pub through: i64,
    head: Option<i64>,
}

impl Database {
    pub async fn delete_session(&self, session: &str) -> Result<()> {
        validate_name(session)?;
        let lease = Arc::new(self.take_owner().await?);
        self.delete_session_with_lease(session, lease).await
    }

    pub(crate) async fn delete_session_with_lease(
        &self,
        session: &str,
        lease: Arc<File>,
    ) -> Result<()> {
        validate_name(session)?;
        let session = session.to_owned();
        self.work(move |db| {
            let _lease = lease;
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            let id: Option<i64> = tx
                .query_row("SELECT id FROM sessions WHERE name=?", [&session], |row| row.get(0))
                .optional()?;
            let Some(id) = id else { return Ok(()) };
            // A session's events, branch heads and runs can reference each other.
            tx.execute_batch("PRAGMA defer_foreign_keys=ON;")?;
            for statement in [
                "DELETE FROM desktop_history_events WHERE branch_id IN (SELECT id FROM branches WHERE session_id=?1)",
                "DELETE FROM task_items WHERE branch_id IN (SELECT id FROM branches WHERE session_id=?1)",
                "DELETE FROM task_lists WHERE session_id=?1",
                "DELETE FROM run_plans WHERE run_id IN (SELECT runs.id FROM runs JOIN branches ON branches.id=runs.branch_id WHERE session_id=?1)",
                "DELETE FROM run_checkpoints WHERE session_id=?1",
                "DELETE FROM artifacts WHERE (digest IN (
                    SELECT digest FROM artifact_refs JOIN events ON events.id=artifact_refs.event_id
                    WHERE session_id=?1
                ) OR digest IN (
                    SELECT digest FROM run_baselines JOIN runs ON runs.id=run_baselines.run_id
                    JOIN branches ON branches.id=runs.branch_id WHERE session_id=?1 AND digest IS NOT NULL
                ) OR digest IN (
                    SELECT content_artifact FROM implementation_plans WHERE session_id=?1
                )) AND NOT EXISTS (
                    SELECT 1 FROM artifact_refs JOIN events ON events.id=artifact_refs.event_id
                    WHERE artifact_refs.digest=artifacts.digest AND session_id<>?1
                ) AND NOT EXISTS (
                    SELECT 1 FROM run_baselines JOIN runs ON runs.id=run_baselines.run_id
                    JOIN branches ON branches.id=runs.branch_id
                    WHERE run_baselines.digest=artifacts.digest AND session_id<>?1
                ) AND NOT EXISTS (
                    SELECT 1 FROM implementation_plans
                    WHERE implementation_plans.content_artifact=artifacts.digest AND session_id<>?1
                )",
                "DELETE FROM implementation_plans WHERE session_id=?1",
                "DELETE FROM run_baselines WHERE run_id IN (
                    SELECT runs.id FROM runs JOIN branches ON branches.id=runs.branch_id WHERE session_id=?1
                )",
                "DELETE FROM artifact_refs WHERE event_id IN (SELECT id FROM events WHERE session_id=?1)",
                "DELETE FROM compactions WHERE event_id IN (SELECT id FROM events WHERE session_id=?1)",
                "DELETE FROM usage WHERE event_id IN (SELECT id FROM events WHERE session_id=?1)",
                "DELETE FROM permissions WHERE event_id IN (SELECT id FROM events WHERE session_id=?1)",
                "DELETE FROM tool_calls WHERE batch_id IN (
                    SELECT batches.id FROM batches JOIN runs ON runs.id=batches.run_id
                    JOIN branches ON branches.id=runs.branch_id WHERE session_id=?1
                )",
                "DELETE FROM batches WHERE run_id IN (
                    SELECT runs.id FROM runs JOIN branches ON branches.id=runs.branch_id WHERE session_id=?1
                )",
                "DELETE FROM runs WHERE branch_id IN (SELECT id FROM branches WHERE session_id=?1)",
                "DELETE FROM branches WHERE session_id=?1",
                "DELETE FROM desktop_sessions WHERE session_id=?1",
            ] {
                tx.execute(statement, [id])?;
            }
            // Relax immutability only inside this transaction and restore the original guard.
            let guard: String = tx.query_row(
                "SELECT sql FROM sqlite_schema WHERE type='trigger' AND name='immutable_event_delete'",
                [],
                |row| row.get(0),
            )?;
            tx.execute_batch("DROP TRIGGER immutable_event_delete;")?;
            tx.execute("DELETE FROM events WHERE session_id=?", [id])?;
            tx.execute_batch(&guard)?;
            tx.execute("DELETE FROM sessions WHERE id=?", [id])?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn configure(&self, session: &str, config: SessionConfig) -> Result<()> {
        validate_name(session)?;
        let session = session.to_owned();
        self.work(move |db| {
            let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
            tx.execute(
                "INSERT OR IGNORE INTO sessions(name) VALUES (?)",
                [&session],
            )?;
            let id: i64 =
                tx.query_row("SELECT id FROM sessions WHERE name=?", [&session], |row| {
                    row.get(0)
                })?;
            let saved = tx
                .query_row(
                    "SELECT config FROM desktop_sessions WHERE session_id=?",
                    [id],
                    |row| row.get::<_, String>(0),
                )
                .optional()?;
            if let Some(saved) = saved {
                let saved: SessionConfig = serde_json::from_str(&saved)?;
                if saved.workspace != config.workspace {
                    return Err(error("this session already belongs to another workspace"));
                }
                if saved != config && tx.query_row(
                    "SELECT EXISTS(SELECT 1 FROM user_questions q JOIN runs r ON r.id=q.run_id
                     JOIN branches b ON b.id=q.branch_id JOIN tool_calls c ON c.id=q.id
                     JOIN batches a ON a.id=c.batch_id WHERE b.session_id=? AND a.closed=0
                     AND r.status IN ('active','waiting'))", [id], |row| row.get::<_,bool>(0),
                )? {
                    return Err(error("Finish or cancel the pending questions before changing chat settings."));
                }
            }
            tx.execute(
                "INSERT OR IGNORE INTO branches(session_id,name) VALUES (?,'main')",
                [id],
            )?;
            tx.execute(
                "INSERT INTO desktop_sessions VALUES (?1,?2) ON CONFLICT(session_id)
                DO UPDATE SET config=excluded.config",
                params![id, serde_json::to_string(&config)?],
            )?;
            tx.commit()?;
            Ok(())
        })
        .await
    }

    pub async fn navigation(&self) -> Result<Vec<SessionEntry>> {
        self.work(|db| {
            let mut query = db.prepare("SELECT s.name,b.name,d.config,
                CASE WHEN s.name LIKE 'chat-auto-%' THEN (
                    SELECT substr(json_extract(e.payload,'$.content[0].text'),1,160) FROM events e
                    WHERE e.session_id=s.id AND e.kind='message' AND json_extract(e.payload,'$.role')='user'
                    ORDER BY e.sequence LIMIT 1
                ) END,
                EXISTS(SELECT 1 FROM runs r WHERE r.branch_id=b.id AND r.status IN ('active','waiting'))
                FROM sessions s
                JOIN branches b ON b.session_id=s.id LEFT JOIN desktop_sessions d ON d.session_id=s.id
                WHERE s.name NOT LIKE 'chat-auto-%' OR EXISTS (
                    SELECT 1 FROM events e WHERE e.session_id=s.id AND e.kind='message'
                    AND json_extract(e.payload,'$.role')='user'
                )
                ORDER BY s.id DESC, b.id LIMIT 500")?;
            let mut rows = query.query([])?;
            let mut entries = Vec::new();
            while let Some(row) = rows.next()? {
                let config: Option<String> = row.get(2)?;
                let prompt: Option<String> = row.get(3)?;
                entries.push(SessionEntry {
                    key: SessionKey { session: row.get(0)?, branch: row.get(1)? },
                    config: config.as_deref().map(serde_json::from_str).transpose()?,
                    title: prompt.map(|text| {
                        text.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(64).collect()
                    }).filter(|title: &String| !title.is_empty()),
                    active: row.get(4)?,
                });
            }
            Ok(entries)
        }).await
    }

    pub async fn configuration(&self, key: &SessionKey) -> Result<SessionConfig> {
        let key = key.clone();
        self.work(move |db| {
            let config: String = db
                .query_row(
                    "SELECT d.config FROM desktop_sessions d JOIN sessions s ON s.id=d.session_id
                JOIN branches b ON b.session_id=s.id WHERE s.name=?1 AND b.name=?2",
                    params![key.session, key.branch],
                    |row| row.get(0),
                )
                .optional()?
                .ok_or_else(|| error("configure this session's workspace and model first"))?;
            Ok(serde_json::from_str(&config)?)
        })
        .await
    }

    /// A fixed branch ancestor and journal high-water mark from one SQLite read.
    pub async fn feed_head(&self, key: &SessionKey) -> Result<FeedHead> {
        self.find_feed_head(key)
            .await?
            .ok_or_else(|| error("session branch was not found"))
    }

    pub(crate) async fn find_feed_head(&self, key: &SessionKey) -> Result<Option<FeedHead>> {
        let key = key.clone();
        self.work(move |db| {
            Ok(db
                .query_row(
                    "SELECT s.next_sequence-1, b.head FROM sessions s JOIN branches b
                ON b.session_id=s.id WHERE s.name=?1 AND b.name=?2",
                    params![key.session, key.branch],
                    |row| {
                        Ok(FeedHead {
                            through: row.get(0)?,
                            head: row.get(1)?,
                        })
                    },
                )
                .optional()?)
        })
        .await
    }

    pub async fn feed_page(&self, session: &str, head: FeedHead, after: i64) -> Result<Vec<Event>> {
        let session = session.to_owned();
        self.work(move |db| {
            let mut query = db.prepare(
                "WITH RECURSIVE trail(id,parent_id,sequence) AS (
                SELECT events.id,parent_id,sequence FROM events JOIN sessions ON sessions.id=events.session_id
                    WHERE events.id=?1 AND sequence>?2 AND sessions.name=?3
                UNION ALL SELECT e.id,e.parent_id,e.sequence FROM events e
                    JOIN trail t ON e.id=t.parent_id WHERE e.sequence>?2
                ) SELECT e.id,e.sequence,e.run_id,b.name,e.kind,e.payload
                  FROM trail t JOIN events e ON e.id=t.id JOIN runs r ON r.id=e.run_id
                  JOIN branches b ON b.id=r.branch_id ORDER BY e.sequence LIMIT 16",
            )?;
            let mut rows = query.query(params![head.head, after, session])?;
            let mut page = Vec::new();
            while let Some(row) = rows.next()? {
                page.push(Event {
                    id: row.get(0)?,
                    sequence: row.get(1)?,
                    run_id: row.get(2)?,
                    branch: row.get(3)?,
                    kind: row.get(4)?,
                    payload: serde_json::from_str(&row.get::<_, String>(5)?)?,
                });
            }
            Ok(page)
        })
        .await
    }
}

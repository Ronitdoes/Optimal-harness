use super::*;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionKey {
    pub session: String,
    pub branch: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionConfig {
    pub workspace: String,
    pub model: String,
    #[serde(default)]
    pub tokens: crate::model::TokenLimits,
    pub allow_write: bool,
    pub allow_shell: bool,
    #[serde(default)]
    pub full_control: bool,
    pub protected: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SessionEntry {
    pub key: SessionKey,
    pub config: Option<SessionConfig>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub title: Option<String>,
}

#[derive(Debug, Clone, Copy)]
pub struct FeedHead {
    pub through: i64,
    head: Option<i64>,
}

impl Database {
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
                ) END FROM sessions s
                JOIN branches b ON b.session_id=s.id LEFT JOIN desktop_sessions d ON d.session_id=s.id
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
        let key = key.clone();
        self.work(move |db| {
            db.query_row(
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
            .optional()?
            .ok_or_else(|| error("session branch was not found"))
        })
        .await
    }

    pub async fn feed_page(&self, head: FeedHead, after: i64) -> Result<Vec<Event>> {
        self.work(move |db| {
            let mut query = db.prepare(
                "WITH RECURSIVE trail(id,parent_id,sequence) AS (
                SELECT id,parent_id,sequence FROM events WHERE id=?1 AND sequence>?2
                UNION ALL SELECT e.id,e.parent_id,e.sequence FROM events e
                    JOIN trail t ON e.id=t.parent_id WHERE e.sequence>?2
                ) SELECT e.id,e.sequence,e.run_id,b.name,e.kind,e.payload
                  FROM trail t JOIN events e ON e.id=t.id JOIN runs r ON r.id=e.run_id
                  JOIN branches b ON b.id=r.branch_id ORDER BY e.sequence LIMIT 16",
            )?;
            let mut rows = query.query(params![head.head, after])?;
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

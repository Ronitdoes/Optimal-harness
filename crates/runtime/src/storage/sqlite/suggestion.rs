use super::*;
use optimal_core::model::TokenUsage;

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct SuggestionUsageRecord {
    pub(crate) run_id: Option<i64>,
    pub(crate) request_id: Option<String>,
    pub(crate) provider: String,
    pub(crate) model: String,
    pub(crate) usage: Option<TokenUsage>,
    pub(crate) outcome: String,
    pub(crate) duration_ms: Option<u64>,
}

pub(super) fn record_suggestion_usage(
    db: &mut Connection,
    key: &SessionKey,
    record: &SuggestionUsageRecord,
) -> Result<()> {
    let tx = db.transaction_with_behavior(TransactionBehavior::Immediate)?;
    let ids: Option<(i64, i64)> = tx
        .prepare_cached(
            "SELECT s.id, b.id FROM sessions s
             JOIN branches b ON b.session_id = s.id
             WHERE s.name = ?1 AND b.name = ?2",
        )?
        .query_row(params![key.session, key.branch], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let Some((session_id, branch_id)) = ids else {
        return Ok(());
    };
    let (prompt, completion, total, cached, cache_creation, cost) = match &record.usage {
        Some(usage) => (
            usage.prompt_tokens.to_string(),
            usage.completion_tokens.to_string(),
            usage.total_tokens.to_string(),
            usage.cached_input_tokens.map(|v| v.to_string()),
            usage.cache_creation_tokens.map(|v| v.to_string()),
            usage.cost.as_ref().map(ToString::to_string),
        ),
        None => ("0".into(), "0".into(), "0".into(), None, None, None),
    };
    let run_id = record.run_id.filter(|&id| {
        tx.prepare_cached("SELECT 1 FROM runs WHERE id = ?1 AND branch_id = ?2")
            .and_then(|mut stmt| stmt.exists(params![id, branch_id]))
            .unwrap_or(false)
    });
    tx.prepare_cached(
        "INSERT INTO suggestion_usage(
            session_id, branch_id, run_id, request_id, provider, model,
            prompt_tokens, completion_tokens, total_tokens,
            cached_input_tokens, cache_creation_tokens, cost,
            outcome, duration_ms
        ) VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14)",
    )?
    .execute(params![
        session_id,
        branch_id,
        run_id,
        record.request_id,
        record.provider,
        record.model,
        prompt,
        completion,
        total,
        cached,
        cache_creation,
        cost,
        record.outcome,
        record.duration_ms.and_then(|ms| i64::try_from(ms).ok()),
    ])?;
    tx.commit()?;
    Ok(())
}

#[cfg(test)]
pub(super) fn suggestion_usage_for_session(
    db: &Connection,
    session: &str,
) -> Result<Vec<SuggestionUsageRecord>> {
    let mut stmt = db.prepare_cached(
        "SELECT u.run_id, u.request_id, u.provider, u.model,
                u.prompt_tokens, u.completion_tokens, u.total_tokens,
                u.cached_input_tokens, u.cache_creation_tokens, u.cost,
                u.outcome, u.duration_ms
         FROM suggestion_usage u
         JOIN sessions s ON s.id = u.session_id
         WHERE s.name = ?1
         ORDER BY u.id",
    )?;
    let rows = stmt.query_map([session], |row| {
        let prompt_tokens: String = row.get(4)?;
        let completion_tokens: String = row.get(5)?;
        let total_tokens: String = row.get(6)?;
        let cached: Option<String> = row.get(7)?;
        let cache_creation: Option<String> = row.get(8)?;
        let cost: Option<String> = row.get(9)?;
        let duration_ms: Option<i64> = row.get(11)?;
        Ok(SuggestionUsageRecord {
            run_id: row.get(0)?,
            request_id: row.get(1)?,
            provider: row.get(2)?,
            model: row.get(3)?,
            usage: Some(TokenUsage {
                prompt_tokens: prompt_tokens.parse().unwrap_or(0),
                completion_tokens: completion_tokens.parse().unwrap_or(0),
                total_tokens: total_tokens.parse().unwrap_or(0),
                cached_input_tokens: cached.and_then(|v| v.parse().ok()),
                cache_creation_tokens: cache_creation.and_then(|v| v.parse().ok()),
                cost: cost.and_then(|v| serde_json::from_str(&v).ok()),
            }),
            outcome: row.get(10)?,
            duration_ms: duration_ms.and_then(|ms| u64::try_from(ms).ok()),
        })
    })?;
    Ok(rows.collect::<rusqlite::Result<Vec<_>>>()?)
}

pub(super) fn has_pending_decision(db: &Connection, key: &SessionKey) -> Result<bool> {
    let branch_id: Option<i64> = db
        .prepare_cached(
            "SELECT b.id FROM branches b
             JOIN sessions s ON s.id = b.session_id
             WHERE s.name = ?1 AND b.name = ?2",
        )?
        .query_row(params![key.session, key.branch], |row| row.get(0))
        .optional()?;
    let Some(branch_id) = branch_id else {
        return Ok(false);
    };
    let pending_approval: bool = db
        .prepare_cached(
            "SELECT 1 FROM tool_calls tc
             JOIN batches ba ON ba.id = tc.batch_id
             JOIN runs r ON r.id = ba.run_id
             WHERE r.branch_id = ?1 AND tc.manual = 1 AND tc.state = 'pending'
             LIMIT 1",
        )?
        .exists([branch_id])?;
    if pending_approval {
        return Ok(true);
    }
    let pending_question: bool = db
        .prepare_cached(
            "SELECT 1 FROM user_questions
             WHERE branch_id = ?1 AND status = 'pending'
             LIMIT 1",
        )?
        .exists([branch_id])?;
    if pending_question {
        return Ok(true);
    }
    let pending_plan: bool = db
        .prepare_cached(
            "SELECT 1 FROM implementation_plans
             WHERE branch_id = ?1 AND status = 'awaiting_approval'
             LIMIT 1",
        )?
        .exists([branch_id])?;
    Ok(pending_plan)
}

pub(super) fn load_branch_for_suggestion(
    db: &Connection,
    key: &SessionKey,
) -> Result<Option<(SessionConfig, journal::Projection)>> {
    let row: Option<(i64, String)> = db
        .prepare_cached(
            "SELECT b.id, d.config FROM branches b
             JOIN sessions s ON s.id = b.session_id
             JOIN desktop_sessions d ON d.session_id = s.id
             WHERE s.name = ?1 AND b.name = ?2",
        )?
        .query_row(params![key.session, key.branch], |row| {
            Ok((row.get(0)?, row.get(1)?))
        })
        .optional()?;
    let Some((branch_id, config_json)) = row else {
        return Ok(None);
    };
    let config: SessionConfig = serde_json::from_str(&config_json)?;
    let projection = journal::load_branch(db, branch_id)?;
    Ok(Some((config, projection)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn migrates_v11_fixture_to_v13_and_isolates_suggestion_usage() {
        let scratch = crate::test_scratch();
        let path = scratch.path().join("legacy_v11.sqlite");
        {
            let db = Connection::open(&path).unwrap();
            db.execute_batch(include_str!("migrations/schema_v11.sql"))
                .unwrap();
            db.pragma_update(None, "application_id", APPLICATION_ID)
                .unwrap();
            db.pragma_update(None, "user_version", 11).unwrap();
            db.execute_batch(
                r#"
                INSERT INTO sessions(id,name,next_sequence) VALUES (1,'s1',2);
                INSERT INTO branches(id,session_id,name) VALUES (1,1,'main');
                INSERT INTO runs VALUES (1,1,'{}','completed');
                INSERT INTO events(id,session_id,run_id,sequence,kind,payload)
                  VALUES (1,1,1,1,'message','{"role":"user","content":[{"type":"text","text":"hello"}]}');
                UPDATE branches SET head=1;
                INSERT INTO desktop_sessions VALUES (1,'{"workspace":"","model":"optimal/demo","allow_write":false,"allow_shell":false,"full_control":false,"protected":[]}');
                "#,
            )
            .unwrap();
        }
        let db = Database::open(&path).await.unwrap();
        let version: i64 = Connection::open(&path)
            .unwrap()
            .pragma_query_value(None, "user_version", |r| r.get(0))
            .unwrap();
        assert_eq!(version, SCHEMA_VERSION);

        let key = SessionKey {
            session: "s1".into(),
            branch: "main".into(),
        };
        assert!(!db.has_pending_decision(key.clone()).await.unwrap());
        let events_before = db.replay("s1", 0).await.unwrap().len();
        db.record_suggestion_usage(
            key.clone(),
            SuggestionUsageRecord {
                run_id: Some(1),
                request_id: Some("req-1".into()),
                provider: "openai".into(),
                model: "gpt-4o-mini".into(),
                usage: Some(TokenUsage {
                    prompt_tokens: 1000,
                    completion_tokens: 40,
                    total_tokens: 1040,
                    cached_input_tokens: Some(850),
                    cache_creation_tokens: None,
                    cost: None,
                }),
                outcome: "ok".into(),
                duration_ms: Some(320),
            },
        )
        .await
        .unwrap();
        let events_after = db.replay("s1", 0).await.unwrap().len();
        assert_eq!(events_before, events_after);
        let rows = db.suggestion_usage_for_session("s1").await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].run_id, Some(1));
        assert_eq!(rows[0].outcome, "ok");
        assert_eq!(
            rows[0].usage.as_ref().and_then(|u| u.cached_input_tokens),
            Some(850)
        );
        db.delete_session("s1").await.unwrap();
        assert!(
            db.suggestion_usage_for_session("s1")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn has_pending_decision_detects_approvals_questions_and_plans() {
        let scratch = crate::test_scratch();
        let path = scratch.path().join("decisions.sqlite");
        let db = Database::open(&path).await.unwrap();
        let key = SessionKey {
            session: "d1".into(),
            branch: "main".into(),
        };
        let config = SessionConfig {
            tokens: Default::default(),
            reasoning: Default::default(),
            workspace: String::new(),
            model: "optimal/demo".into(),
            provider: optimal_providers::default_provider(),
            allow_write: false,
            allow_shell: false,
            full_control: false,
            protected: Vec::new(),
        };
        db.configure("d1", config).await.unwrap();
        assert!(!db.has_pending_decision(key.clone()).await.unwrap());
        db.work(|conn| {
            conn.execute_batch(
                "INSERT INTO runs(id,branch_id,spec,status) VALUES (1,(SELECT id FROM branches LIMIT 1),'{}','waiting');
                 INSERT INTO batches(id,run_id,assistant,closed) VALUES (1,1,'{}',0);
                 INSERT INTO tool_calls(id,batch_id,position,binding,manual,state) VALUES (1,1,0,'{}',1,'pending');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(db.has_pending_decision(key.clone()).await.unwrap());
        db.work(|conn| {
            conn.execute_batch(
                "UPDATE tool_calls SET state='approved' WHERE id=1;
                 INSERT INTO user_questions(id,run_id,branch_id,sequence,status,card)
                   VALUES (1,1,(SELECT id FROM branches LIMIT 1),1,'pending','{}');",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(db.has_pending_decision(key.clone()).await.unwrap());
        db.work(|conn| {
            conn.execute_batch(
                "UPDATE user_questions SET status='answered' WHERE id=1;
                 INSERT INTO artifacts(digest,bytes) VALUES ('abc',X'61');
                 INSERT INTO implementation_plans(
                     id,session_id,branch_id,run_id,created_sequence,last_sequence,
                     title,content_artifact,status,created_at_ms,updated_at_ms
                 ) VALUES (
                     'p1',(SELECT id FROM sessions LIMIT 1),(SELECT id FROM branches LIMIT 1),
                     1,1,1,'Plan','abc','awaiting_approval',0,0
                 );",
            )?;
            Ok(())
        })
        .await
        .unwrap();
        assert!(db.has_pending_decision(key).await.unwrap());
    }
}

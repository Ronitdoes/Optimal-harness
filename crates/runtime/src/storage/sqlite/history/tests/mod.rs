use super::*;
use optimal_core::model::MessageMetadata;

mod benchmarks;
mod migrations_and_forks;
mod pagination;
mod run_completions;

fn key(session: &str, branch: &str) -> SessionKey {
    SessionKey {
        session: session.into(),
        branch: branch.into(),
    }
}

async fn seed(database: &Database, key: &SessionKey, count: usize, mixed: bool) {
    let key = key.clone();
    database.work(move |db| {
        let tx = db.transaction()?;
        tx.execute("INSERT INTO sessions(name,next_sequence) VALUES (?1,?2)", params![key.session, (count + 1) as i64])?;
        let session = tx.last_insert_rowid();
        tx.execute("INSERT INTO branches(session_id,name) VALUES (?1,?2)", params![session, key.branch])?;
        let branch = tx.last_insert_rowid();
        tx.execute("INSERT INTO runs(branch_id,spec,status) VALUES (?,'{\"model\":\"fixture\"}','completed')", [branch])?;
        let run = tx.last_insert_rowid();
        let mut head = None;
        let tool = "visible log row\n".repeat(3000);
        let markdown = "## Summary\n```rust\nlet x = 42;\n```\n".repeat(64);
        let mut insert = tx.prepare_cached("INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload)
            VALUES (?1,?2,?3,?4,'message',?5)")?;
        for sequence in 1..=count {
            let message = if mixed && sequence % 11 == 0 {
                Message { role: Role::Tool, metadata: MessageMetadata::default(),
                    content: vec![Content::ToolResult { call_id: format!("call-{sequence}"),
                        result: serde_json::json!({"status":"success","result":{"stdout":tool}}) }] }
            } else if mixed && sequence % 5 == 0 {
                let mut message = Message::text(Role::Assistant, markdown.clone());
                message.content.push(Content::Reasoning { text: "reasoning ".repeat(60) });
                message
            } else {
                Message::text(Role::User, format!("History message {sequence}"))
            };
            insert.execute(params![session, run, head, sequence as i64, serde_json::to_string(&message)?])?;
            head = Some(tx.last_insert_rowid());
        }
        drop(insert);
        tx.execute("UPDATE branches SET head=?1 WHERE id=?2", params![head, branch])?;
        tx.commit()?;
        Ok(())
    }).await.unwrap();
}

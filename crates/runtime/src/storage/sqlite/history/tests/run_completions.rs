use super::*;

#[tokio::test]
async fn run_completion_computes_active_duration_excluding_approval_wait_and_detects_intermediate_work()
 {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("timings.sqlite"))
        .await
        .unwrap();
    let session_key = key("timings", "main");
    let final_event_id = db
        .work(move |db| {
            let tx = db.transaction()?;
            tx.execute("INSERT INTO sessions(name,next_sequence) VALUES ('timings',10)", [])?;
            let session = tx.last_insert_rowid();
            tx.execute("INSERT INTO branches(session_id,name) VALUES (?1,'main')", [session])?;
            let branch = tx.last_insert_rowid();

            tx.execute(
                "INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')",
                [branch],
            )?;
            let run1 = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,NULL,1,'run_started','{}','2026-12-03T10:00:00.000Z'),
                 (?1,?2,1,2,'message',?3,'2026-12-03T10:00:01.000Z'),
                 (?1,?2,2,3,'message',?4,'2026-12-03T10:00:03.000Z'),
                 (?1,?2,3,4,'run_waiting_for_resume','{}','2026-12-03T10:00:05.000Z'),
                 (?1,?2,4,5,'run_resumed','{}','2026-12-03T10:01:05.000Z'),
                 (?1,?2,5,6,'message',?5,'2026-12-03T10:01:14.000Z'),
                 (?1,?2,6,7,'run_finished','\"completed\"','2026-12-03T10:01:15.000Z')",
                params![
                    session,
                    run1,
                    serde_json::to_string(&Message::text(Role::User, "Implement feature"))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "Working on it..."))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "All done."))?,
                ],
            )?;
            let final_id: i64 = tx.query_row(
                "SELECT id FROM events WHERE session_id=?1 AND sequence=6",
                [session],
                |r| r.get(0),
            )?;

            tx.execute(
                "INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')",
                [branch],
            )?;
            let run2 = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,7,8,'run_started','{}','2026-12-03T10:02:00.000Z'),
                 (?1,?2,8,9,'message',?3,'2026-12-03T10:02:00.500Z'),
                 (?1,?2,9,10,'message',?4,'2026-12-03T10:02:02.000Z'),
                 (?1,?2,10,11,'run_finished','\"completed\"','2026-12-03T10:02:02.000Z')",
                params![
                    session,
                    run2,
                    serde_json::to_string(&Message::text(Role::User, "Hi"))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "Hello!"))?,
                ],
            )?;
            tx.execute(
                "UPDATE branches SET head=(SELECT id FROM events WHERE session_id=?1 AND sequence=11) WHERE id=?2",
                params![session, branch],
            )?;
            tx.commit()?;
            Ok((run1, run2, final_id))
        })
        .await
        .unwrap();

    let (run1, run2, final_id) = final_event_id;
    let page = db
        .history(session_key.clone(), HistoryCursor::Latest, 30)
        .await
        .unwrap()
        .unwrap();
    let info1 = page.runs.get(&run1).expect("run1 completion");
    assert_eq!(info1.active_ms, 15_000);
    assert_eq!(info1.final_event_id, Some(final_id));
    assert!(info1.has_intermediate);

    let info2 = page.runs.get(&run2).expect("run2 completion");
    assert_eq!(info2.active_ms, 2_000);
    assert!(!info2.has_intermediate);

    let frames = db.window_events(session_key, 0, 11).await.unwrap();
    assert!(frames.iter().any(|(seq, frame)| {
        *seq == 7
            && matches!(frame, Some(Frame::RunTiming { run_id, info }) if *run_id == run1 && info.active_ms == 15_000)
    }));
}

#[tokio::test]
async fn run_completions_handles_unicode_whitespace_reasoning_and_concurrent_reads() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("concurrent-reads.sqlite"))
        .await
        .unwrap();
    let session_key = key("unicode-reason", "main");
    let (run_blank, run_real) = db
        .work(|db| {
            let tx = db.transaction()?;
            tx.execute("INSERT INTO sessions(name,next_sequence) VALUES ('unicode-reason',7)", [])?;
            let session = tx.last_insert_rowid();
            tx.execute("INSERT INTO branches(session_id,name) VALUES (?1,'main')", [session])?;
            let branch = tx.last_insert_rowid();

            tx.execute("INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')", [branch])?;
            let run1 = tx.last_insert_rowid();
            let mut blank_msg = Message::text(Role::Assistant, "Direct");
            blank_msg.content.push(Content::Reasoning { text: "\u{00A0}\u{2003}".into() });
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,NULL,1,'message',?3,'2026-12-03T10:00:00.000Z'),
                 (?1,?2,1,2,'message',?4,'2026-12-03T10:00:01.000Z')",
                params![
                    session,
                    run1,
                    serde_json::to_string(&Message::text(Role::User, "Q1"))?,
                    serde_json::to_string(&blank_msg)?,
                ],
            )?;

            tx.execute("INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')", [branch])?;
            let run2 = tx.last_insert_rowid();
            let mut real_msg = Message::text(Role::Assistant, "Thoughtful");
            real_msg.content.push(Content::Reasoning { text: "step 1".into() });
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,2,3,'message',?3,'2026-12-03T10:01:00.000Z'),
                 (?1,?2,3,4,'message',?4,'2026-12-03T10:01:02.000Z')",
                params![
                    session,
                    run2,
                    serde_json::to_string(&Message::text(Role::User, "Q2"))?,
                    serde_json::to_string(&real_msg)?,
                ],
            )?;
            tx.execute(
                "UPDATE branches SET head=(SELECT id FROM events WHERE session_id=?1 AND sequence=4) WHERE id=?2",
                params![session, branch],
            )?;
            tx.commit()?;
            Ok((run1, run2))
        })
        .await
        .unwrap();

    let (r1, r2, r3, r4) = tokio::join!(
        db.history(session_key.clone(), HistoryCursor::Latest, 30),
        db.history_snapshot(session_key.clone(), None, 30),
        db.navigation(),
        db.replay(&session_key.session, 0),
    );
    let page = r1.unwrap().unwrap();
    assert!(!page.runs.get(&run_blank).unwrap().has_intermediate);
    assert!(page.runs.get(&run_real).unwrap().has_intermediate);
    assert_eq!(r2.unwrap().unwrap().1.items.len(), 4);
    assert_eq!(r3.unwrap().len(), 1);
    assert_eq!(r4.unwrap().len(), 4);
}

#[tokio::test]
async fn run_completion_promotes_substantive_answer_before_budget_exhausted_stop_gate() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("stop-gate-final.sqlite"))
        .await
        .unwrap();
    let session_key = key("gate-final", "main");
    let (run_exhausted, real_answer_id, run_recovered, recovered_answer_id) = db
        .work(move |db| {
            let tx = db.transaction()?;
            tx.execute("INSERT INTO sessions(name,next_sequence) VALUES ('gate-final',20)", [])?;
            let session = tx.last_insert_rowid();
            tx.execute("INSERT INTO branches(session_id,name) VALUES (?1,'main')", [session])?;
            let branch = tx.last_insert_rowid();

            tx.execute(
                "INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')",
                [branch],
            )?;
            let run1 = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,NULL,1,'run_started','{}','2026-12-21T20:47:09.000Z'),
                 (?1,?2,1,2,'message',?3,'2026-12-21T20:47:10.000Z'),
                 (?1,?2,2,3,'message',?4,'2026-12-21T22:00:00.000Z'),
                 (?1,?2,3,4,'premature_stop_gate','{\"action\":\"rescued\",\"reason\":\"open_tasks_current_run\"}','2026-12-21T23:02:47.000Z'),
                 (?1,?2,4,5,'message',?5,'2026-12-21T23:02:47.001Z'),
                 (?1,?2,5,6,'premature_stop_gate','{\"action\":\"rescued\",\"reason\":\"open_tasks_current_run\"}','2026-12-21T23:02:59.000Z'),
                 (?1,?2,6,7,'message',?6,'2026-12-21T23:02:59.001Z'),
                 (?1,?2,7,8,'premature_stop_gate','{\"action\":\"accepted\",\"reason\":\"budget_exhausted\"}','2026-12-21T23:03:32.000Z'),
                 (?1,?2,8,9,'message',?7,'2026-12-21T23:03:32.001Z'),
                 (?1,?2,9,10,'run_finished','\"completed\"','2026-12-21T23:03:32.002Z')",
                params![
                    session,
                    run1,
                    serde_json::to_string(&Message::text(Role::User, "Build game"))?,
                    serde_json::to_string(&optimal_core::session::tool_message("c1", &optimal_core::tools::ToolOutcome::Success { result: serde_json::json!({"ok":true}) }))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "Fixed the AI opponents."))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "<\u{ff5c}begin\u{2581}of\u{2581}sentence\u{ff5c}>/**/"))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "I have completed the task. The final answer is above."))?,
                ],
            )?;
            let real_id: i64 = tx.query_row(
                "SELECT id FROM events WHERE session_id=?1 AND sequence=5",
                [session],
                |r| r.get(0),
            )?;

            tx.execute(
                "INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')",
                [branch],
            )?;
            let run2 = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,10,11,'run_started','{}','2026-12-21T23:04:00.000Z'),
                 (?1,?2,11,12,'message',?3,'2026-12-21T23:04:01.000Z'),
                 (?1,?2,12,13,'premature_stop_gate','{\"action\":\"rescued\",\"reason\":\"open_tasks_current_run\"}','2026-12-21T23:04:02.000Z'),
                 (?1,?2,13,14,'message',?4,'2026-12-21T23:04:02.001Z'),
                 (?1,?2,14,15,'message',?5,'2026-12-21T23:04:03.000Z'),
                 (?1,?2,15,16,'message',?6,'2026-12-21T23:04:04.000Z'),
                 (?1,?2,16,17,'run_finished','\"completed\"','2026-12-21T23:04:04.001Z')",
                params![
                    session,
                    run2,
                    serde_json::to_string(&Message::text(Role::User, "Follow up"))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "Premature reply"))?,
                    serde_json::to_string(&optimal_core::session::tool_message("c2", &optimal_core::tools::ToolOutcome::Success { result: serde_json::json!({"ok":true}) }))?,
                    serde_json::to_string(&Message::text(Role::Assistant, "Final reply after tool"))?,
                ],
            )?;
            let recovered_id: i64 = tx.query_row(
                "SELECT id FROM events WHERE session_id=?1 AND sequence=16",
                [session],
                |r| r.get(0),
            )?;
            tx.execute(
                "UPDATE branches SET head=(SELECT id FROM events WHERE session_id=?1 AND sequence=17) WHERE id=?2",
                params![session, branch],
            )?;
            tx.commit()?;
            Ok((run1, real_id, run2, recovered_id))
        })
        .await
        .unwrap();

    let page = db
        .history(session_key.clone(), HistoryCursor::Latest, 30)
        .await
        .unwrap()
        .unwrap();
    let info1 = page.runs.get(&run_exhausted).expect("run1 completion");
    assert_eq!(info1.final_event_id, Some(real_answer_id));
    assert!(info1.has_intermediate);

    let info2 = page.runs.get(&run_recovered).expect("run2 completion");
    assert_eq!(info2.final_event_id, Some(recovered_answer_id));
    assert!(info2.has_intermediate);

    let frames = db.window_events(session_key, 0, 17).await.unwrap();
    assert!(frames.iter().any(|(seq, frame)| {
        *seq == 10
            && matches!(frame, Some(Frame::RunTiming { run_id, info }) if *run_id == run_exhausted && info.final_event_id == Some(real_answer_id))
    }));
}

#[tokio::test]
async fn rescued_gate_followed_only_by_manage_tasks_promotes_substantive_answer() {
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("rescued-gate.sqlite"))
        .await
        .unwrap();
    let session_key = key("rescued-gate", "main");
    let (run1, answer_id) = db
        .work(|db| {
            let tx = db.transaction()?;
            tx.execute(
                "INSERT INTO sessions(name,next_sequence) VALUES ('rescued-gate',10)",
                [],
            )?;
            let session = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO branches(session_id,name) VALUES (?1,'main')",
                [session],
            )?;
            let branch = tx.last_insert_rowid();
            tx.execute(
                "INSERT INTO runs(branch_id,spec,status) VALUES (?1,'{\"model\":\"m\"}','completed')",
                [branch],
            )?;
            let run1 = tx.last_insert_rowid();
            let mut report = Message::text(Role::Assistant, "Full report.");
            report.metadata.finish_reason = Some(optimal_core::model::FinishReason::Stop);
            let manage_call = Message {
                role: Role::Assistant,
                metadata: MessageMetadata::default(),
                content: vec![Content::ToolCall(optimal_core::model::ToolCall {
                    id: "t1".into(),
                    name: optimal_core::planning::MANAGE_TASKS_TOOL.into(),
                    arguments: r#"{"action":"update"}"#.into(),
                })],
            };
            let manage_result = optimal_core::session::tool_message(
                "t1",
                &optimal_core::tools::ToolOutcome::Success {
                    result: serde_json::json!({"ok": true}),
                },
            );
            tx.execute(
                "INSERT INTO events(session_id,run_id,parent_id,sequence,kind,payload,created_at) VALUES
                 (?1,?2,NULL,1,'run_started','{}','2026-12-25T10:00:00.000Z'),
                 (?1,?2,1,2,'message',?3,'2026-12-25T10:00:01.000Z'),
                 (?1,?2,2,3,'premature_stop_gate','{\"action\":\"rescued\",\"reason\":\"open_tasks_current_run\"}','2026-12-25T10:00:05.000Z'),
                 (?1,?2,3,4,'message',?4,'2026-12-25T10:00:05.001Z'),
                 (?1,?2,4,5,'message',?5,'2026-12-25T10:00:06.000Z'),
                 (?1,?2,5,6,'message',?6,'2026-12-25T10:00:06.001Z'),
                 (?1,?2,6,7,'message',?7,'2026-12-25T10:00:07.000Z'),
                 (?1,?2,7,8,'run_finished','\"completed\"','2026-12-25T10:00:07.001Z')",
                params![
                    session,
                    run1,
                    serde_json::to_string(&Message::text(Role::User, "recheck"))?,
                    serde_json::to_string(&report)?,
                    serde_json::to_string(&manage_call)?,
                    serde_json::to_string(&manage_result)?,
                    serde_json::to_string(&Message::text(Role::Assistant, "Done."))?,
                ],
            )?;
            let answer_id: i64 = tx.query_row(
                "SELECT id FROM events WHERE session_id=?1 AND sequence=4",
                [session],
                |r| r.get(0),
            )?;
            tx.execute(
                "UPDATE branches SET head=(SELECT id FROM events WHERE session_id=?1 AND sequence=8) WHERE id=?2",
                params![session, branch],
            )?;
            tx.commit()?;
            Ok((run1, answer_id))
        })
        .await
        .unwrap();

    let page = db
        .history(session_key.clone(), HistoryCursor::Latest, 30)
        .await
        .unwrap()
        .unwrap();
    let info = page.runs.get(&run1).expect("run1 completion");
    assert_eq!(info.final_event_id, Some(answer_id));
    assert!(info.has_intermediate);
}

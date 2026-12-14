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

            // Run 1: 5s active -> 60s waiting -> 10s active = 15s active_ms, with intermediate tool call.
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

            // Run 2: direct 2s reply with no intermediate work.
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

            // Run 1: Unicode NBSP-only reasoning should NOT count as intermediate work.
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

            // Run 2: Non-empty reasoning SHOULD count as intermediate work.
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

    // Exercise concurrent reads across the multi-reader pool simultaneously.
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

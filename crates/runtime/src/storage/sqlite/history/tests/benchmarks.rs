use super::*;

#[tokio::test]
#[ignore = "measures the original replay and indexed session opening on the same fixtures"]
async fn benchmark_desktop_history_open() {
    use std::time::{Duration, Instant};
    let scratch = crate::test_scratch();
    let db = Database::open(scratch.path().join("benchmark.sqlite"))
        .await
        .unwrap();
    for count in [10, 100, 1_000, 10_000] {
        let key = key(&count.to_string(), "main");
        seed(&db, &key, count, true).await;
        let mut replay = Vec::new();
        let mut query = Vec::new();
        let mut indexed = Vec::new();
        let mut older = Vec::new();
        let mut replay_bytes = 0;
        let mut indexed_bytes = 0;
        let mut indexed_rows = 0;
        for _ in 0..7 {
            let start = Instant::now();
            let head = db.feed_head(&key).await.unwrap();
            let mut after = 0;
            let mut elapsed = Duration::ZERO;
            let mut decoded = crate::protocol::desktop::Transcript::default();
            let mut payload_bytes = 0;
            while after < head.through {
                let start = Instant::now();
                let events = db.feed_page(&key.session, head, after).await.unwrap();
                elapsed += start.elapsed();
                assert!(!events.is_empty());
                for event in events {
                    after = event.sequence;
                    let bytes = serde_json::to_vec(&Frame::Durable { event }).unwrap();
                    payload_bytes += bytes.len();
                    decoded
                        .apply(serde_json::from_slice(&bytes).unwrap())
                        .unwrap();
                }
            }
            replay.push(start.elapsed());
            query.push(elapsed);
            replay_bytes = payload_bytes;
            assert_eq!(decoded.items.len(), count);

            let start = Instant::now();
            let (through, page, state) = db
                .history_snapshot(key.clone(), None, 30)
                .await
                .unwrap()
                .unwrap();
            let frame = Frame::WindowStart {
                through,
                page,
                state: Box::new(state),
            };
            let bytes = serde_json::to_vec(&frame).unwrap();
            let Frame::WindowStart { page, .. } = serde_json::from_slice(&bytes).unwrap() else {
                unreachable!()
            };
            indexed.push(start.elapsed());
            indexed_bytes = bytes.len();
            indexed_rows = page.items.len();
            if page.has_older {
                let start = Instant::now();
                let previous = db
                    .history(
                        key.clone(),
                        HistoryCursor::Before {
                            sequence: page.items[0].sequence,
                        },
                        30,
                    )
                    .await
                    .unwrap()
                    .unwrap();
                older.push(start.elapsed());
                assert_eq!(previous.items.len(), 30);
            }
        }
        let summary = |mut times: Vec<Duration>| {
            if times.is_empty() {
                return "—".into();
            }
            times.sort_unstable();
            format!(
                "{:.3}/{:.3}",
                times[times.len() / 2].as_secs_f64() * 1000.,
                times.last().unwrap().as_secs_f64() * 1000.
            )
        };
        println!(
            "{count}\treplay {}\treplay db {}\tindexed {}\tolder {}\tbytes {replay_bytes}/{indexed_bytes}\trows {count}/{indexed_rows}",
            summary(replay),
            summary(query),
            summary(indexed),
            summary(older)
        );
    }
}

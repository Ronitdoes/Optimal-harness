use crate::{
    app::{Frame, Request, SessionKey, Update, wire},
    services::connection::Connection,
};
use anyhow::Result;
use std::{
    sync::{
        Arc,
        atomic::{AtomicI64, Ordering},
    },
    time::Duration,
};
use tokio::{sync::mpsc, time};
pub(crate) async fn listen(
    connection: Connection,
    key: SessionKey,
    generation: u64,
    channel: mpsc::Sender<Update>,
    cursor: Arc<AtomicI64>,
    around: Option<i64>,
    limit: usize,
) {
    listen_with(
        connection,
        key,
        generation,
        channel,
        cursor,
        around,
        limit,
        Update::Feed,
        Update::Disconnected,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn listen_subagent(
    connection: Connection,
    key: SessionKey,
    generation: u64,
    channel: mpsc::Sender<Update>,
    cursor: Arc<AtomicI64>,
    around: Option<i64>,
    limit: usize,
) {
    listen_with(
        connection,
        key,
        generation,
        channel,
        cursor,
        around,
        limit,
        Update::SubagentFeed,
        Update::SubagentDisconnected,
    )
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn listen_with(
    connection: Connection,
    key: SessionKey,
    generation: u64,
    channel: mpsc::Sender<Update>,
    cursor: Arc<AtomicI64>,
    around: Option<i64>,
    limit: usize,
    map_frame: fn(u64, Box<Frame>) -> Update,
    map_disconnected: fn(u64, String) -> Update,
) {
    loop {
        let result = async {
            let mut stream = connection.open().await?;
            let after = cursor.load(Ordering::Acquire);
            wire::write(
                &mut stream,
                Request::SubscribeWindow {
                    key: key.clone(),
                    after: (after >= 0).then_some(after),
                    around: (after < 0).then_some(around).flatten(),
                    limit,
                },
            )
            .await?;
            loop {
                let frame = wire::version(wire::read(&mut stream).await?)?;
                let feed_ended = matches!(frame, Frame::Error { .. } | Frame::SessionUnavailable);
                if channel
                    .send(map_frame(generation, Box::new(frame)))
                    .await
                    .is_err()
                    || feed_ended
                {
                    return Ok(());
                }
            }
        }
        .await;
        let Err(error): Result<()> = result else {
            return;
        };
        let message = format!("Reconnecting to the Optimal service · {error}");
        if channel
            .send(map_disconnected(generation, message))
            .await
            .is_err()
        {
            return;
        }
        time::sleep(Duration::from_millis(350)).await;
    }
}

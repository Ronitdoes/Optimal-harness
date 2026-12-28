use super::*;
use crate::{protocol::desktop::Transcript, storage::sqlite::Event};
#[cfg(feature = "workspace")]
use optimal_core::tools::Decision;
use optimal_core::{
    model::{Content, Message, MessageMetadata},
    session::{RunSpec, RunStatus},
};
use serde_json::json;
use std::path::Path;

mod feed_and_edits;
mod lifecycle;
mod providers;
mod questions;
mod subagents;

fn key() -> SessionKey {
    SessionKey {
        session: "fixture".into(),
        branch: "main".into(),
    }
}

fn config() -> SessionConfig {
    SessionConfig {
        tokens: Default::default(),
        reasoning: Default::default(),
        workspace: String::new(),
        model: backend::DEMO_MODEL.into(),
        provider: optimal_providers::default_provider(),
        allow_write: false,
        allow_shell: false,
        full_control: false,
        protected: Vec::new(),
    }
}

fn instance(dir: &tempfile::TempDir) -> String {
    dir.path()
        .file_name()
        .unwrap()
        .to_string_lossy()
        .trim_start_matches('.')
        .to_owned()
}

struct Harness {
    database: Database,
    endpoint: Endpoint,
    stop: CancellationToken,
    task: tokio::task::JoinHandle<Result<()>>,
}

impl Harness {
    async fn start(path: &Path, instance: &str) -> Self {
        Self::start_with_demo(path, instance, true).await
    }

    async fn start_with_demo(path: &Path, instance: &str, demo: bool) -> Self {
        let database = Database::open(path).await.unwrap();
        let service = Service::new(database.clone(), demo).await.unwrap();
        let endpoint = Endpoint::for_user(instance).unwrap();
        let stop = CancellationToken::new();
        let owner = stop.clone();
        let address = endpoint.clone();
        let task = tokio::spawn(async move { service.serve(address, owner).await });
        wait_ready(&endpoint).await;
        Self {
            database,
            endpoint,
            stop,
            task,
        }
    }

    async fn configure(&self, configuration: SessionConfig) {
        assert!(matches!(
            command(
                &self.endpoint,
                Request::Configure {
                    session: key().session,
                    configuration,
                }
            )
            .await
            .unwrap(),
            Frame::Accepted
        ));
    }

    async fn prompt(&self, text: &str) {
        command(
            &self.endpoint,
            Request::Start {
                key: key(),
                input: Start::Prompt { text: text.into() },
            },
        )
        .await
        .unwrap();
    }

    async fn shutdown(self) {
        self.stop.cancel();
        self.task.await.unwrap().unwrap();
    }
}

async fn wait_ready(endpoint: &Endpoint) {
    time::timeout(Duration::from_secs(8), async {
        while command(endpoint, Request::List).await.is_err() {
            time::sleep(Duration::from_millis(40)).await;
        }
    })
    .await
    .expect("service became available");
}

async fn until<S: AsyncRead + Unpin>(
    pipe: &mut S,
    transcript: &mut Transcript,
    mut ready: impl FnMut(&Transcript) -> bool,
) {
    time::timeout(Duration::from_secs(12), async {
        while !ready(transcript) {
            let frame = wire::version(wire::read(pipe).await.unwrap()).unwrap();
            transcript.apply(frame).unwrap();
        }
    })
    .await
    .expect("desktop feed reached the expected state");
}

fn committed(view: &Transcript) -> bool {
    view.durable_status.as_deref() == Some("completed")
}

fn assistant_count(view: &Transcript) -> usize {
    view.items
        .iter()
        .filter(|item| item.message.role == Role::Assistant)
        .count()
}

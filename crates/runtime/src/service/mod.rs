//! Agent runtime hosted inside the desktop application.

mod backend;
mod catalog_tools;
#[cfg(windows)]
pub mod installation;
pub mod startup_log;
#[cfg(test)]
mod tests;
mod transport;

use crate::{
    protocol::desktop::{
        self as wire, Activity, Frame, Preview, Request, SessionConfig, SessionKey, Start,
    },
    storage::sqlite::Database,
};
use anyhow::{Context, Result, bail, ensure};
#[cfg(feature = "workspace")]
use optimal_core::{agent::RunError, model::ModelError};
use optimal_core::{
    agent::{Agent, ModelOutcome, RunEvent, RunInput, RunLimits, RunQueue, RunState},
    model::{FinishReason, Message, Role},
    session::SessionStore,
};
#[cfg(all(windows, feature = "workspace"))]
use std::sync::atomic::Ordering;
use std::{
    collections::HashMap,
    fs::File,
    io,
    sync::{Arc, Mutex, Weak, atomic::AtomicI64},
    time::Duration,
};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite},
    sync::{OwnedSemaphorePermit, Semaphore, oneshot},
    task::JoinSet,
    time,
};
use tokio_util::{sync::CancellationToken, task::TaskTracker};
pub use transport::{Client, Endpoint};

// Give the desktop and its bundled service a shared endpoint that supports session deletion.
pub const DEFAULT_INSTANCE: &str = "desktop-v2";
const MAX_ACTIVE_RUNS: usize = 4;

#[derive(Clone)]
pub struct Service {
    database: Database,
    demo: bool,
    live: Arc<Mutex<Live>>,
    changes: tokio::sync::watch::Sender<()>,
    // The lifecycle lock also lets overlapping branches share the process lease.
    session_changes: Arc<tokio::sync::Mutex<Weak<File>>>,
    runs: TaskTracker,
    run_slots: Arc<Semaphore>,
    stop_requested: CancellationToken,
}

#[derive(Default)]
struct Live {
    branches: HashMap<SessionKey, LiveBranch>,
    #[cfg(all(windows, feature = "workspace"))]
    process_registries: HashMap<SessionKey, optimal_workspace::ProcessRegistry>,
    stopping: bool,
}

#[derive(Default)]
struct LiveBranch {
    activity: Activity,
    preview: Option<Preview>,
    controls: Option<Controls>,
}

struct Controls {
    cancellation: CancellationToken,
    input: RunInput,
}

struct RunJob {
    key: SessionKey,
    lease: Arc<File>,
    configuration: SessionConfig,
    input: Start,
    revision: Option<String>,
    planning: bool,
    queue: RunQueue,
    cancellation: CancellationToken,
    accepted: Option<oneshot::Sender<std::result::Result<(), String>>>,
    terminal_state: Option<RunState>,
    _slot: OwnedSemaphorePermit,
}

mod client;
mod execution;
mod jobs;
mod requests;
mod server;
mod shutdown;
mod subscriptions;
pub use client::*;
impl Service {
    #[cfg(all(windows, feature = "workspace"))]
    fn process_registry(&self, key: &SessionKey) -> optimal_workspace::ProcessRegistry {
        self.live
            .lock()
            .expect("service live state")
            .process_registries
            .entry(key.clone())
            .or_default()
            .clone()
    }
}

impl Live {
    fn controls(&self, key: &SessionKey) -> Result<&Controls> {
        self.branches
            .get(key)
            .and_then(|branch| branch.controls.as_ref())
            .context("this branch has no active run")
    }
}

#[cfg(all(windows, feature = "workspace"))]
struct ServiceBaselineRecorder {
    database: Database,
    run_id: Arc<AtomicI64>,
}

#[cfg(all(windows, feature = "workspace"))]
impl optimal_workspace::BaselineRecorder for ServiceBaselineRecorder {
    fn record(
        &self,
        path: String,
        baseline: Option<Vec<u8>>,
    ) -> optimal_core::model::BoxFuture<'_, ()> {
        let database = self.database.clone();
        let run_id = self.run_id.load(Ordering::Acquire);
        Box::pin(async move {
            if run_id > 0 {
                let _ = database.record_run_baseline(run_id, path, baseline).await;
            }
        })
    }

    fn record_batch(
        &self,
        entries: Vec<(String, Option<Vec<u8>>)>,
    ) -> optimal_core::model::BoxFuture<'_, ()> {
        let database = self.database.clone();
        let run_id = self.run_id.load(Ordering::Acquire);
        Box::pin(async move {
            if run_id > 0 && !entries.is_empty() {
                let _ = database.record_run_baselines_batch(run_id, entries).await;
            }
        })
    }
}

fn is_terminal_run_state(state: RunState) -> bool {
    matches!(
        state,
        RunState::Completed
            | RunState::Cancelled
            | RunState::Interrupted
            | RunState::Failed
            | RunState::LimitReached
    )
}

fn check_prompt(text: &str) -> Result<()> {
    ensure!(!text.trim().is_empty(), "enter a prompt");
    Ok(())
}

fn same_preview(old: &Option<Preview>, new: &Option<Preview>) -> bool {
    match (old, new) {
        (Some(old), Some(new)) => {
            old.id == new.id
                && new.text.starts_with(&old.text)
                && new.reasoning.starts_with(&old.reasoning)
                && old.plan_draft == new.plan_draft
        }
        (None, None) => true,
        _ => false,
    }
}

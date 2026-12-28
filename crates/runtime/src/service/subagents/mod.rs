use super::*;
use crate::storage::sqlite::ChildRecord;
use optimal_core::{
    model::{BoxFuture, Content, ModelProvider},
    session::BoundCall,
    subagent::{self, Assignment, Profile, Report, Request, Settings, TOOL, WaitMode},
    tools::{
        Decision, ProjectInstruction, ToolDefinition, ToolError, ToolOutcome, ToolOutputSink,
        ToolPolicy, ToolRegistry, ValidatedCall,
    },
};
use serde_json::{Value, json};
use std::collections::{BTreeMap, VecDeque};
use tokio::sync::{Notify, OnceCell};
mod tools;
mod worker;

const MAX_WORKERS: usize = 16;
const MAX_REPORT_BYTES: usize = 16 * 1024;
const MAX_INBOX: usize = 64;

struct Shared {
    service: Service,
    root: SessionKey,
    lease: Arc<File>,
    config: SessionConfig,
    tools: Box<dyn backend::Tools>,
    slots: Arc<Semaphore>,
    mutation: tokio::sync::Mutex<()>,
}

pub(super) struct Team {
    #[cfg(feature = "workspace")]
    extensions: extensions::Extensions,
    #[cfg(feature = "workspace")]
    browser: Option<Arc<optimal_workspace::browser::Browser>>,
    shared: Arc<Shared>,
    key: SessionKey,
    path: String,
    settings: Settings,
    provider: Arc<dyn ModelProvider>,
    parent: Option<(String, Arc<Mailbox>)>,
    definitions: Vec<ToolDefinition>,
    mailbox: OnceCell<Arc<Mailbox>>,
    workers: TaskTracker,
    cancel: CancellationToken,
}

#[derive(Clone)]
pub(super) struct ChildControl {
    pub(super) cancel: CancellationToken,
    parent: Weak<Mailbox>,
    name: String,
}

impl ChildControl {
    pub(super) fn resolved(&self, id: i64) {
        if let Some(mailbox) = self.parent.upgrade() {
            mailbox.resolved(&self.name, id);
        }
    }
}

struct Running {
    id: u64,
    cancel: CancellationToken,
    done: CancellationToken,
    queue: VecDeque<Assignment>,
    approvals: BTreeMap<i64, ValidatedCall>,
    seen: Option<i64>,
    input: Option<RunInput>,
}

struct Child {
    record: ChildRecord,
    running: Option<Running>,
}

#[derive(Default)]
struct State {
    children: BTreeMap<String, Child>,
    messages: VecDeque<Value>,
}

#[derive(Default)]
struct Mailbox {
    state: Mutex<State>,
    changed: Notify,
}

impl Mailbox {
    fn lock(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().expect("subagent mailbox")
    }

    fn resolved(&self, name: &str, id: i64) {
        let mut state = self.lock();
        if let Some(running) = state
            .children
            .get_mut(name)
            .and_then(|child| child.running.as_mut())
            && running.approvals.remove(&id).is_some()
        {
            if running.seen == Some(id) {
                running.seen = None;
            }
            self.changed.notify_one();
        }
    }

    async fn receive(&self, wait: bool, limit: usize) -> Vec<Value> {
        loop {
            let changed = self.changed.notified();
            {
                let mut state = self.lock();
                let mut messages = Vec::new();
                let State {
                    children,
                    messages: inbox,
                } = &mut *state;
                let mut index = 0;
                while messages.len() < limit && index < inbox.len() {
                    let message = &inbox[index];
                    if let (Some(name), Some(id)) =
                        (message["agent"].as_str(), message["approval_id"].as_i64())
                    {
                        let Some(running) = children
                            .get_mut(name)
                            .and_then(|child| child.running.as_mut())
                            .filter(|running| {
                                running.approvals.contains_key(&id) && running.seen != Some(id)
                            })
                        else {
                            inbox.remove(index);
                            continue;
                        };
                        if running.seen.is_some() {
                            index += 1;
                            continue;
                        }
                        running.seen = Some(id);
                    }
                    messages.push(inbox.remove(index).expect("queued subagent event"));
                }
                if !wait
                    || !messages.is_empty()
                    || state.children.values().all(|c| c.running.is_none())
                {
                    return messages;
                }
            }
            changed.await;
        }
    }

    async fn receive_all_idle(&self, limit: usize) -> Vec<Value> {
        loop {
            let changed = self.changed.notified();
            {
                let mut state = self.lock();
                let all_idle = state.children.values().all(|c| c.running.is_none());
                let has_urgent = state.messages.iter().any(|message| {
                    message["approval_id"].as_i64().is_some()
                        || message["kind"].as_str() == Some("message")
                });
                if all_idle || has_urgent {
                    let mut messages = Vec::new();
                    let State {
                        children,
                        messages: inbox,
                    } = &mut *state;
                    let mut index = 0;
                    while messages.len() < limit && index < inbox.len() {
                        let message = &inbox[index];
                        if let (Some(name), Some(id)) =
                            (message["agent"].as_str(), message["approval_id"].as_i64())
                        {
                            let Some(running) = children
                                .get_mut(name)
                                .and_then(|child| child.running.as_mut())
                                .filter(|running| {
                                    running.approvals.contains_key(&id) && running.seen != Some(id)
                                })
                            else {
                                inbox.remove(index);
                                continue;
                            };
                            if running.seen.is_some() {
                                index += 1;
                                continue;
                            }
                            running.seen = Some(id);
                        }
                        messages.push(inbox.remove(index).expect("queued subagent event"));
                    }
                    return messages;
                }
            }
            changed.await;
        }
    }
}

fn failure(code: &str, message: &str) -> Value {
    json!({"ok":false,"error_code":code,"result":message})
}

fn inspection(name: &str) -> bool {
    matches!(
        name,
        "read_file"
            | "list_files"
            | "search"
            | "git_status"
            | "git_diff"
            | "manage_tasks"
            | "plan_scratch_read"
            | "plan_scratch_list"
            | "inspect_catalog"
    )
}

fn child_allowed(profile: Profile, name: &str) -> bool {
    if name == TOOL || inspection(name) {
        return true;
    }
    profile != Profile::ReadOnly
        && !matches!(
            name,
            "ask_user" | "submit_plan" | "finish_discussion" | "update_catalog"
        )
}

impl Team {
    #[cfg(feature = "workspace")]
    pub(super) fn with_extensions(mut self, mut index: extensions::Extensions) -> Self {
        index.computer.vision = self
            .provider
            .capabilities(&self.settings.model)
            .is_some_and(|caps| caps.accepts_images());
        index.extend(&mut self.definitions);
        self.extensions = index;
        self
    }

    #[cfg(feature = "workspace")]
    pub(super) fn with_browser(
        mut self,
        browser: Arc<optimal_workspace::browser::Browser>,
    ) -> Self {
        if self.parent.is_none() {
            let vision = self
                .provider
                .capabilities(&self.settings.model)
                .is_some_and(|caps| caps.accepts_images());
            self.definitions.extend(if browser.shared_tab() {
                optimal_core::browser::for_shared_tab(vision)
            } else {
                optimal_core::browser::for_model(vision)
            });
            self.browser = Some(browser);
        }
        self
    }

    pub(super) fn root(
        service: &Service,
        key: &SessionKey,
        lease: &Arc<File>,
        config: &SessionConfig,
        provider: Arc<dyn ModelProvider>,
        tools: Box<dyn backend::Tools>,
        cancel: &CancellationToken,
    ) -> Self {
        let mut definitions = tools.definitions().to_vec();
        definitions.push(subagent::definition());
        Self {
            #[cfg(feature = "workspace")]
            extensions: Default::default(),
            #[cfg(feature = "workspace")]
            browser: None,
            shared: Arc::new(Shared {
                service: service.clone(),
                root: key.clone(),
                lease: lease.clone(),
                config: config.clone(),
                tools,
                slots: Arc::new(Semaphore::new(MAX_WORKERS)),
                mutation: tokio::sync::Mutex::new(()),
            }),
            key: key.clone(),
            path: String::new(),
            settings: Settings {
                instructions: None,
                model: config.model.clone(),
                reasoning: config.reasoning,
                profile: Profile::Main,
                report: Report::Final,
            },
            provider,
            parent: None,
            definitions,
            mailbox: OnceCell::new(),
            workers: TaskTracker::new(),
            cancel: cancel.child_token(),
        }
    }

    async fn mailbox(&self) -> Result<&Arc<Mailbox>> {
        self.mailbox
            .get_or_try_init(|| async {
                let children = self
                    .shared
                    .service
                    .database
                    .children(self.key.clone())
                    .await?;
                let mut state = State::default();
                for record in children {
                    state.children.insert(
                        record.name.clone(),
                        Child {
                            record,
                            running: None,
                        },
                    );
                }
                Ok(Arc::new(Mailbox {
                    state: Mutex::new(state),
                    changed: Notify::new(),
                }))
            })
            .await
    }

    async fn control(&self, request: Request, cancellation: &CancellationToken) -> Result<Value> {
        if cancellation.is_cancelled() || self.cancel.is_cancelled() {
            bail!("cancelled");
        }
        if let Request::Message(ref task) = request
            && task.agent == "parent"
        {
            let Some((name, parent)) = &self.parent else {
                return Ok(failure("no_parent", "Only a subagent can message parent."));
            };
            let mut state = parent.lock();
            if state.messages.len() >= MAX_INBOX {
                return Ok(failure("feedback_capacity", "The parent inbox is full."));
            }
            state
                .messages
                .push_back(json!({"agent":name,"kind":"message","message":task.message}));
            parent.changed.notify_one();
            return Ok(json!({"ok":true,"agent":"parent","state":"sent"}));
        }
        let mailbox = self.mailbox().await?;
        match request {
            Request::Message(task) => self.message(mailbox, task).await,
            Request::Status { agent } => {
                let mut state = mailbox.lock();
                let mut list = Vec::new();
                for (name, child) in state.children.iter_mut() {
                    if agent.as_ref().is_some_and(|n| n != name) {
                        continue;
                    }
                    let settings = &child.record.settings;
                    let mut item = json!({"agent":name, "state":child.record.state,"model":settings.model,
                        "profile":settings.profile,"report":settings.report,"effort":settings.reasoning});
                    if let Some(running) = &mut child.running {
                        item["queued"] = running.queue.len().into();
                        if let Some((&id, call)) = running.approvals.first_key_value() {
                            running.seen = Some(id);
                            item["approval"] =
                                json!({"id":id,"tool":call.name(),"arguments":call.arguments()});
                        }
                    } else if agent.is_some() {
                        item["last_report"] = json!(child.record.result);
                    }
                    list.push(item);
                }
                if agent.is_some() && list.is_empty() {
                    return Ok(failure("not_found", "No such subagent."));
                }
                Ok(json!({"ok":true,"agents":list}))
            }
            Request::Wait { wait_mode, .. } => {
                let mode = wait_mode.unwrap_or_default();
                tokio::select! {
                    biased;
                    _ = cancellation.cancelled() => bail!("cancelled"),
                    messages = async {
                        match mode {
                            WaitMode::Any => mailbox.receive(true, 1).await,
                            WaitMode::All => mailbox.receive_all_idle(MAX_WORKERS).await,
                        }
                    } => Ok(match mode {
                        WaitMode::Any => match messages.into_iter().next() {
                            Some(report) => json!({"ok":true,"event":report}),
                            None => json!({"ok":true,"state":"idle"}),
                        },
                        WaitMode::All => {
                            if messages.is_empty() {
                                json!({"ok":true,"state":"idle","events":[]})
                            } else {
                                json!({"ok":true,"events":messages})
                            }
                        }
                    })
                }
            }
            Request::Stop { agent } => self.stop(mailbox, &agent, false).await,
            Request::Close { agent, agents } => {
                let mut results = Vec::new();
                for name in agent.into_iter().chain(agents.unwrap_or_default()) {
                    let outcome = self
                        .stop(mailbox, &name, true)
                        .await
                        .unwrap_or_else(|_| failure("storage_error", "Could not close subagent."));
                    results.push(json!({"agent":name,"result":outcome}));
                }
                let closed = results.iter().filter(|r| r["result"]["ok"] == true).count();
                Ok(json!({"ok":closed==results.len(),"closed":closed,"results":results}))
            }
            Request::Approve { agent } => self.decide(mailbox, agent, Decision::Allow, None).await,
            Request::Deny { agent, message } => {
                self.decide(mailbox, agent, Decision::Deny, message).await
            }
        }
    }

    async fn stop(&self, mailbox: &Mailbox, name: &str, close: bool) -> Result<Value> {
        let (key, done, dropped) = {
            let mut state = mailbox.lock();
            let Some(child) = state.children.get_mut(name) else {
                return Ok(failure("not_found", "No such subagent."));
            };
            let mut dropped = 0;
            let done = child.running.as_mut().map(|running| {
                dropped = running.queue.len();
                running.queue.clear();
                running.cancel.cancel();
                running.done.clone()
            });
            (child.record.key.clone(), done, dropped)
        };
        if let Some(token) = &done {
            token.cancelled().await;
        }
        if close {
            self.shared.service.database.close_child(key).await?;
            let mut state = mailbox.lock();
            state.children.remove(name);
            state.messages.retain(|message| message["agent"] != name);
        }
        Ok(
            json!({"ok":true,"agent":name,"closed":close,"stopped":done.is_some(),"dropped":dropped}),
        )
    }

    async fn decide(
        &self,
        mailbox: &Mailbox,
        name: String,
        decision: Decision,
        message: Option<String>,
    ) -> Result<Value> {
        let pending = {
            let state = mailbox.lock();
            state.children.get(&name).and_then(|child| {
                let running = child.running.as_ref()?;
                let id = running.seen?;
                Some((
                    id,
                    running.approvals.get(&id)?.clone(),
                    running.cancel.clone(),
                    running.input.clone(),
                ))
            })
        };
        let Some((id, call, cancel, input)) = pending else {
            return Ok(failure(
                "no_pending_approval",
                "Check status for a pending request before deciding.",
            ));
        };
        if cancel.is_cancelled() {
            return Ok(failure("stale_approval", "Subagent stopped."));
        }
        if decision == Decision::Allow && self.shared.tools.requires_approval(&call) {
            return Ok(failure(
                "user_approval_required",
                "Only the user may approve this operation in the desktop.",
            ));
        }
        let bound = BoundCall { call, manual: true };
        let resolved = self
            .shared
            .service
            .database
            .resolve_bound(id, bound, decision)
            .await;
        if !matches!(resolved,Ok((recorded,_)) if recorded == decision) {
            return Ok(failure(
                "stale_approval",
                "The request has already changed.",
            ));
        }
        self.shared.service.clear_child_approval(id);
        mailbox.resolved(&name, id);
        let reason_sent = message.map(|reason| {
            input.is_some_and(|input| {
                input
                    .steering
                    .try_send(format!("Parent denied operation {id}. Reason: {reason}"))
                    .is_ok()
            })
        });
        Ok(json!({"ok":true,"agent":name,"decision":decision,"reason_sent":reason_sent}))
    }
}

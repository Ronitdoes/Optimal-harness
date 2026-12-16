//! One fresh durable service session per invocation. Never replay a failed start locally.
use super::*;
use anyhow::{Context, ensure};
use optimal_core::model::{Message, Role};
use optimal_runtime::{
    protocol::desktop::{
        self as wire, Frame, Request, SessionConfig, SessionKey, Start, Transcript,
    },
    service::{self, Endpoint},
};

pub(super) async fn run(
    instance: &str,
    configuration: SessionConfig,
    prompts: Vec<String>,
    stdin: bool,
    output: ToolOutput,
    limit: std::time::Duration,
) -> Result<()> {
    let endpoint = Endpoint::for_user(instance)?;
    let mut pipe = service::connect(&endpoint)
        .await
        .context("start the matching Optimal service before using --reuse-service")?;
    ensure!(
        matches!(
            service::exchange(&mut pipe, Request::Handshake).await?,
            Frame::Protocol {
                revision: wire::REVISION
            }
        ),
        "incompatible service revision"
    );
    let session = format!(
        "cli-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    );
    let key = SessionKey {
        session: session.clone(),
        branch: "main".into(),
    };
    ensure!(
        matches!(
            service::exchange(
                &mut pipe,
                Request::Configure {
                    session,
                    configuration
                }
            )
            .await?,
            Frame::Accepted
        ),
        "service configuration rejected"
    );
    let channel = stdin.then(approval_channel).transpose()?;
    let terminal = TerminalApproval::default();
    let mut feed = service::subscribe(&endpoint, key.clone(), 0).await?;
    let mut view = Transcript::default();
    while !view.synced() {
        view.apply(wire::version(wire::read(&mut feed).await?)?)?;
    }
    for text in prompts {
        let turn = async {
            ensure!(
                matches!(
                    service::command(
                        &endpoint,
                        Request::Start {
                            key: key.clone(),
                            input: Start::Prompt { text }
                        }
                    )
                    .await?,
                    Frame::Accepted
                ),
                "service declined the run"
            );
            let mut started = false;
            let mut decided = std::collections::BTreeSet::new();
            let mut names = std::collections::BTreeMap::new();
            let mut final_text = String::new();
            loop {
                let frame: Frame = wire::version(wire::read(&mut feed).await?)?;
                let boundary = matches!(frame, Frame::Cursor { .. } | Frame::Snapshot { .. });
                if let Frame::Durable { event } = &frame {
                    if event.kind == "run_started" {
                        started = true;
                    }
                    if event.kind == "message" {
                        let message: Message = serde_json::from_value(event.payload.clone())?;
                        if message.role == Role::Assistant {
                            final_text.clear();
                        }
                        for part in message.content {
                            match part {
                                Content::Text { text } if message.role == Role::Assistant => {
                                    final_text.push_str(&text)
                                }
                                Content::ToolCall(call) => {
                                    names.insert(call.id, call.name);
                                }
                                Content::ToolResult { call_id, result } => output.write(
                                    io::stderr().lock(),
                                    &call_id,
                                    names.get(&call_id).map_or("tool", String::as_str),
                                    &result,
                                    false,
                                )?,
                                _ => (),
                            }
                        }
                    }
                }
                view.apply(frame)?;
                if !started || !boundary {
                    continue;
                }
                ensure!(
                    view.activity.state != Some(RunState::WaitingForUser),
                    "the service needs interactive input for session {}",
                    key.session
                );
                if !view.activity.active {
                    ensure!(
                        view.activity.state == Some(RunState::Completed),
                        "{}",
                        view.activity
                            .status
                            .as_deref()
                            .unwrap_or("service run did not complete")
                    );
                    let mut terminal = TerminalText::new(false);
                    terminal.write(io::stdout().lock(), &final_text)?;
                    terminal.finish(io::stdout().lock())?;
                    println!();
                    return Ok::<(), anyhow::Error>(());
                }
                for (&id, approval) in &view.pending {
                    if !decided.insert(id) {
                        continue;
                    }
                    let decision = if let Some(input) = &channel {
                        write_json(
                            io::stderr().lock(),
                            json!({"approval_id":id,"operation":approval.operation}),
                        )?;
                        let (tx, rx) = tokio::sync::oneshot::channel();
                        input
                            .send((id, tx))
                            .await
                            .map_err(|_| anyhow::anyhow!("approval input closed"))?;
                        rx.await.context("invalid or mismatched approval")?
                    } else {
                        terminal
                            .ask(
                                &approval.operation,
                                io::stdin().is_terminal() && io::stderr().is_terminal(),
                            )
                            .await
                    };
                    ensure!(
                        matches!(service::command(&endpoint,Request::Resolve{id,decision}).await?,Frame::Decision{id:stored,recorded} if stored==id && recorded==decision),
                        "service approval changed"
                    );
                }
            }
        };
        let outcome = tokio::select! {
            result=turn => result,
            _=tokio::signal::ctrl_c()=>Err(anyhow::anyhow!("interrupted")),
            _=tokio::time::sleep(limit), if limit!=std::time::Duration::MAX=>Err(anyhow::anyhow!("wall time limit reached")),
        };
        if outcome.is_err() {
            let _ = service::command(&endpoint, Request::Stop { key: key.clone() }).await;
        }
        outcome?;
    }
    Ok(())
}

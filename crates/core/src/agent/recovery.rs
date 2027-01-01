use super::*;
use crate::session::{RejectedCall, RejectedProposal, ToolCorrection};
use sha2::{Digest, Sha256};
use std::sync::atomic::{AtomicI64, Ordering};

const LIMIT: usize = 5;
const PROTECTED: &str = "I stopped because the protected .env file needs a direct request in chat. No calls from the rejected batch ran. Name the exact file and operation in your message. Each access will also need separate approval.";
pub(super) const EXHAUSTED: &str = "I stopped after five consecutive tool proposals were rejected. None of those proposals ran. Earlier results are saved.";

#[derive(Default)]
pub(super) struct Recovery {
    pub consecutive: usize,
    protected_blocked: bool,
    desktop_repeats: RepeatGuard,
}

pub(super) struct Rejection {
    proposal_id: i64,
    calls: Vec<RejectedCall>,
    desktop_signature: Option<Vec<String>>,
    feedback: String,
    issues: Vec<(CorrectionKind, Option<usize>, Option<String>)>,
}

impl Rejection {
    fn new(
        message: Option<&Message>,
        feedback: String,
        issues: Vec<(CorrectionKind, Option<usize>, Option<String>)>,
    ) -> Self {
        static FALLBACK: AtomicI64 = AtomicI64::new(-1);
        let proposal_id = message
            .and_then(|m| m.metadata.stream_id)
            .unwrap_or_else(|| FALLBACK.fetch_sub(1, Ordering::Relaxed));
        let mut desktop_signature = None;
        let calls: Vec<_> = message
            .into_iter()
            .flat_map(|m| &m.content)
            .filter_map(|part| {
                let Content::ToolCall(call) = part else {
                    return None;
                };
                let operation = match call.name.as_str() {
                    "mcp_call" => Some("tool"),
                    crate::browser::ACT | crate::subagent::TOOL => Some("action"),
                    _ => None,
                }
                .and_then(|key| {
                    let mut args =
                        serde_json::from_str::<serde_json::Value>(&call.arguments).ok()?;
                    if call.name == "mcp_call"
                        && args["server"] == crate::tools::COMPUTER_USE_SERVER
                    {
                        args.sort_all_objects();
                        desktop_signature = Some(vec![crate::hex_lower(
                            Sha256::digest(args.to_string().as_bytes()).as_slice(),
                        )]);
                    }
                    args[key].as_str().map(diagnostic_name)
                });
                Some(RejectedCall {
                    call_id: diagnostic_name(&call.id),
                    tool: diagnostic_name(&call.name),
                    operation,
                    arguments_sha256: crate::hex_lower(
                        Sha256::digest(call.arguments.as_bytes()).as_slice(),
                    ),
                })
            })
            .collect();
        Self {
            proposal_id,
            desktop_signature: desktop_signature.filter(|_| calls.len() == 1),
            calls,
            feedback,
            issues,
        }
    }

    pub fn batch(message: Option<&Message>, kind: CorrectionKind, feedback: String) -> Self {
        Self::new(message, feedback, vec![(kind, None, None)])
    }

    pub fn replay(message: &Message, index: usize, call: &ValidatedCall, warning: &str) -> Self {
        let position = index + 1;
        let id = diagnostic_name(call.id());
        Self::new(
            Some(message),
            format!("Call {position} ({id}) matches an earlier operation. {warning}"),
            vec![(
                CorrectionKind::Replay,
                Some(position),
                Some(diagnostic_name(call.name())),
            )],
        )
    }

    pub fn validation(
        assistant: &Message,
        errors: Vec<validation::BindingError>,
        offered: &[ToolDefinition],
    ) -> Self {
        let mut feedback = String::new();
        let mut issues = Vec::with_capacity(errors.len());
        for entry in errors {
            let validation::BindingError {
                position,
                call_id,
                error,
            } = entry;
            const MAX_DETAIL_BYTES: usize = 512;
            const MAX_FEEDBACK_BYTES: usize = 2048;
            if feedback.len() < MAX_FEEDBACK_BYTES {
                let detail = if call_id.is_empty() {
                    format!("\nCall {position}: {error}")
                } else {
                    format!("\nCall {position}: {error} ({})", diagnostic_name(&call_id))
                };
                let room = MAX_DETAIL_BYTES.min(MAX_FEEDBACK_BYTES - feedback.len());
                feedback.push_str(&detail[..detail.floor_char_boundary(room.min(detail.len()))]);
            }
            let RunError::Tool { tool, source } = error else {
                unreachable!("binding errors are tool errors")
            };
            let kind = match source {
                ToolError::InvalidJson { .. } => CorrectionKind::Parse,
                ToolError::DotenvNotRequested => CorrectionKind::ProtectedFile,
                ToolError::StaleObservation(_) => CorrectionKind::StaleObservation,
                ToolError::PreconditionFailed(_) => CorrectionKind::PreconditionFailed,
                ToolError::PlanShellRestricted | ToolError::UnknownTool => {
                    CorrectionKind::PolicyBlocked
                }
                _ => CorrectionKind::Schema,
            };
            let known = offered.iter().any(|t| t.name == tool).then_some(tool);
            issues.push((kind, Some(position), known));
        }
        Self::new(Some(assistant), feedback, issues)
    }
}

pub(super) enum Next {
    Correct(String),
    Stop(&'static str),
    Summarize,
}

impl Recovery {
    pub async fn reject(
        &mut self,
        mut batch: Rejection,
        run: &mut Run<'_>,
        store: &mut dyn SessionStore,
    ) -> Result<Next, RunError> {
        self.consecutive += 1;
        let attempt = self.consecutive;
        let protected = batch
            .issues
            .iter()
            .any(|i| i.0 == CorrectionKind::ProtectedFile);
        let blocked = protected && self.protected_blocked;
        self.protected_blocked |= protected;
        if attempt == 1 {
            self.desktop_repeats.reset();
        }
        let desktop_attempts = self.desktop_repeats.observe(batch.desktop_signature.take());
        let stalled = desktop_attempts >= MAX_IDENTICAL_TOOL_BATCHES;
        let retry = !blocked && !stalled && attempt < LIMIT;
        let reason = if protected {
            "Protected file needs a direct chat request"
        } else {
            match batch.issues[0].0 {
                CorrectionKind::StaleObservation => "Observe the app again before acting",
                CorrectionKind::PreconditionFailed => "Missing tool prerequisite",
                CorrectionKind::PolicyBlocked => "Tool unavailable in this mode",
                CorrectionKind::Replay => "Duplicate action blocked",
                CorrectionKind::Conflict => "Conflicting tool batch blocked",
                CorrectionKind::Loop => "Repeated tool call blocked",
                CorrectionKind::TaskList => "Task list required",
                CorrectionKind::Plan => "Plan submission rejected",
                CorrectionKind::Parse | CorrectionKind::InvalidCall => "Malformed tool call",
                _ => "Invalid tool arguments",
            }
        };
        let label = |call: &RejectedCall| {
            let name = call.operation.as_ref().unwrap_or(&call.tool);
            format!("{name} ({})", call.call_id)
        };
        let target = batch.issues[0]
            .1
            .and_then(|p| batch.calls.get(p - 1))
            .or_else(|| batch.calls.first())
            .map(label);
        let subject = match target {
            Some(name) if batch.calls.len() == 1 => format!("New proposal for {name} did not run"),
            Some(name) => format!("New proposal including {name} did not run"),
            None => "New tool proposal did not run".into(),
        };
        let next = if protected && retry {
            "Continuing without that action.".to_owned()
        } else if retry {
            format!("Retrying ({attempt}/{}).", LIMIT - 1)
        } else {
            "Stopping tool requests.".to_owned()
        };
        let notice = format!("{subject}. {reason}. {next}");
        let mut names = batch
            .calls
            .iter()
            .take(6)
            .map(label)
            .collect::<Vec<_>>()
            .join(", ");
        if batch.calls.len() > 6 {
            names.push_str(&format!(" and {} more", batch.calls.len() - 6));
        }
        if !names.is_empty() {
            names = format!(" [{names}]");
        }
        batch.feedback = format!(
            "New tool proposal #{}{names} was rejected before approval. No calls in that proposal ran. Earlier results remain valid. {}",
            batch.proposal_id, batch.feedback
        );
        if retry && desktop_attempts > 0 {
            match batch.calls[0].operation.as_deref() {
                Some("list_apps" | "list_windows") => {
                    batch.feedback.push_str("\nSkip discovery. Use mcp_call on open-computer-use with tool get_app_state. Set app to the process ID string or exact name already provided and include_screenshot to false.");
                }
                Some("click" | "type_text" | "set_value" | "press_key") => {
                    batch.feedback.push_str("\nDo not propose that same input again. Inspect the expected result once using get_app_state with a short wait_for label and include_screenshot=false, or finish with the evidence already available.");
                }
                _ => {}
            }
        }
        let proposal = RejectedProposal {
            proposal_id: batch.proposal_id,
            calls: batch.calls,
            corrections: batch
                .issues
                .into_iter()
                .map(|(kind, position, tool)| ToolCorrection {
                    kind,
                    position,
                    tool,
                    attempt,
                    retry,
                })
                .collect(),
        };
        (run.emit)(RunEvent::ToolBatchRejected {
            proposal: &proposal,
            notice: &notice,
        });
        store.record_rejected_proposal(proposal).await?;
        if !retry {
            return Ok(if protected {
                Next::Stop(PROTECTED)
            } else if stalled {
                Next::Stop(
                    "Three identical Computer Use requests were rejected before dispatch. None ran. Earlier actions may still have taken effect.",
                )
            } else {
                Next::Summarize
            });
        }
        if attempt > 1 {
            batch.feedback.push_str(&format!(
                "\n{attempt} consecutive batches failed validation. Do not repeat an unchanged call. Try a simpler call or another offered tool, or explain what could not be verified."
            ));
        }
        if self.protected_blocked {
            batch.feedback.push_str("\nDo not retry the blocked protected-file operation. Continue only independent work or explain the missing permission.");
        }
        batch.feedback.push_str("\nIf retrying, send a fresh complete batch with unique IDs, offered names and JSON object arguments. Do not repeat completed actions.");
        Ok(Next::Correct(batch.feedback))
    }
}

use super::*;
use crate::session::ToolCorrection;

const LIMIT: usize = 5;
const PROTECTED: &str = "I stopped because the protected .env file needs a direct request in chat. No calls from the rejected batch ran. Name the exact file and operation in your message. Each access will also need separate approval.";
pub(super) const EXHAUSTED: &str = "I stopped after five consecutive tool proposals were rejected. None of those proposals ran. Earlier results are saved.";

#[derive(Default)]
pub(super) struct Recovery {
    pub consecutive: usize,
    protected_blocked: bool,
}

pub(super) struct Rejection {
    feedback: String,
    issues: Vec<(CorrectionKind, Option<usize>, Option<String>)>,
}

impl Rejection {
    pub fn batch(kind: CorrectionKind, feedback: String) -> Self {
        Self {
            feedback,
            issues: vec![(kind, None, None)],
        }
    }

    pub fn validation(errors: Vec<(usize, RunError)>, offered: &[ToolDefinition]) -> Self {
        let mut feedback = String::from(
            "The entire previous tool batch was rejected before any approval or execution.",
        );
        let mut issues = Vec::with_capacity(errors.len());
        for (position, error) in errors {
            const MAX_DETAIL_BYTES: usize = 512;
            const MAX_FEEDBACK_BYTES: usize = 2048;
            if feedback.len() < MAX_FEEDBACK_BYTES {
                let detail = format!("\nCall {position}: {error}");
                let room = MAX_DETAIL_BYTES.min(MAX_FEEDBACK_BYTES - feedback.len());
                feedback.push_str(&detail[..detail.floor_char_boundary(room.min(detail.len()))]);
            }
            let RunError::Tool { tool, source } = error else {
                unreachable!("binding errors are tool errors")
            };
            let kind = match source {
                ToolError::InvalidJson { .. } => CorrectionKind::Parse,
                ToolError::DotenvNotRequested => CorrectionKind::ProtectedFile,
                _ => CorrectionKind::Schema,
            };
            let known = offered.iter().any(|t| t.name == tool).then_some(tool);
            issues.push((kind, Some(position), known));
        }
        Self { feedback, issues }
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
        let retry = !blocked && attempt < LIMIT;
        let reason = if protected {
            "Protected file needs a direct chat request"
        } else {
            match batch.issues[0].0 {
                CorrectionKind::Replay => "Duplicate action blocked",
                CorrectionKind::Conflict => "Conflicting tool batch blocked",
                CorrectionKind::Loop => "Repeated tool call blocked",
                CorrectionKind::TaskList => "Task list required",
                CorrectionKind::Plan => "Plan submission rejected",
                CorrectionKind::Parse | CorrectionKind::InvalidCall => "Malformed tool call",
                _ => "Invalid tool arguments",
            }
        };
        let notice = if protected && retry {
            "Protected .env access requires a direct chat request. No calls ran in this batch. Continuing without that action.".to_owned()
        } else if retry {
            format!(
                "{reason}. No calls ran in this batch. Retrying ({attempt}/{}).",
                LIMIT - 1
            )
        } else {
            format!("{reason}. No calls ran in this batch. Stopping tool requests.")
        };
        (run.emit)(RunEvent::ToolBatchRejected { notice: &notice });
        for (kind, position, tool) in batch.issues {
            store
                .record_tool_correction(ToolCorrection {
                    kind,
                    position,
                    tool,
                    attempt,
                    retry,
                })
                .await?;
        }
        if !retry {
            return Ok(if protected {
                Next::Stop(PROTECTED)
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

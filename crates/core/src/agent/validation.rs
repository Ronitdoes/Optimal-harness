use super::*;

impl Agent<'_> {
    pub(super) fn bind_calls(
        &self,
        assistant: &Message,
        tools: &[ToolDefinition],
    ) -> Result<Vec<BoundCall>, RunError> {
        let calls: Vec<_> = assistant
            .content
            .iter()
            .filter_map(|block| match block {
                Content::ToolCall(call) => Some(call),
                _ => None,
            })
            .collect();
        Ok(Run::validate_calls(&calls, tools, self.policy)?
            .into_iter()
            .map(|call| BoundCall {
                manual: !is_harness_tool(call.name()) && self.policy.requires_approval(&call),
                call,
            })
            .collect())
    }
}
pub(super) fn is_harness_tool(name: &str) -> bool {
    matches!(
        name,
        context::READ_OUTPUT | MANAGE_TASKS_TOOL | SUBMIT_PLAN_TOOL | ASK_USER
    )
}

impl Run<'_> {
    pub(super) fn validate_calls(
        calls: &[&ToolCall],
        tools: &[ToolDefinition],
        policy: &dyn ToolPolicy,
    ) -> Result<Vec<ValidatedCall>, RunError> {
        let mut ids = BTreeSet::new();
        let mut validated = Vec::with_capacity(calls.len());
        for call in calls {
            if !ids.insert(&call.id) {
                return Err(ModelError::Protocol("duplicate tool call id").into());
            }
            let tool = tools
                .iter()
                .find(|tool| tool.name == call.name)
                .ok_or_else(|| RunError::Tool {
                    tool: diagnostic_name(&call.name),
                    source: policy.unoffered_tool(&call.name),
                })?;
            let valid = tool.validate(call).map_err(|source| RunError::Tool {
                tool: diagnostic_name(&tool.name),
                source,
            })?;
            if valid.name() == ASK_USER {
                QuestionForm::from_call(&valid).map_err(|message| RunError::Tool {
                    tool: ASK_USER.into(),
                    source: ToolError::InvalidArguments(message),
                })?;
            }
            validated.push(valid);
        }
        Ok(validated)
    }
}

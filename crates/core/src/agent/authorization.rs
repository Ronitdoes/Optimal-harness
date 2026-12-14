use super::*;

impl Run<'_> {
    pub(super) async fn authorize(
        &mut self,
        policy: &dyn ToolPolicy,
        store: &mut dyn SessionStore,
        calls: &[BatchCall],
    ) -> Result<Vec<Option<ToolOutcome>>, RunError> {
        self.transition(RunState::AwaitingApproval)?;
        let mut decisions = Vec::with_capacity(calls.len());
        for entry in calls {
            self.fence.check()?;
            let call = &entry.bound.call;
            let Some(id) = entry.approval_id else {
                let decision = if is_harness_tool(call.name()) {
                    Decision::Allow
                } else {
                    self.fence.wait(policy.authorize(call)).await?
                };
                let decision = if decision == Decision::Allow && entry.bound.manual {
                    self.fence.wait(policy.approve_ephemeral(call)).await?
                } else {
                    decision
                };
                decisions.push((decision == Decision::Deny).then_some(ToolOutcome::Denied));
                continue;
            };
            let bound = &entry.bound;
            let mut state = store.call(id, bound.clone(), CallUpdate::Inspect).await?;
            if matches!(state, CallState::Pending | CallState::Approved) {
                let decision = if is_harness_tool(call.name()) {
                    Decision::Allow
                } else {
                    self.fence.wait(policy.authorize(call)).await?
                };
                state = match (state, decision, bound.manual) {
                    (CallState::Approved, Decision::Deny, _) => {
                        store
                            .call(id, bound.clone(), CallUpdate::Invalidate)
                            .await?
                    }
                    (CallState::Pending, Decision::Allow, true) => {
                        (self.emit)(RunEvent::ApprovalRequested { id, call });
                        self.fence
                            .wait(wait_for_decision(store, id, bound))
                            .await??
                    }
                    (CallState::Pending, decision, _) => {
                        let decided = store
                            .call(id, bound.clone(), CallUpdate::Decide(decision))
                            .await?;
                        if decided == CallState::Approved && decision == Decision::Deny {
                            store
                                .call(id, bound.clone(), CallUpdate::Invalidate)
                                .await?
                        } else {
                            decided
                        }
                    }
                    (state, _, _) => state,
                };
            }
            decisions.push(match state {
                CallState::Approved => None,
                CallState::Denied => Some(ToolOutcome::Denied),
                CallState::Invalidated => Some(ToolOutcome::Skipped),
                CallState::Recorded(outcome) => Some(outcome),
                _ => {
                    return Err(SessionError(
                        "tool approval did not reach an executable state".into(),
                    )
                    .into());
                }
            });
        }
        Ok(decisions)
    }
}
pub(super) async fn wait_for_decision(
    store: &mut dyn SessionStore,
    id: i64,
    bound: &BoundCall,
) -> Result<CallState, SessionError> {
    loop {
        let state = store.call(id, bound.clone(), CallUpdate::Inspect).await?;
        if state != CallState::Pending {
            return Ok(state);
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

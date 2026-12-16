use super::*;

fn state_to_decision(state: CallState) -> Result<Option<ToolOutcome>, RunError> {
    match state {
        CallState::Approved => Ok(None),
        CallState::Denied => Ok(Some(ToolOutcome::Denied)),
        CallState::Invalidated => Ok(Some(ToolOutcome::Skipped)),
        CallState::Recorded(outcome) => Ok(Some(outcome)),
        _ => Err(SessionError("tool approval did not reach an executable state".into()).into()),
    }
}

async fn flush_decides(
    store: &mut dyn SessionStore,
    pending: &mut Vec<(usize, i64, BoundCall, Decision)>,
    decisions: &mut [Option<Option<ToolOutcome>>],
) -> Result<(), RunError> {
    if pending.is_empty() {
        return Ok(());
    }
    let items = pending
        .iter()
        .map(|(_, id, bound, decision)| (*id, bound.clone(), *decision))
        .collect();
    let states = store.decide_calls(items).await?;
    for ((slot, _, _, _), state) in pending.drain(..).zip(states) {
        decisions[slot] = Some(state_to_decision(state)?);
    }
    Ok(())
}

impl Run<'_> {
    pub(super) async fn authorize(
        &mut self,
        policy: &dyn ToolPolicy,
        store: &mut dyn SessionStore,
        calls: &[BatchCall],
    ) -> Result<Vec<Option<ToolOutcome>>, RunError> {
        let _timer = crate::perf::APPROVAL_NS.timer();
        self.transition(RunState::AwaitingApproval)?;
        let inspect_inputs: Vec<_> = calls
            .iter()
            .filter_map(|entry| entry.approval_id.map(|id| (id, entry.bound.clone())))
            .collect();
        let mut inspected = if inspect_inputs.is_empty() {
            Vec::new()
        } else {
            store.inspect_calls(inspect_inputs).await?
        }
        .into_iter();

        let mut decisions: Vec<Option<Option<ToolOutcome>>> = vec![None; calls.len()];
        let mut pending_decides: Vec<(usize, i64, BoundCall, Decision)> = Vec::new();

        for (slot, entry) in calls.iter().enumerate() {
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
                decisions[slot] = Some((decision == Decision::Deny).then_some(ToolOutcome::Denied));
                continue;
            };
            let bound = &entry.bound;
            let state = inspected.next().expect("inspected state for approval_id");
            if !matches!(state, CallState::Pending | CallState::Approved) {
                decisions[slot] = Some(state_to_decision(state)?);
                continue;
            }
            let decision = if is_harness_tool(call.name()) {
                Decision::Allow
            } else {
                self.fence.wait(policy.authorize(call)).await?
            };
            match (state, decision, bound.manual) {
                (CallState::Approved, Decision::Deny, _) => {
                    flush_decides(store, &mut pending_decides, &mut decisions).await?;
                    let state = store
                        .call(id, bound.clone(), CallUpdate::Invalidate)
                        .await?;
                    decisions[slot] = Some(state_to_decision(state)?);
                }
                (CallState::Pending, Decision::Allow, true) => {
                    flush_decides(store, &mut pending_decides, &mut decisions).await?;
                    (self.emit)(RunEvent::ApprovalRequested { id, call });
                    let state = self
                        .fence
                        .wait(wait_for_decision(store, id, bound))
                        .await??;
                    decisions[slot] = Some(state_to_decision(state)?);
                }
                (CallState::Pending, decision, _) => {
                    pending_decides.push((slot, id, bound.clone(), decision));
                }
                (state, _, _) => {
                    decisions[slot] = Some(state_to_decision(state)?);
                }
            }
        }
        flush_decides(store, &mut pending_decides, &mut decisions).await?;
        Ok(decisions
            .into_iter()
            .map(|entry| entry.expect("populated approval decision"))
            .collect())
    }
}

pub(super) async fn wait_for_decision(
    store: &mut dyn SessionStore,
    id: i64,
    bound: &BoundCall,
) -> Result<CallState, SessionError> {
    if let Some(state) = store.resolve_decision_direct(id, bound).await? {
        return Ok(state);
    }
    // A decision may already be in flight when the approval event is delivered.
    // Keep the existing steady-state polling rate for interactive decisions.
    let mut updates = store.approval_updates();
    store.request_decision(id).await?;
    let mut delay = Duration::from_millis(8);
    loop {
        let state = store.call(id, bound.clone(), CallUpdate::Inspect).await?;
        if state != CallState::Pending {
            return Ok(state);
        }
        if let Some(rx) = updates.as_mut() {
            // Separate CLI processes can still decide through the same database.
            if matches!(tokio::time::timeout(delay, rx.changed()).await, Ok(Err(_))) {
                updates = None;
            }
        } else {
            tokio::time::sleep(delay).await;
        }
        delay = (delay * 2).min(Duration::from_millis(100));
    }
}

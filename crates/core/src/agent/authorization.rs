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
        let mut pending_manual: Vec<(usize, i64, &BoundCall)> = Vec::new();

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
                    pending_manual.push((slot, id, bound));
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
        if !pending_manual.is_empty() {
            // Emit every manual approval request up front so clients can observe
            // and resolve disjoint parallel edits without serial round-trips.
            for &(_, id, bound) in &pending_manual {
                (self.emit)(RunEvent::ApprovalRequested {
                    id,
                    call: &bound.call,
                });
            }
            if pending_manual.len() == 1 {
                let (slot, id, bound) = pending_manual[0];
                let state = self
                    .fence
                    .wait(wait_for_decision(store, id, bound))
                    .await??;
                decisions[slot] = Some(state_to_decision(state)?);
            } else {
                let states = self
                    .fence
                    .wait(wait_for_decisions(store, &pending_manual))
                    .await??;
                for ((slot, _, _), state) in pending_manual.into_iter().zip(states) {
                    decisions[slot] = Some(state_to_decision(state)?);
                }
            }
        }
        Ok(decisions
            .into_iter()
            .map(|entry| entry.expect("populated approval decision"))
            .collect())
    }
}

async fn wait_for_decisions(
    store: &mut dyn SessionStore,
    pending: &[(usize, i64, &BoundCall)],
) -> Result<Vec<CallState>, SessionError> {
    let mut resolved: Vec<Option<CallState>> = vec![None; pending.len()];
    let mut waiting = Vec::new();
    for (idx, &(_, id, bound)) in pending.iter().enumerate() {
        if let Some(state) = store.resolve_decision_direct(id, bound).await? {
            resolved[idx] = Some(state);
        } else {
            waiting.push(idx);
        }
    }
    if waiting.is_empty() {
        return Ok(resolved.into_iter().map(Option::unwrap).collect());
    }
    let mut updates = store.approval_updates();
    for &idx in &waiting {
        let (_, id, _) = pending[idx];
        store.request_decision(id).await?;
    }
    let mut delay = Duration::from_millis(8);
    while !waiting.is_empty() {
        let inputs: Vec<_> = waiting
            .iter()
            .map(|&idx| (pending[idx].1, pending[idx].2.clone()))
            .collect();
        let states = store.inspect_calls(inputs).await?;
        let mut still_waiting = Vec::new();
        for (idx, state) in waiting.into_iter().zip(states) {
            if state != CallState::Pending {
                resolved[idx] = Some(state);
            } else {
                still_waiting.push(idx);
            }
        }
        waiting = still_waiting;
        if waiting.is_empty() {
            break;
        }
        if let Some(rx) = updates.as_mut() {
            if matches!(tokio::time::timeout(delay, rx.changed()).await, Ok(Err(_))) {
                updates = None;
            }
        } else {
            tokio::time::sleep(delay).await;
        }
        delay = (delay * 2).min(Duration::from_millis(100));
    }
    Ok(resolved.into_iter().map(Option::unwrap).collect())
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

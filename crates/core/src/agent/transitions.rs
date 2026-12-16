use super::*;

impl Run<'_> {
    pub(super) fn transition(&mut self, next: RunState) -> Result<(), RunError> {
        transition(&mut self.state, self.emit, next)
    }
}
pub(super) fn transition(
    state: &mut RunState,
    emit: &mut (dyn FnMut(RunEvent<'_>) + Send),
    next: RunState,
) -> Result<(), RunError> {
    check_transition(*state, next)?;
    *state = next;
    emit(RunEvent::State(next));
    Ok(())
}

pub(super) fn check_transition(from: RunState, to: RunState) -> Result<(), RunError> {
    use RunState::*;
    if matches!(
        (from, to),
        (
            Idle | WaitingForModel | StreamingResponse | ValidatingTools | RecordingResults,
            PreparingContext
        ) | (Idle, ValidatingTools)
            | (PreparingContext, WaitingForModel)
            | (WaitingForModel, StreamingResponse)
            | (StreamingResponse, ValidatingTools)
            | (
                PreparingContext | WaitingForModel | StreamingResponse | ValidatingTools,
                Completed
            )
            | (ValidatingTools, AwaitingApproval | WaitingForUser)
            | (WaitingForUser, AwaitingApproval)
            | (AwaitingApproval, ExecutingTools)
            | (ExecutingTools, RecordingResults)
            | (_, Cancelled | Failed | Interrupted | LimitReached)
    ) {
        Ok(())
    } else {
        Err(RunError::InvalidTransition { from, to })
    }
}

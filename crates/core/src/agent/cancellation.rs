use super::*;

pub(super) struct RunFence {
    pub(super) cancellation: CancellationToken,
    pub(super) deadline: Option<Instant>,
}

impl RunFence {
    pub(super) fn new(cancellation: &CancellationToken, wall_time: Duration) -> Self {
        Self {
            cancellation: cancellation.child_token(),
            deadline: Instant::now().checked_add(wall_time),
        }
    }

    pub(super) fn expired(&self) -> bool {
        self.deadline
            .is_some_and(|deadline| Instant::now() >= deadline)
    }

    pub(super) fn check(&self) -> Result<(), RunError> {
        self.check_until(self.deadline)
    }

    pub(super) fn check_until(&self, deadline: Option<Instant>) -> Result<(), RunError> {
        if self.cancellation.is_cancelled() {
            return Err(RunError::Cancelled);
        }
        if deadline.is_some_and(|deadline| Instant::now() >= deadline) {
            return Err(RunError::Limit(WALL_TIME));
        }
        Ok(())
    }

    pub(super) async fn wait<T>(&self, future: impl Future<Output = T>) -> Result<T, RunError> {
        self.wait_until(self.deadline, future).await
    }

    pub(super) async fn wait_until<T>(
        &self,
        deadline: Option<Instant>,
        future: impl Future<Output = T>,
    ) -> Result<T, RunError> {
        self.check_until(deadline)?;
        let expiry = async {
            match deadline {
                Some(deadline) => tokio::time::sleep_until(deadline).await,
                None => std::future::pending().await,
            }
        };
        tokio::select! {
            biased;
            () = self.cancellation.cancelled() => Err(RunError::Cancelled),
            () = expiry => Err(RunError::Limit(WALL_TIME)),
            output = future => Ok(output),
        }
    }
}

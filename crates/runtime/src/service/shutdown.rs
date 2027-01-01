use super::*;

impl Service {
    pub(super) async fn prepare_shutdown(&self) -> Result<Frame> {
        let _change = self.session_changes.lock().await;
        let mut live = self.live.lock().expect("service live state");
        ensure!(
            live.branches
                .values()
                .all(|branch| branch.controls.is_none()
                    || branch.activity.state == Some(RunState::WaitingForUser)),
            "The service has active runs. Finish or stop them before shutting down."
        );
        live.stopping = true;
        for branch in live.branches.values_mut() {
            if let Some(controls) = &branch.controls {
                controls.input.suspend.cancel();
            }
            if let Some(suggestion) = branch.in_flight_suggestion.take() {
                suggestion.cancellation.cancel();
            }
        }
        #[cfg(feature = "workspace")]
        let registries: Vec<_> = live
            .process_registries
            .drain()
            .map(|(_, registry)| registry)
            .collect();
        drop(live);
        #[cfg(feature = "workspace")]
        for registry in registries {
            registry.shutdown_all();
        }
        self.stop_managed_local_server();
        Ok(Frame::Accepted)
    }
}

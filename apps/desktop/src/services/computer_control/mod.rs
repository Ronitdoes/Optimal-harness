use optimal_runtime::service::extensions::ComputerControl;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;

#[cfg(unix)]
mod unix;
#[cfg(windows)]
mod windows;

const ESCAPE_WINDOW: Duration = Duration::from_millis(1500);

const BADGE_WIDTH: i32 = 196;
const BADGE_HEIGHT: i32 = 40;
const CURSOR_PERIOD_MS: u128 = 2000;

fn badge_cursor(elapsed: Duration) -> (f32, f32, f32) {
    let phase = (elapsed.as_millis() % CURSOR_PERIOD_MS) as f32 / CURSOR_PERIOD_MS as f32;
    let travel = (1.0 - (phase * std::f32::consts::TAU).cos()) * 0.5;
    let ripple = ((phase - 0.5) * 4.0).clamp(0.0, 1.0);
    (4.0 * travel, -3.0 * travel, ripple)
}

pub(crate) struct ActiveControl(pub(crate) tokio_util::sync::CancellationToken);
impl gpui_kit::Global for ActiveControl {}

#[derive(Default)]
pub(crate) struct StopKeys {
    first: Option<Instant>,
    count: u8,
}

impl StopKeys {
    pub(crate) fn press(&mut self, now: Instant) -> bool {
        if self
            .first
            .is_none_or(|start| now.duration_since(start) > ESCAPE_WINDOW)
        {
            self.first = Some(now);
            self.count = 0;
        }
        self.count += 1;
        if self.count < 3 {
            return false;
        }
        *self = Self::default();
        true
    }
}

pub(crate) fn listen(
    app: &mut gpui_kit::App,
    runtime: &tokio::runtime::Handle,
    mut incoming: mpsc::Receiver<ComputerControl>,
) {
    let runtime = runtime.clone();
    app.spawn(async move |cx| {
        while let Some(control) = incoming.recv().await {
            if control.stop.is_cancelled() || control.ready.is_closed() {
                continue;
            }
            let stop = control.stop.clone();
            cx.update(|app| app.set_global(ActiveControl(stop.clone())));
            #[cfg(windows)]
            if runtime
                .spawn_blocking(move || windows::show(control))
                .await
                .is_err()
            {
                stop.cancel();
            }
            #[cfg(unix)]
            unix::show(cx, &runtime, control).await;
            cx.update(|app| {
                app.remove_global::<ActiveControl>();
            });
        }
    })
    .detach();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cursor_glides_to_the_click_and_returns_to_rest() {
        let frame = |ms| badge_cursor(Duration::from_millis(ms));
        assert_eq!(frame(0), (0., 0., 0.));
        assert_eq!(frame(1000), (4., -3., 0.));
        assert_eq!(frame(1250).2, 0.5);
        assert_eq!(frame(2000), frame(0));
    }

    #[test]
    fn stop_needs_three_presses_in_one_window_and_resets() {
        let mut keys = StopKeys::default();
        let first = Instant::now();
        let last = first + ESCAPE_WINDOW;
        assert!(!keys.press(first));
        assert!(!keys.press(first + ESCAPE_WINDOW / 2));
        assert!(keys.press(last));
        assert!(!keys.press(last));
        assert!(!keys.press(last + ESCAPE_WINDOW));
        let late = last + ESCAPE_WINDOW + Duration::from_nanos(1);
        assert!(!keys.press(late));
        assert!(!keys.press(late));
        assert!(keys.press(late));
    }
}

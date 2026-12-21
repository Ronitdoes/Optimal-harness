use std::time::{Duration, Instant};
use tokio_util::sync::CancellationToken;

const CONFLICT_WAIT: Duration = Duration::from_secs(2);
const MAX_RECHECK: Duration = Duration::from_millis(40);

pub(crate) fn wait<T, E>(
    cancel: &CancellationToken,
    cancelled: E,
    busy: impl Fn(&E) -> bool,
    mut acquire: impl FnMut() -> Result<T, E>,
) -> Result<T, E> {
    let deadline = Instant::now() + CONFLICT_WAIT;
    let mut delay = Duration::from_millis(2);
    loop {
        if cancel.is_cancelled() {
            return Err(cancelled);
        }
        match acquire() {
            Err(error) if busy(&error) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(error);
                }
                std::thread::sleep(delay.min(remaining));
                delay = (delay * 2).min(MAX_RECHECK);
            }
            result => return result,
        }
    }
}

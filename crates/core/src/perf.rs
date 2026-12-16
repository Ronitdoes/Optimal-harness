//! Process-local, opt-in diagnostics. Only fixed counters are emitted, never request content.
use std::{
    sync::atomic::{AtomicBool, AtomicU64, Ordering::Relaxed},
    time::Instant,
};

static ENABLED: AtomicBool = AtomicBool::new(false);
pub fn enable() {
    ENABLED.store(true, Relaxed);
}
pub fn enabled() -> bool {
    ENABLED.load(Relaxed)
}

macro_rules! metrics {
    ($($name:ident),+) => {
        $(pub static $name: Metric = Metric(AtomicU64::new(0));)+
        pub fn snapshot() -> serde_json::Value {
            serde_json::json!({$(stringify!($name): $name.0.load(Relaxed)),+})
        }
    }
}
metrics!(
    INIT_NS,
    WORKSPACE_NS,
    CREDENTIAL_NS,
    PROVIDER_NS,
    CONTEXT_NS,
    MODEL_NS,
    TOOL_NS,
    APPROVAL_NS,
    SQLITE_NS,
    GIT_NS,
    GIT_FILTER_NS,
    SHUTDOWN_NS,
    FILE_OPENS,
    DIRECTORY_OPENS,
    READS,
    REQUEST_BYTES,
    CACHE_HITS,
    ALLOCATIONS,
    ALLOCATED_BYTES
);
pub struct Metric(AtomicU64);
impl Metric {
    pub fn add(&self, n: u64) {
        if enabled() {
            self.0.fetch_add(n, Relaxed);
        }
    }
    pub fn timer(&'static self) -> Timer {
        Timer(self, enabled().then(Instant::now))
    }
}
pub struct Timer(&'static Metric, Option<Instant>);
impl Drop for Timer {
    fn drop(&mut self) {
        if let Some(start) = self.1 {
            self.0.add(start.elapsed().as_nanos() as u64);
        }
    }
}

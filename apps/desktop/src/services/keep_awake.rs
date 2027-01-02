use std::sync::{
    Arc, Condvar, Mutex,
    atomic::{AtomicBool, Ordering},
};

struct State {
    active: bool,
    stop: bool,
}

pub(crate) struct KeepAwake {
    enabled: AtomicBool,
    active: AtomicBool,
    state: Arc<(Mutex<State>, Condvar)>,
    worker: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl KeepAwake {
    pub(crate) fn new(initial_enabled: bool) -> Self {
        Self {
            enabled: AtomicBool::new(initial_enabled),
            active: AtomicBool::new(false),
            state: Arc::new((
                Mutex::new(State {
                    active: false,
                    stop: false,
                }),
                Condvar::new(),
            )),
            worker: Mutex::new(None),
        }
    }

    pub(crate) fn set_enabled(&self, enabled: bool) {
        self.enabled.store(enabled, Ordering::Release);
        if !enabled {
            self.set_active(false);
        }
    }

    #[cfg(test)]
    pub(crate) fn enabled(&self) -> bool {
        self.enabled.load(Ordering::Acquire)
    }

    pub(crate) fn set_active(&self, active: bool) {
        let wanted = active && self.enabled.load(Ordering::Acquire);
        if self.active.swap(wanted, Ordering::AcqRel) == wanted {
            return;
        }
        if wanted {
            let mut worker = self.worker.lock().unwrap();
            if worker.is_none() {
                let shared = self.state.clone();
                *worker = std::thread::Builder::new()
                    .name("optimal-keep-awake".into())
                    .spawn(move || run_worker(shared))
                    .ok();
            }
        }
        let (lock, condvar) = &*self.state;
        let mut guard = lock.lock().unwrap();
        guard.active = wanted;
        condvar.notify_all();
    }
}

impl Drop for KeepAwake {
    fn drop(&mut self) {
        self.enabled.store(false, Ordering::Release);
        self.active.store(false, Ordering::Release);
        {
            let (lock, condvar) = &*self.state;
            let mut guard = lock.lock().unwrap();
            guard.active = false;
            guard.stop = true;
            condvar.notify_all();
        }
        if let Some(handle) = self.worker.lock().unwrap().take() {
            let _ = handle.join();
        }
    }
}

#[cfg(windows)]
fn run_worker(shared: Arc<(Mutex<State>, Condvar)>) {
    use windows_sys::Win32::System::Power::{
        ES_CONTINUOUS, ES_SYSTEM_REQUIRED, SetThreadExecutionState,
    };
    let (lock, condvar) = &*shared;
    let mut held = false;
    let mut guard = lock.lock().unwrap();
    loop {
        if guard.active != held {
            let flags = if guard.active {
                ES_CONTINUOUS | ES_SYSTEM_REQUIRED
            } else {
                ES_CONTINUOUS
            };
            unsafe {
                SetThreadExecutionState(flags);
            }
            held = guard.active;
        }
        if guard.stop {
            break;
        }
        guard = condvar.wait(guard).unwrap();
    }
    if held {
        unsafe {
            SetThreadExecutionState(ES_CONTINUOUS);
        }
    }
}

#[cfg(target_os = "macos")]
fn run_worker(shared: Arc<(Mutex<State>, Condvar)>) {
    use std::process::{Child, Command, Stdio};
    let (lock, condvar) = &*shared;
    let mut child: Option<Child> = None;
    let mut guard = lock.lock().unwrap();
    loop {
        if guard.active && child.is_none() {
            let pid = std::process::id().to_string();
            child = Command::new("/usr/bin/caffeinate")
                .args(["-i", "-w", &pid])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok();
        } else if !guard.active
            && let Some(mut running) = child.take()
        {
            let _ = running.kill();
            let _ = running.wait();
        }
        if guard.stop {
            break;
        }
        guard = condvar.wait(guard).unwrap();
    }
    if let Some(mut running) = child.take() {
        let _ = running.kill();
        let _ = running.wait();
    }
}

#[cfg(all(unix, not(target_os = "macos")))]
fn run_worker(shared: Arc<(Mutex<State>, Condvar)>) {
    use std::process::{Child, Command, Stdio};
    let (lock, condvar) = &*shared;
    let mut child: Option<Child> = None;
    let mut guard = lock.lock().unwrap();
    loop {
        if guard.active && child.is_none() {
            child = Command::new("systemd-inhibit")
                .args([
                    "--what=idle",
                    "--who=Optimal",
                    "--why=Running a chat",
                    "sleep",
                    "infinity",
                ])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .ok();
        } else if !guard.active
            && let Some(mut running) = child.take()
        {
            let _ = running.kill();
            let _ = running.wait();
        }
        if guard.stop {
            break;
        }
        guard = condvar.wait(guard).unwrap();
    }
    if let Some(mut running) = child.take() {
        let _ = running.kill();
        let _ = running.wait();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keep_awake_toggles_cleanly_and_clears_on_disable() {
        let guard = KeepAwake::new(false);
        assert!(!guard.enabled());
        guard.set_active(true);
        assert!(!guard.active.load(Ordering::Acquire));

        guard.set_enabled(true);
        guard.set_active(true);
        assert!(guard.active.load(Ordering::Acquire));
        guard.set_active(true);
        guard.set_enabled(false);
        assert!(!guard.active.load(Ordering::Acquire));
    }
}

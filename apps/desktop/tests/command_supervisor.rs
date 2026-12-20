#![cfg(target_os = "linux")]

use optimal_core::tools::ToolOutcome;
use std::{
    fs::File,
    io::{Read, Write},
    os::{fd::OwnedFd, unix::net::UnixStream},
    process::{Command, Stdio},
    time::Duration,
};

#[test]
fn desktop_supervisor_starts_without_a_display_and_filters_credentials() {
    let project = tempfile::tempdir().unwrap();
    let lease = File::open(project.path()).unwrap();
    lease.try_lock().unwrap();
    let (mut socket, peer) = UnixStream::pair().unwrap();
    socket
        .set_read_timeout(Some(Duration::from_secs(10)))
        .unwrap();
    let mut child = Command::new(env!("CARGO_BIN_EXE_optimal-desktop"))
        .arg("--optimal-command-supervisor")
        .env_clear()
        .env("OPTIMAL_TEST_SECRET", "test-value")
        .current_dir(project.path())
        .stdin(OwnedFd::from(peer))
        .stdout(Stdio::null())
        .stderr(lease)
        .spawn()
        .unwrap();
    socket
        .write_all(
            br#"{"command":"printf '%s' ${OPTIMAL_TEST_SECRET-filtered}"}
"#,
        )
        .unwrap();
    let mut reply = Vec::new();
    socket.read_to_end(&mut reply).unwrap();
    assert!(child.wait().unwrap().success());
    let outcome: ToolOutcome = serde_json::from_slice(&reply).unwrap();
    assert!(matches!(outcome, ToolOutcome::Success { result } if result["stdout"] == "filtered"));
}

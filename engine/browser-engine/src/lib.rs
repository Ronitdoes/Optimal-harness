pub mod agent;
#[cfg(feature = "cef")]
mod cef_runtime;
pub mod policy;
pub mod profile;
pub mod protocol;

use protocol::{EngineMsg, HostMsg, MAX_CONTROL_LINE_BYTES, PROTOCOL_VERSION, read_bounded_line};
use std::io::{self, BufReader, Write};

#[cfg(feature = "cef")]
pub fn run_browser(windows_sandbox_info: *mut std::ffi::c_void) -> i32 {
    use std::{sync::mpsc, thread, time::Duration};

    let (in_tx, in_rx) = mpsc::sync_channel::<HostMsg>(64);
    let (out_tx, out_rx) = mpsc::sync_channel::<EngineMsg>(32);

    thread::spawn(move || {
        let mut stdin = BufReader::new(io::stdin().lock());
        while let Ok(Some(line)) = read_bounded_line(&mut stdin, MAX_CONTROL_LINE_BYTES) {
            let Ok(msg) = serde_json::from_str::<HostMsg>(&line) else {
                break;
            };
            if in_tx.send(msg).is_err() {
                break;
            }
        }
        let _ = in_tx.send(HostMsg::Shutdown);
    });

    thread::spawn(move || {
        let mut stdout = io::stdout().lock();
        while let Ok(msg) = out_rx.recv() {
            let Ok(mut bytes) = serde_json::to_vec(&msg) else {
                continue;
            };
            bytes.push(b'\n');
            if stdout.write_all(&bytes).is_err() || stdout.flush().is_err() {
                break;
            }
        }
    });

    let Ok(HostMsg::Hello {
        protocol_version,
        profile_dir,
        allow_persistent_profile,
    }) = in_rx.recv()
    else {
        return 1;
    };
    if protocol_version != PROTOCOL_VERSION {
        let _ = out_tx.try_send(EngineMsg::Error {
            message: "Unsupported IPC protocol version.".into(),
        });
        return 1;
    }

    let mut runtime = cef_runtime::Runtime::initialize(
        profile_dir.as_deref().map(std::path::Path::new),
        allow_persistent_profile,
        out_tx,
        windows_sandbox_info,
    );
    loop {
        runtime.pump();
        match in_rx.recv_timeout(Duration::from_millis(16)) {
            Ok(msg) => {
                if !runtime.handle(msg) {
                    break;
                }
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
            Err(mpsc::RecvTimeoutError::Disconnected) => break,
        }
    }
    0
}

#[cfg(not(feature = "cef"))]
pub fn run_browser(_windows_sandbox_info: *mut std::ffi::c_void) -> i32 {
    let mut stdin = BufReader::new(io::stdin().lock());
    let mut stdout = io::stdout().lock();
    while let Ok(Some(line)) = read_bounded_line(&mut stdin, MAX_CONTROL_LINE_BYTES) {
        let Ok(msg) = serde_json::from_str::<HostMsg>(&line) else {
            break;
        };
        let reply = match msg {
            HostMsg::Hello {
                protocol_version, ..
            } if protocol_version == PROTOCOL_VERSION => EngineMsg::Error {
                message: "Built without CEF feature.".into(),
            },
            HostMsg::Shutdown => EngineMsg::Closed,
            _ => continue,
        };
        let Ok(mut bytes) = serde_json::to_vec(&reply) else {
            break;
        };
        bytes.push(b'\n');
        let _ = stdout.write_all(&bytes);
        let _ = stdout.flush();
        break;
    }
    1
}

pub mod agent;
#[cfg(feature = "cef")]
mod cef_runtime;
pub mod linux_sandbox;
pub mod policy;
pub mod profile;
pub mod protocol;

use protocol::{EngineMsg, HostMsg, MAX_CONTROL_LINE_BYTES, PROTOCOL_VERSION, read_bounded_line};
use std::io::{self, BufReader, Write};

#[cfg(all(windows, feature = "cef"))]
#[unsafe(no_mangle)]
pub unsafe extern "C" fn RunWinMain(
    h_instance: *mut std::ffi::c_void,
    _lp_cmd_line: *mut u16,
    _n_cmd_show: i32,
    sandbox_info: *mut std::ffi::c_void,
    _version_info: *mut std::ffi::c_void,
) -> i32 {
    let _ = cef::api_hash(cef::sys::CEF_API_VERSION_LAST, 0);
    let main_args = cef::MainArgs {
        instance: cef::sys::HINSTANCE(h_instance.cast()),
    };
    let mut app = cef_runtime::subprocess_app();
    let exit_code = cef::execute_process(Some(&main_args), Some(&mut app), sandbox_info.cast());
    if exit_code >= 0 {
        return exit_code;
    }
    run_browser_with_args(sandbox_info, Some(main_args))
}

#[cfg(feature = "cef")]
pub fn run_helper(windows_sandbox_info: *mut std::ffi::c_void) -> i32 {
    cef_runtime::run_helper(windows_sandbox_info)
}

#[cfg(not(feature = "cef"))]
pub fn run_helper(_windows_sandbox_info: *mut std::ffi::c_void) -> i32 {
    1
}

#[cfg(feature = "cef")]
pub fn run_browser(windows_sandbox_info: *mut std::ffi::c_void) -> i32 {
    run_browser_with_args(windows_sandbox_info, None)
}

#[cfg(feature = "cef")]
fn run_browser_with_args(
    windows_sandbox_info: *mut std::ffi::c_void,
    main_args_override: Option<cef::MainArgs>,
) -> i32 {
    #[cfg(unix)]
    if std::env::args_os().any(|arg| arg.to_string_lossy().starts_with("--type=")) {
        return cef_runtime::run_helper(windows_sandbox_info);
    }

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

    let writer = thread::spawn(move || {
        let mut stdout = io::stdout().lock();
        while let Ok(msg) = out_rx.recv() {
            let done = matches!(msg, EngineMsg::Closed);
            let Ok(mut bytes) = serde_json::to_vec(&msg) else {
                if done {
                    break;
                }
                continue;
            };
            bytes.push(b'\n');
            if stdout.write_all(&bytes).is_err() || stdout.flush().is_err() || done {
                break;
            }
        }
    });

    let Ok(HostMsg::Hello {
        protocol_version,
        profile_dir,
        allow_persistent_profile,
        frame_slot_dir,
    }) = in_rx.recv()
    else {
        return 1;
    };
    if protocol_version != PROTOCOL_VERSION {
        let _ = out_tx.try_send(EngineMsg::Error {
            message: "Unsupported IPC protocol version.".into(),
        });
        drop(out_tx);
        let _ = writer.join();
        return 1;
    }

    let mut runtime = cef_runtime::Runtime::initialize(
        profile_dir.as_deref().map(std::path::Path::new),
        allow_persistent_profile,
        frame_slot_dir.as_deref().map(std::path::PathBuf::from),
        out_tx,
        windows_sandbox_info,
        main_args_override,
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
    drop(runtime);
    let _ = writer.join();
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

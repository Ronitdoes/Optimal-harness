use super::*;
use std::{
    io::{Read, Write},
    net::TcpListener,
};

#[tokio::test]
async fn missing_http_body_reports_not_found() {
    let dir = scratch();
    let run = workspace(dir.path()).start_run();
    let args = json!({"method":"POST", "url":"http://127.0.0.1:1/", "body_file":"missing.txt"});
    assert!(matches!(
        tool(&run, "http_request", args).await,
        ToolOutcome::Failed { code: Some(ToolFailureCode::NotFound), message, .. } if message.contains("body_file")
    ));
}

#[test]
fn bg_http_fixture() {
    let Some(port_file) = std::env::var_os("OPTIMAL_BG_PORT_FILE") else {
        return;
    };
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    fs::write(port_file, port.to_string()).unwrap();

    for stream in listener.incoming().flatten() {
        let mut stream = stream;
        let mut buf = [0u8; 4096];
        let n = stream.read(&mut buf).unwrap_or(0);
        let req = String::from_utf8_lossy(&buf[..n]);
        if req.starts_with("GET /health ") {
            let body = r#"{"ok":true}"#;
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        } else if req.starts_with("POST /echo ") {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or("");
            let resp = format!(
                "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            let _ = stream.write_all(resp.as_bytes());
        } else {
            let _ = stream.write_all(
                b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n",
            );
        }
    }
}

#[test]
fn bg_exit_fixture() {
    let Some(marker) = std::env::var_os("OPTIMAL_BG_EXIT_MARKER") else {
        return;
    };
    println!("EXITING_SOON {marker:?}");
    std::process::exit(42);
}

#[tokio::test]
async fn bg_process_survives_across_runs_wait_for_port_owner_and_http_request_work() {
    let scratch = scratch();
    let root = scratch.path();
    let port_file = root.join("server.port");
    let external = super::scratch();
    let body_file = external.path().join("payload.json");
    fs::write(&body_file, r#"{"productId":"p1","qty":2}"#).unwrap();

    let processes = ProcessRegistry::new();
    let grant = WorkspaceGrant {
        allow_write: true,
        allow_shell: true,
        full_control: true,
        protected_paths: vec!["protected.txt".into()],
        ..Default::default()
    };
    let ws1 = Workspace::open_with_processes(
        root,
        grant.clone(),
        WorkspacePrograms::discover(|_| false),
        false,
        processes.clone(),
    )
    .unwrap();
    let run1 = ws1.start_run();

    let exe = std::env::current_exe().unwrap();
    let cmd = format!(
        "set OPTIMAL_BG_PORT_FILE={}&& \"{}\" --exact windows::tests::processes::bg_http_fixture --nocapture",
        port_file.display(),
        exe.display()
    );
    let started = result(
        tool(
            &run1,
            "bg_process",
            json!({
                "action": "start",
                "command": cmd,
                "path":external.path(),
            }),
        )
        .await,
    );
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    assert_eq!(started["status"], "running");

    let deadline = Instant::now() + Duration::from_secs(10);
    let port: u16 = loop {
        if let Some(port) = fs::read_to_string(&port_file)
            .ok()
            .and_then(|text| text.trim().parse().ok())
        {
            break port;
        }
        assert!(
            Instant::now() < deadline,
            "the background fixture did not publish its port"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };

    let ready = result(
        tool(
            &run1,
            "wait_for",
            json!({
                "kind": "http",
                "url": format!("http://127.0.0.1:{port}/health"),
                "session_id": session_id,
                "timeout_ms": 10_000,
            }),
        )
        .await,
    );
    assert_eq!(ready["ready"], true);

    run1.finish_run().await;
    let ws2 = Workspace::open_with_processes(
        root,
        grant,
        WorkspacePrograms::discover(|_| false),
        false,
        processes.clone(),
    )
    .unwrap();
    let run2 = ws2.start_run();

    let list = result(tool(&run2, "bg_process", json!({"action": "list"})).await);
    let sessions = list["sessions"].as_array().unwrap();
    assert_eq!(sessions.len(), 1);
    assert_eq!(sessions[0]["status"], "running");
    assert!(
        sessions[0]["listening_ports"]
            .as_array()
            .unwrap()
            .contains(&json!(port)),
        "{list}"
    );

    let owner = result(
        tool(
            &run2,
            "bg_process",
            json!({"action": "port_owner", "port": port}),
        )
        .await,
    );
    assert_eq!(owner["in_use"], true);
    assert_eq!(owner["owners"][0]["session_id"], session_id);

    let post_inline = result(
        tool(
            &run2,
            "http_request",
            json!({
                "method": "POST",
                "url": format!("http://127.0.0.1:{port}/echo"),
                "headers": r#"{"Content-Type":"application/json"}"#,
                "body": r#"{"hello":"world","dollar":"$1"}"#,
            }),
        )
        .await,
    );
    assert_eq!(post_inline["status_code"], 200);
    assert_eq!(post_inline["body"], r#"{"hello":"world","dollar":"$1"}"#);

    let post_file = result(
        tool(
            &run2,
            "http_request",
            json!({
                "method": "POST",
                "url": format!("http://127.0.0.1:{port}/echo"),
                "body_file": body_file,
            }),
        )
        .await,
    );
    assert_eq!(post_file["status_code"], 200);
    assert_eq!(post_file["body"], r#"{"productId":"p1","qty":2}"#);

    let stopped = result(
        tool(
            &run2,
            "bg_process",
            json!({"action": "stop", "session_id": session_id}),
        )
        .await,
    );
    assert_eq!(stopped["stopped"], true);
    assert_eq!(stopped["status"], "exited");
}

#[tokio::test]
async fn bg_process_conpty_and_wait_for_early_exit_work() {
    let scratch = scratch();
    let root = scratch.path();
    let run = workspace(root).start_run();

    let started = result(
        tool(
            &run,
            "bg_process",
            json!({
                "action": "start",
                "command": "cmd.exe",
                "pty": true,
            }),
        )
        .await,
    );
    let pty_id = started["session_id"].as_str().unwrap().to_owned();
    assert_eq!(started["pty"], true);
    let _ = result(
        tool(
            &run,
            "bg_process",
            json!({
                "action": "write",
                "session_id": pty_id,
                "input": "echo CONPTY_PING_99",
            }),
        )
        .await,
    );
    let deadline = Instant::now() + Duration::from_secs(8);
    let mut found = false;
    while Instant::now() < deadline {
        let logs = result(
            tool(
                &run,
                "bg_process",
                json!({"action": "logs", "session_id": pty_id}),
            )
            .await,
        );
        if logs["text"].as_str().unwrap().contains("CONPTY_PING_99") {
            found = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert!(found, "ConPTY output did not contain expected marker");
    let _ = result(
        tool(
            &run,
            "bg_process",
            json!({"action": "stop", "session_id": pty_id}),
        )
        .await,
    );

    let exe = std::env::current_exe().unwrap();
    let die_cmd = format!(
        "set OPTIMAL_BG_EXIT_MARKER=yes&& \"{}\" --exact windows::tests::processes::bg_exit_fixture --nocapture",
        exe.display()
    );
    let dying = result(
        tool(
            &run,
            "bg_process",
            json!({"action": "start", "command": die_cmd}),
        )
        .await,
    );
    let dying_id = dying["session_id"].as_str().unwrap().to_owned();
    let wait_res = result(
        tool(
            &run,
            "wait_for",
            json!({
                "kind": "port",
                "port": 59999,
                "session_id": dying_id,
                "timeout_ms": 10_000,
            }),
        )
        .await,
    );
    assert_eq!(wait_res["kind"], "port");
    assert_eq!(wait_res["session_id"], dying_id);
    assert_eq!(wait_res["exited"], true);
    assert_eq!(wait_res["exit_code"], 42);
    assert_eq!(wait_res["ready"], false);
    assert!(wait_res["logs"].as_str().is_some());

    let missing_session = tool(
        &run,
        "bg_process",
        json!({"action": "logs", "session_id": "proc-missing"}),
    )
    .await;
    assert!(
        matches!(
            missing_session,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::NotFound),
                ref message
            } if message.contains("proc-missing") && !message.contains("Workspace path")
        ),
        "{missing_session:?}"
    );

    assert!(runner::self_termination_note("taskkill /F /IM node.exe", Some(u32::MAX)).is_some());
    assert!(
        runner::self_termination_note(
            "wmic process where \"CommandLine like '%x%'\" call terminate",
            Some(u32::MAX)
        )
        .is_some()
    );
    assert!(runner::self_termination_note("echo ok", Some(0)).is_none());

    let multiline = result(
        tool(
            &run,
            "bg_process",
            json!({
                "action": "start",
                "command": "ping -n 4 127.0.0.1 >nul\necho AFTER_DELAY_OK",
            }),
        )
        .await,
    );
    let multi_id = multiline["session_id"].as_str().unwrap().to_owned();
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut saw_after_delay = false;
    while Instant::now() < deadline {
        let logs = result(
            tool(
                &run,
                "bg_process",
                json!({"action": "logs", "session_id": multi_id}),
            )
            .await,
        );
        if logs["text"].as_str().unwrap().contains("AFTER_DELAY_OK") {
            saw_after_delay = true;
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    assert!(
        saw_after_delay,
        "multi-line bg_process did not finish cleanly"
    );
}

#[tokio::test]
async fn http_request_unreachable_port_returns_http_failed_and_bg_process_infers_argv() {
    let dir = scratch();
    let root = dir.path();
    let grant = WorkspaceGrant {
        allow_write: true,
        allow_shell: true,
        full_control: true,
        ..Default::default()
    };
    let ws = Workspace::open(root, grant, WorkspacePrograms::discover(|_| false)).unwrap();
    let run = ws.start_run();

    let err = tool(
        &run,
        "http_request",
        json!({
            "method": "GET",
            "url": "http://127.0.0.1:65530/",
            "timeout_seconds": 1
        }),
    )
    .await;
    assert!(
        matches!(
            err,
            ToolOutcome::Failed {
                code: Some(ToolFailureCode::HttpFailed),
                ..
            }
        ),
        "expected http_failed for unreachable port, got {err:?}"
    );

    let started = result(
        tool(
            &run,
            "bg_process",
            json!({
                "action": "start",
                "program": "cmd",
                "args": ["/C", "exit 0"]
            }),
        )
        .await,
    );
    assert!(started["session_id"].as_str().is_some(), "{started}");
}

#[tokio::test]
async fn pty_powershell_accepts_read_host_input_and_wait_for_log_match_and_exit() {
    let dir = scratch();
    let root = dir.path();
    let run = workspace(root).start_run();

    let started = result(
        tool(
            &run,
            "bg_process",
            json!({
                "action": "start",
                "shell": "powershell",
                "pty": true,
                "command": "Write-Output 'PROMPT_READY'; $v = Read-Host; Write-Output \"GOT:$v\""
            }),
        )
        .await,
    );
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    assert_eq!(started["pty"], true);

    let prompted = result(
        tool(
            &run,
            "wait_for",
            json!({
                "kind": "log_match",
                "session_id": session_id,
                "pattern": "PROMPT_READY",
                "timeout_ms": 10_000,
            }),
        )
        .await,
    );
    assert_eq!(prompted["matched"], true, "{prompted}");

    let _ = result(
        tool(
            &run,
            "bg_process",
            json!({
                "action": "write",
                "session_id": session_id,
                "input": "interactive-ok",
            }),
        )
        .await,
    );

    let echoed = result(
        tool(
            &run,
            "wait_for",
            json!({
                "kind": "log_match",
                "session_id": session_id,
                "pattern": "GOT:interactive-ok",
                "timeout_ms": 10_000,
            }),
        )
        .await,
    );
    assert_eq!(echoed["matched"], true, "{echoed}");

    let exited = result(
        tool(
            &run,
            "wait_for",
            json!({
                "kind": "process_exit",
                "session_id": session_id,
                "timeout_ms": 10_000,
            }),
        )
        .await,
    );
    assert_eq!(exited["exited"], true, "{exited}");
    assert_eq!(exited["exit_code"], 0, "{exited}");
}

#[tokio::test]
async fn bg_process_decodes_powershell_clixml_and_reports_specific_log_errors() {
    let dir = scratch();
    let run = workspace(dir.path()).start_run();
    let started = result(
        tool(
            &run,
            "bg_process",
            json!({
                "action": "start",
                "shell": "powershell",
                "command": "Get-Item 'missing-bg-fixture-file'"
            }),
        )
        .await,
    );
    let session_id = started["session_id"].as_str().unwrap().to_owned();
    let exited = result(
        tool(
            &run,
            "wait_for",
            json!({
                "kind": "process_exit",
                "session_id": session_id,
                "timeout_ms": 10_000,
            }),
        )
        .await,
    );
    let logs = exited["logs"].as_str().unwrap_or("");
    assert!(!logs.contains("CLIXML"), "{exited}");
    assert!(!logs.contains("_x000D_"), "{exited}");

    let bad_max = tool(
        &run,
        "bg_process",
        json!({
            "action": "logs",
            "session_id": session_id,
            "max_bytes": 0,
        }),
    )
    .await;
    assert!(
        matches!(&bad_max, ToolOutcome::Failed { message, .. } if message.contains("max_bytes")),
        "{bad_max:?}"
    );
    let bad_offset = tool(
        &run,
        "bg_process",
        json!({
            "action": "logs",
            "session_id": session_id,
            "offset": 999_999,
        }),
    )
    .await;
    assert!(
        matches!(&bad_offset, ToolOutcome::Failed { message, .. } if message.contains("offset")),
        "{bad_offset:?}"
    );
}

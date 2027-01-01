use super::*;
use optimal_core::{
    model::{Role, ToolCall},
    session::tool_message,
};
use std::fs;
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::TcpListener,
};

fn tracker(root: &Path) -> RunEditTracker {
    #[cfg(windows)]
    return Workspace::open(
        root,
        optimal_workspace::WorkspaceGrant {
            allow_shell: true,
            allow_write: true,
            ..Default::default()
        },
        Default::default(),
    )
    .unwrap()
    .start_run()
    .tracker();
    #[cfg(unix)]
    return Workspace::open_with_permissions(root, true, true)
        .unwrap()
        .tracker()
        .unwrap();
}

fn fixture(root: &Path, server: Value) -> Extensions {
    fs::write(
        root.join("mcp.json"),
        json!({"mcp":{"test":server}}).to_string(),
    )
    .unwrap();
    Extensions::discover(root, root, Some(tracker(root)), false)
}

fn call(name: &str, args: Value) -> (ToolCall, ValidatedCall) {
    let raw = ToolCall {
        id: format!("{name}-1"),
        name: name.into(),
        arguments: args.to_string(),
    };
    let bound = definitions()
        .iter()
        .find(|d| d.name == name)
        .unwrap()
        .validate(&raw)
        .unwrap();
    (raw, bound)
}

const COMPUTER: &str = "open-computer-use";
const DESKTOP_SERVER: &str = r#"
import json, sys
def read():
    return json.loads(sys.stdin.readline())
def reply(req, result):
    print(json.dumps(dict(jsonrpc="2.0",id=req["id"],result=result)), flush=True)
req=read()
assert req["method"]=="initialize"
reply(req, dict(protocolVersion="2025-03-26",capabilities=dict(tools={})))
assert read()["method"]=="notifications/initialized"
observed=None
while True:
    req=read()
    if req["method"]=="tools/list":
        reply(req,dict(tools=[dict(name=name,inputSchema=dict(type="object",required=["app"])) for name in ("get_app_state","click","type_text")]))
        continue
    assert req["method"]=="tools/call"
    args=req["params"]["arguments"]
    if req["params"]["name"]=="get_app_state":
        observed=(args["app"],req["id"])
        content=[dict(type="text",text="[7] button")]
        if args["include_screenshot"]:
            content.append(dict(type="image",mimeType="image/png",data="iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mNk+A8AAQUBAScY42YAAAAASUVORK5CYII="))
        reply(req,dict(content=content))
    elif observed and req["params"]["name"]=="type_text":
        assert args["text"]=="hello"
        reply(req,dict(content=[dict(type="text",text="typed\n[7] editor")]))
    elif args.get("element_index")=="8":
        sys.exit()
    elif args.get("element_index")=="9":
        import socket
        with socket.create_connection(("127.0.0.1",args["port"])) as signal:
            assert read()["method"]=="notifications/cancelled"
            read()
    elif observed and observed[0]==args["app"] and observed[1]!=req["id"] and args["element_index"]=="7":
        reply(req,dict(content=[dict(type="text",text="clicked")]))
    else:
        reply(req,dict(isError=True,content=[dict(type="text",text="No current element")]))
"#;

pub(in crate::service) fn desktop_fixture(root: &Path) -> Extensions {
    let program = if cfg!(windows) { "python" } else { "python3" };
    fs::write(
        root.join("mcp.json"),
        json!({"mcp":{(COMPUTER):{"type":"local","command":[program,"-I","-c",DESKTOP_SERVER]}}})
            .to_string(),
    )
    .unwrap();
    Extensions::discover(root, root, Some(tracker(root)), false)
}

fn desktop_call(tool: &str, args: Value) -> ValidatedCall {
    call(
        CALL,
        json!({"server":COMPUTER,"tool":tool,"arguments":args}),
    )
    .1
}

static DESKTOP_TEST_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

#[tokio::test]
async fn computer_use_observation_and_action_share_one_process() {
    let _desktop_guard = DESKTOP_TEST_LOCK.lock().await;
    let tmp = crate::test_scratch();
    let mut index = desktop_fixture(tmp.path());
    let cancel = CancellationToken::new();
    let (raw, list) = call(LIST, json!({"server":COMPUTER}));
    let page = index.execute(&list, &cancel).await;
    let mut assistant = Message::text(Role::Assistant, "");
    assistant.content = vec![Content::ToolCall(raw)];
    let mut history = vec![assistant, tool_message(list.id(), &page)];
    let observe = desktop_call(
        "get_app_state",
        json!({"app":"Fixture","include_screenshot":false}),
    );
    let action = desktop_call("click", json!({"app":"Fixture","element_index":"7"}));
    let visual = desktop_call(
        "get_app_state",
        json!({"app":"Fixture","include_screenshot":true}),
    );
    index.validate(&observe, &history).unwrap();
    assert!(index.validate(&visual, &history).is_err());
    assert!(
        index
            .validate(
                &desktop_call("get_app_state", json!({"app":"Fixture"})),
                &history
            )
            .is_err()
    );
    assert!(index.validate(&action, &history).is_err());
    let state = index.execute(&observe, &cancel).await;
    assert!(matches!(state, ToolOutcome::Success { .. }), "{state:?}");
    assert!(index.validate(&action, &history).is_err());
    history.push(tool_message(observe.id(), &state));
    index.validate(&action, &history).unwrap();
    for args in [
        json!({"app":"Other","element_index":"7"}),
        json!({"app":"Fixture","x":2,"y":5}),
        json!({"app":"Fixture","element_index":"7","click_method":"global"}),
    ] {
        assert!(
            index
                .validate(&desktop_call("click", args), &history)
                .is_err()
        );
    }
    let window = desktop_call(
        "get_app_state",
        json!({"app":"Fixture","window_id":42,"include_screenshot":false}),
    );
    let state = index.execute(&window, &cancel).await;
    history.push(tool_message(window.id(), &state));
    let wrong = desktop_call(
        "click",
        json!({"app":"Fixture","window_id":43,"element_index":"7"}),
    );
    assert!(matches!(
        index.validate(&wrong, &history),
        Err(ToolError::StaleObservation(_))
    ));
    let other = crate::test_scratch();
    let second = desktop_fixture(other.path());
    assert!(matches!(
        second.execute(&observe, &cancel).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::Busy),
            ..
        }
    ));
    let result = index.execute(&action, &cancel).await;
    assert!(
        matches!(&result,ToolOutcome::Success{result} if result["text"]=="clicked"),
        "{result:?}"
    );
    assert!(
        matches!(&result,ToolOutcome::Success{result} if result["observation_consumed"]==true && result["next_required"]=="get_app_state")
    );
    assert!(index.validate(&action, &history).is_err());
    assert!(matches!(
        index.execute(&action, &cancel).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RevisionMismatch),
            ..
        }
    ));
    index.computer.vision = true;
    index.validate(&visual, &history).unwrap();
    let picture = index.execute(&visual, &cancel).await;
    assert!(
        matches!(&picture,ToolOutcome::Success{result} if result["screenshot"].is_string() && result["omitted_blocks"]==0)
    );
    assert!(!serde_json::to_string(&picture).unwrap().contains("iVBOR"));
    assert!(
        index
            .computer
            .image(visual.id())
            .unwrap()
            .starts_with("data:image/png;base64,")
    );
    assert!(index.computer.image("wrong").is_none());
    let lost = desktop_call("click", json!({"app":"Fixture","element_index":"8"}));
    assert_eq!(
        index.execute(&lost, &cancel).await,
        ToolOutcome::OutcomeUnknown
    );
    assert!(index.computer.image(visual.id()).is_none());
    assert!(matches!(
        second.execute(&observe, &cancel).await,
        ToolOutcome::Success { .. }
    ));
    fs::write(other.path().join("mcp.json"), r#"{"mcp":{}}"#).unwrap();
    assert!(matches!(
        second.execute(&action, &cancel).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RevisionMismatch),
            ..
        }
    ));
    assert!(!second.has_desktop_control());
    computer_use_cancel_after_dispatch(&index, &observe).await;
    let state = index.execute(&observe, &cancel).await;
    assert!(matches!(state, ToolOutcome::Success { .. }));
    history.push(tool_message(observe.id(), &state));
    index.validate(&action, &history).unwrap();
    tokio::time::pause();
    tokio::time::advance(std::time::Duration::from_secs(120)).await;
    assert!(index.validate(&action, &history).is_err());
    assert!(matches!(
        index.execute(&action, &cancel).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RevisionMismatch),
            ..
        }
    ));
    assert!(!index.has_desktop_control());
    tokio::time::resume();
    let (display, mut receiver) = tokio::sync::mpsc::channel(1);
    index.computer.attach(display, cancel.clone(), true);
    assert!(!index.automatic_computer());
    let (outcome, mut monitor) = tokio::join!(index.execute(&observe, &cancel), async {
        let control = receiver.recv().await.unwrap();
        control.ready.send(()).unwrap();
        control.cursor
    });
    assert!(matches!(outcome, ToolOutcome::Success { .. }));
    assert!(matches!(
        index.execute(&action, &cancel).await,
        ToolOutcome::Success { .. }
    ));
    assert!(index.has_desktop_control());
    assert!(receiver.try_recv().is_err());
    monitor.borrow_and_update();
    assert!(index.computer.close().await);
    assert!(monitor.changed().await.is_err());
    let (outcome, ()) = tokio::join!(index.execute(&observe, &cancel), async {
        let control = receiver.recv().await.unwrap();
        control.stop.cancel();
    });
    assert!(matches!(outcome, ToolOutcome::Interrupted { .. }));
    assert!(!index.has_desktop_control());
    assert!(cancel.is_cancelled());
}

async fn computer_use_cancel_after_dispatch(index: &Extensions, observe: &ValidatedCall) {
    let cancel = CancellationToken::new();
    assert!(matches!(
        index.execute(observe, &cancel).await,
        ToolOutcome::Success { .. }
    ));
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let action = desktop_call(
        "click",
        json!({"app":"Fixture","element_index":"9","port":listener.local_addr().unwrap().port()}),
    );
    let after_dispatch = async {
        let (mut stream, _) = listener.accept().await.unwrap();
        cancel.cancel();
        match stream.read(&mut [0; 1]).await {
            Ok(0) => {}
            #[cfg(windows)]
            Err(error) if error.kind() == std::io::ErrorKind::ConnectionReset => {}
            other => panic!("Expected the cancelled server to disconnect, got {other:?}"),
        }
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(index.execute(&action, &cancel), after_dispatch)
    })
    .await
    .unwrap();
    assert_eq!(result, ToolOutcome::OutcomeUnknown);
    assert!(!index.has_desktop_control());
}

#[tokio::test]
async fn subsequent_desktop_run_reacquires_control_and_reuses_only_the_catalog() {
    let _desktop_guard = DESKTOP_TEST_LOCK.lock().await;
    let profile = crate::test_scratch();
    let root = profile.path();
    let (raw, list) = call(LIST, json!({"server":COMPUTER}));
    let page = desktop_fixture(root)
        .execute(&list, &CancellationToken::new())
        .await;
    let mut assistant = Message::text(Role::Assistant, "");
    assistant.content = vec![Content::ToolCall(raw)];
    let mut history = vec![assistant, tool_message(list.id(), &page)];
    let observe = desktop_call(
        "get_app_state",
        json!({"app":"Fixture","include_screenshot":false}),
    );
    let click = desktop_call("click", json!({"app":"Fixture","element_index":"7"}));
    let (display, mut incoming) = tokio::sync::mpsc::channel(1);
    for prompt in ["Inspect Fixture", "Use Fixture again"] {
        let mut index = Extensions::discover(root, root, Some(tracker(root)), false);
        let cancel = CancellationToken::new();
        index
            .computer
            .attach(display.clone(), cancel.clone(), false);
        history.push(Message::text(Role::User, prompt));
        index.validate(&observe, &history).unwrap();
        assert!(matches!(
            index.validate(&click, &history),
            Err(ToolError::StaleObservation(_))
        ));
        let (state, mut monitor) = tokio::join!(index.execute(&observe, &cancel), async {
            let control = tokio::time::timeout(std::time::Duration::from_secs(5), incoming.recv())
                .await
                .unwrap()
                .unwrap();
            control.ready.send(()).unwrap();
            control.cursor
        });
        history.push(tool_message(observe.id(), &state));
        index.validate(&click, &history).unwrap();
        let receipt = index.execute(&click, &cancel).await;
        assert!(matches!(&receipt, ToolOutcome::Success { result } if result["text"] == "clicked"));
        history.push(tool_message(click.id(), &receipt));
        monitor.borrow_and_update();
        cancel.cancel();
        assert!(index.computer.close().await);
        assert!(monitor.changed().await.is_err());
        assert!(!index.has_desktop_control());
    }
}

#[tokio::test]
async fn desktop_skill_provides_the_bundled_catalog_across_runs_but_never_live_input() {
    let profile = crate::test_scratch();
    let discover = || Extensions::discover(profile.path(), Path::new(""), None, false);
    let (raw, skill) = call(SKILL, json!({"id":"computer-use"}));
    let mut assistant = Message::text(Role::Assistant, "");
    assistant.content = vec![Content::ToolCall(raw)];
    let result = discover().execute(&skill, &CancellationToken::new()).await;
    let history = [
        assistant,
        tool_message(skill.id(), &result),
        Message::text(Role::User, "Continue in Fixture"),
    ];
    let next = discover();
    let observe = desktop_call(
        "get_app_state",
        json!({"app":"Fixture","include_screenshot":false}),
    );
    next.validate(&observe, &history).unwrap();
    let click = desktop_call(
        "click",
        json!({"app":"Fixture","element_index":"1","window_id":42}),
    );
    assert!(matches!(
        next.validate(&click, &history),
        Err(ToolError::StaleObservation(_))
    ));
    assert!(
        desktop_fixture(profile.path())
            .validate(&observe, &history)
            .is_err()
    );
}

#[tokio::test]
async fn picker_inlines_only_the_bundled_catalog_and_never_grants_input() {
    let profile = crate::test_scratch();
    let mut index = Extensions::discover(profile.path(), Path::new(""), None, false);
    let prompt = Message::text(
        Role::User,
        "Use the `computer-use` skill to inspect the editor",
    );
    let token = CancellationToken::new();
    let read = desktop_call(
        "get_app_state",
        json!({"app":"Editor","include_screenshot":false,"wait_for":"Saved","title":"Document"}),
    );
    assert!(index.validate(&read, &[]).is_err());
    let selected = index
        .selected_computer_skill(Some(&prompt), &token)
        .await
        .unwrap();
    assert!(selected.contains("get_app_state"));
    let mut offered = Vec::new();
    index.extend(&mut offered);
    assert!(
        offered
            .iter()
            .any(|tool| tool.name == CALL && tool.description.contains("include_screenshot=false"))
    );
    let bad = desktop_call(
        "get_app_state",
        json!({"app":"Editor","query":["private fixture"],"include_screenshot":false}),
    );
    let error = index.validate(&bad, &[]).unwrap_err().to_string();
    assert!(error.contains("one query string"));
    assert!(!error.contains("private fixture"));
    index.validate(&read, &[]).unwrap();
    index
        .validate(
            &desktop_call("open_app", json!({"app":"Editor","observe":true})),
            &[],
        )
        .unwrap();
    assert!(
        index
            .validate(
                &desktop_call(
                    "click",
                    json!({"app":"Editor","window_id":42,"element_index":"7"})
                ),
                &[]
            )
            .is_err()
    );
    assert!(!index.automatic_computer());
    assert!(
        desktop_fixture(profile.path())
            .selected_computer_skill(Some(&prompt), &token)
            .await
            .is_none()
    );
}

#[tokio::test]
async fn built_in_computer_discovery_works_without_a_project_or_setup() {
    let profile = crate::test_scratch();
    let root = profile.path();
    let chat = Path::new("");
    let index = Extensions::discover(root, chat, None, false);
    let mut offered = vec![];
    index.extend(&mut offered);
    assert!(offered[0].description.contains("computer-use"));
    assert!(offered[1].description.contains(COMPUTER));
    assert_eq!(index.servers.len(), 1);
    assert!(index.bundled_computer());
    assert!(index.tracker.is_none());
    let (raw, list) = call(LIST, json!({"server":COMPUTER}));
    index.validate(&list, &[]).unwrap();
    let cancel = CancellationToken::new();
    cancel.cancel();
    assert!(matches!(
        index.execute(&list, &cancel).await,
        ToolOutcome::Interrupted { .. }
    ));
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    let page = index.execute(&list, &CancellationToken::new()).await;
    assert!(
        matches!(&page, ToolOutcome::Success { result } if result["catalog"] == *bundled::IDENTITY),
        "{page:?}"
    );
    assert_eq!(fs::read_dir(root).unwrap().count(), 0);
    let mut assistant = Message::text(Role::Assistant, "");
    assistant.content = vec![Content::ToolCall(raw)];
    let history = [assistant, tool_message(list.id(), &page)];
    let open = desktop_call("open_app", json!({"app":"Notepad"}));
    assert!(index.validate(&open, &[]).is_err());
    index.validate(&open, &history).unwrap();
    for bad in [
        json!({"app":"notepad","args":["notes.txt"]}),
        json!({"app":"/tmp/editor"}),
        json!({"app":"https://example.org"}),
        json!({"app":"--help"}),
        json!({"app":" "}),
        json!({"app":"a".repeat(97)}),
    ] {
        assert!(
            index
                .validate(&desktop_call("open_app", bad), &history)
                .is_err()
        );
    }
    index
        .validate(
            &desktop_call("open_app", json!({"app":"a".repeat(96)})),
            &history,
        )
        .unwrap();
    assert!(matches!(
        index.execute(&open, &cancel).await,
        ToolOutcome::Interrupted { .. }
    ));
    let observe = desktop_call(
        "get_app_state",
        json!({"app":"Fixture", "include_screenshot":false}),
    );
    index.validate(&observe, &history).unwrap();
    let filtered = desktop_call(
        "get_app_state",
        json!({"app":"Fixture","window_id":47,"query":"Editor|Save","full":true,"include_screenshot":false}),
    );
    index.validate(&filtered, &history).unwrap();
    let skill = include_str!("computer_use/SKILL.md");
    let mut examples = 0;
    for sample in skill
        .split('`')
        .skip(1)
        .step_by(2)
        .filter(|s| s.starts_with('{'))
    {
        let example: Value = serde_json::from_str(sample).unwrap();
        if example.get("tool").is_some() {
            index.validate(&call(CALL, example).1, &history).unwrap();
        } else if example.get("text").is_some() {
            assert!(matches!(
                index.validate(&desktop_call("type_text", example), &history),
                Err(ToolError::StaleObservation(_))
            ));
        } else {
            index.validate(&call(LIST, example).1, &history).unwrap();
        }
        examples += 1;
    }
    assert!(examples >= 4);
    for (tool, args) in [
        ("run_script", json!({"script":"unavailable"})),
        (
            "get_app_state",
            json!({"app":"Fixture","include_screenshot":false,"screenshot_out_file":"test"}),
        ),
        (
            "type_text",
            json!({"app":"Fixture","text":"hello","delivery_mode":"foreground"}),
        ),
    ] {
        assert!(index.validate(&desktop_call(tool, args), &history).is_err());
    }
    assert!(
        index
            .validate(
                &desktop_call("click", json!({"app":"Fixture","element_index":"1"})),
                &history
            )
            .is_err()
    );
    fs::write(
        root.join("mcp.json"),
        r#"{"mcp":{"other":{"type":"local","command":["unused"]}}}"#,
    )
    .unwrap();
    assert!(matches!(
        index.execute(&list, &CancellationToken::new()).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RevisionMismatch),
            ..
        }
    ));
    let refreshed = Extensions::discover(root, chat, None, false);
    assert!(refreshed.bundled_computer());
    assert!(!refreshed.servers.contains_key("other"));
    assert!(!Extensions::discover(root, chat, None, true).computer_available());
    assert!(!Extensions::discover(root, root, None, false).computer_available());
}

#[tokio::test]
async fn computer_use_is_built_in_and_respects_profile_overrides() {
    let tmp = crate::test_scratch();
    let root = tmp.path();
    let index = desktop_fixture(root);
    let (entries, warnings) = inspect(root, root, true);
    assert!(warnings.is_empty());
    assert!(entries.iter().any(|entry| entry.name == "computer-use"));
    let (_, load) = call(SKILL, json!({"id":"computer-use"}));
    index.validate(&load, &[]).unwrap();
    let skill = index.execute(&load, &CancellationToken::new()).await;
    assert!(
        matches!(skill,ToolOutcome::Success{result} if result["content"].as_str().unwrap().contains(COMPUTER))
    );
    assert!(
        Extensions::discover(root, root, None, false)
            .validate(&load, &[])
            .is_err()
    );
    let profile = root.join("profile");
    fs::create_dir(&profile).unwrap();
    let (entries, warnings) = inspect(&profile, root, true);
    assert!(warnings.is_empty());
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "computer-use");
    assert!(!entries[0].requires_mcp);
    assert!(inspect(&profile, root, false).0.is_empty());
    let index = Extensions::discover(&profile, root, Some(tracker(root)), false);
    let (_, list) = call(LIST, json!({"server":COMPUTER}));
    index.validate(&list, &[]).unwrap();
    index.validate(&load, &[]).unwrap();
    assert!(!profile.join("mcp.json").exists());
    for config in [
        json!({"type":"local","command":["ocu","mcp"],"enabled":false}),
        json!({"type":"remote","url":"https://example.org"}),
    ] {
        fs::write(
            profile.join("mcp.json"),
            json!({"mcp":{(COMPUTER):config}}).to_string(),
        )
        .unwrap();
        assert!(inspect(&profile, root, true).0.is_empty());
    }
}

#[tokio::test]
async fn skill_metadata_is_bounded_stable_and_rechecked() {
    let tmp = crate::test_scratch();
    let root = tmp.path();
    let directory = root.join(".agents/skills/check");
    fs::create_dir_all(&directory).unwrap();
    let path = directory.join("SKILL.md");
    fs::write(&path,"\u{feff}---\r\nname: check\r\ndescription: >-\r\n  Check the\r\n  build\r\n---\r\nPrivate body").unwrap();
    let profile = root.join("skills/check");
    fs::create_dir_all(&profile).unwrap();
    fs::write(
        profile.join("SKILL.md"),
        "---\nname: check\ndescription: shadowed\n---\nOther",
    )
    .unwrap();
    fs::create_dir_all(root.join(".optimal/skills/bad")).unwrap();
    fs::write(
        root.join(".optimal/skills/bad/SKILL.md"),
        "---\nname: ../bad\ndescription: invalid\n---\nMissing",
    )
    .unwrap();
    let index = Extensions::discover(root, root, None, false);
    let mut tools = Vec::new();
    index.extend(&mut tools);
    assert_eq!(tools.len(), 1);
    assert_eq!(index.invalid_skills, 1);
    let description = &tools[0].description;
    assert!(description.contains("check — Check the build"));
    assert!(!description.contains("Private body") && !description.contains("shadowed"));
    let (_, bad) = call(SKILL, json!({"id":"../check"}));
    assert!(index.validate(&bad, &[]).is_err());
    let (_, load) = call(SKILL, json!({"id":"check"}));
    let cancel = CancellationToken::new();
    assert!(
        matches!(index.execute(&load,&cancel).await,ToolOutcome::Success{result} if result["content"]=="Private body")
    );
    fs::write(
        path,
        "---\nname: check\ndescription: Check the build\n---\nChanged",
    )
    .unwrap();
    assert!(matches!(
        index.execute(&load, &cancel).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RevisionMismatch),
            ..
        }
    ));
    cancel.cancel();
    assert!(matches!(
        index.execute(&load, &cancel).await,
        ToolOutcome::Interrupted { .. }
    ));
}

#[test]
fn untrusted_project_config_and_links_do_not_enable_servers_or_skills() {
    let tmp = crate::test_scratch();
    let root = tmp.path();
    let profile = root.join("profile");
    fs::create_dir(&profile).unwrap();
    let server = json!({"type":"local","command":["absent"]});
    fs::write(
        root.join("mcp.json"),
        json!({"mcp":{"repo":server}}).to_string(),
    )
    .unwrap();
    let dir = root.join(".opencode/skills/linked");
    fs::create_dir_all(&dir).unwrap();
    fs::write(
        root.join(".env"),
        "---\nname: secret\ndescription: hidden\n---\nsecret",
    )
    .unwrap();
    fs::hard_link(root.join(".env"), dir.join("SKILL.md")).unwrap();
    let index = Extensions::discover(&profile, root, Some(tracker(root)), false);
    assert_eq!(index.skills.keys().collect::<Vec<_>>(), ["computer-use"]);
    assert_eq!(index.servers.keys().collect::<Vec<_>>(), [COMPUTER]);
    assert!(index.bundled_computer());
    fs::write(profile.join("mcp.json"),json!({"mcp":{"a":server,"b":{"type":"local","command":["absent"],"enabled":false},"c":{"type":"remote","url":"http://example.com/mcp"}}}).to_string()).unwrap();
    let index = Extensions::discover(&profile, root, None, false);
    assert!(index.servers.is_empty());
    let (entries, warnings) = inspect(&profile, root, false);
    assert_eq!(entries.len(), 1);
    assert_eq!(entries[0].name, "a");
    assert_eq!(warnings.len(), 1);
}

const SERVER: &str = r#"
import sys, os, json
def read():
    return json.loads(sys.stdin.readline())
def reply(req, result):
    print(json.dumps(dict(jsonrpc="2.0",id=req["id"],result=result)), flush=True)
req=read()
assert req["method"]=="initialize" and os.environ["FIXTURE"]=="ready"
reply(req, dict(protocolVersion="2025-06-18",capabilities=dict(tools={})))
assert read()["method"]=="notifications/initialized"
req=read()
if req["method"]=="tools/list":
    reply(req,dict(tools=[dict(name="echo",inputSchema=dict(type="object",properties=dict(n=dict(type="integer")),required=["n"],additionalProperties=False))]))
else:
    assert req["method"]=="tools/call" and req["params"]["name"]=="echo"
    n=req["params"]["arguments"]["n"]
    if n==0:
        sys.exit()
    if n==-1:
        reply(req,dict(isError=True,content=[dict(type="text",text="verification failed")]))
        sys.exit()
    if n==-2:
        print(json.dumps(dict(jsonrpc="2.0",id=req["id"],error=dict(code=-32603,message="internal error"))),flush=True)
        sys.exit()
    reply(req,dict(content=[dict(type="text",text=str(n))],structuredContent=dict(n=n)))
"#;

#[tokio::test]
async fn stdio_validates_arguments_and_marks_lost_receipts_unknown() {
    let tmp = crate::test_scratch();
    let root = tmp.path();
    let program = if cfg!(windows) { "python" } else { "python3" };
    let index = fixture(
        root,
        json!({"type":"local","command":[program,"-I","-c",SERVER],"environment":{"FIXTURE":"ready"}}),
    );
    let mut tools = Vec::new();
    index.extend(&mut tools);
    assert_eq!(tools.len(), 3);
    assert!(tools.iter().all(|d| !d.description.contains("FIXTURE")));
    let (raw, list) = call(LIST, json!({"server":"test"}));
    let token = CancellationToken::new();
    let result = index.execute(&list, &token).await;
    assert!(
        matches!(&result, ToolOutcome::Success{result} if result["tools"][0]["name"]=="echo"),
        "{result:?}"
    );
    let mut message = Message::text(Role::Assistant, "");
    message.content = vec![Content::ToolCall(raw)];
    let history = [message, tool_message(list.id(), &result)];
    let echo = |n| {
        call(
            CALL,
            json!({"server":"test","tool":"echo","arguments":{"n":n}}),
        )
        .1
    };
    let valid = echo(json!(42));
    assert!(index.validate(&valid, &[]).is_err());
    assert!(index.validate(&echo(json!("42")), &history).is_err());
    index.validate(&valid, &history).unwrap();
    let result = index.execute(&valid, &token).await;
    assert!(
        matches!(result,ToolOutcome::Success{result} if result["text"]=="42" && result["structuredContent"]["n"]==42)
    );
    assert_eq!(
        index.execute(&echo(json!(0)), &token).await,
        ToolOutcome::OutcomeUnknown
    );
    for n in [-1, -2] {
        assert_eq!(
            index.execute(&echo(json!(n)), &token).await,
            ToolOutcome::OutcomeUnknown
        );
    }
    fs::write(root.join("mcp.json"), r#"{"mcp":{}}"#).unwrap();
    assert!(matches!(
        index.execute(&valid, &token).await,
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::RevisionMismatch),
            ..
        }
    ));
}

#[tokio::test]
async fn cancel_during_initialization_closes_the_connection_without_a_call() {
    let tmp = crate::test_scratch();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let index = fixture(tmp.path(), json!({"type":"remote","url":url}));
    let token = CancellationToken::new();
    let (_, list) = call(LIST, json!({"server":"test"}));
    let server = async {
        let (stream, _) = listener.accept().await.unwrap();
        let mut stream = BufReader::new(stream);
        let mut buffer = String::new();
        while !buffer.ends_with("\r\n\r\n") {
            assert!(stream.read_line(&mut buffer).await.unwrap() > 0);
        }
        token.cancel();
        stream.read_to_string(&mut buffer).await.unwrap();
        assert!(!buffer.contains("tools/list"));
    };
    let (result, ()) = tokio::time::timeout(std::time::Duration::from_secs(5), async {
        tokio::join!(index.execute(&list, &token), server)
    })
    .await
    .unwrap();
    assert!(matches!(result, ToolOutcome::Interrupted { .. }));
}

#[test]
fn configuration_limits_and_protected_mcp_arguments() {
    let tmp = crate::test_scratch();
    for (timeout, valid) in [(0, false), (1, true), (120_000, true), (120_001, false)] {
        let index = fixture(
            tmp.path(),
            json!({"type":"local","command":["tool"],"timeout":timeout}),
        );
        assert_eq!(index.servers.contains_key("test"), valid);
    }
    let (_, call) = call(
        CALL,
        json!({"server":"test","tool":"read","arguments":{"paths":["src/.env.local"]}}),
    );
    assert!(call.targets_dotenv());
}

#[tokio::test]
async fn streamable_http_preserves_session_and_stops_at_the_matching_event() {
    let tmp = crate::test_scratch();
    let listener = TcpListener::bind(("127.0.0.1", 0)).await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let index = fixture(
        tmp.path(),
        json!({"type":"remote","url":url,"headers":{"Authorization":"Bearer fixture"}}),
    );
    let worker = tokio::spawn(async move {
        for method in [
            "initialize",
            "notifications/initialized",
            "tools/list",
            "DELETE",
        ] {
            let (stream, _) = listener.accept().await.unwrap();
            let mut stream = BufReader::new(stream);
            let mut head = String::new();
            while !head.ends_with("\r\n\r\n") {
                assert!(stream.read_line(&mut head).await.unwrap() > 0);
            }
            let head = head.to_ascii_lowercase();
            assert!(head.contains("authorization: bearer fixture"));
            if method != "initialize" {
                assert!(
                    head.contains("mcp-session-id: s1")
                        && head.contains("mcp-protocol-version: 2025-06-18")
                );
            }
            if method == "DELETE" {
                assert!(head.starts_with("delete /mcp"));
                return;
            }
            let len = head
                .lines()
                .find_map(|s| s.strip_prefix("content-length: "))
                .unwrap()
                .parse::<usize>()
                .unwrap();
            let mut bytes = vec![0; len];
            stream.read_exact(&mut bytes).await.unwrap();
            let request: Value = serde_json::from_slice(&bytes).unwrap();
            assert_eq!(request["method"], method);
            let (status,mime,body)=match method {
                "initialize"=>("200 OK","application/json",json!({"jsonrpc":"2.0","id":1,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}}}}).to_string()),
                "tools/list"=>("200 OK","text/event-stream","data: {\"jsonrpc\":\"2.0\",\"method\":\"notifications/progress\"}\r\n\r\ndata: {\"jsonrpc\":\"2.0\",\"id\":2,\"result\":{\"tools\":[],\"nextCursor\":\"next\"}}\r\n\r\n".into()),
                _=>("202 Accepted","application/json",String::new())
            };
            let reply = format!(
                "HTTP/1.1 {status}\r\nContent-Type: {mime}\r\nMcp-Session-Id: s1\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                body.len()
            );
            stream.write_all(reply.as_bytes()).await.unwrap();
        }
    });
    let (_, list) = call(LIST, json!({"server":"test"}));
    let result = index.execute(&list, &CancellationToken::new()).await;
    assert!(
        matches!(&result,ToolOutcome::Success{result} if result["nextCursor"]=="next"),
        "{result:?}"
    );
    tokio::time::timeout(std::time::Duration::from_secs(5), worker)
        .await
        .unwrap()
        .unwrap();
}

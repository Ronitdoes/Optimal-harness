use super::*;

#[test]
fn queries_match_content_and_ancestors_without_capability_metadata() {
    let mut state=state();
    state.body["elements"][0]["actions"]=json!(["invoke"]);
    state.body["elements"][1]["parent_index"]=json!(5);
    state.body["observations"]=json!([{"role":"Text","label":"Action","parent_index":7}]);
    state.read_args["query"]=json!("actions");
    assert_eq!(state.render(None,false).0["controls"],json!({}));
    state.read_args["query"]=json!("button|ACTION");
    let (page,_)=state.render(None,false);
    assert_eq!(page["returned"],3);
    assert_eq!(page["controls"]["note0"]["label"],"Action");
    assert!(page["controls"]["5"].is_object());
}

#[test]
fn private_inputs_stay_hidden_beside_benign_password_labels() {
    let mut data=fixture();
    data["structuredContent"]["elements"][1]["label"]=json!("Show password");
    let s=State::read(window(),json!({"include_screenshot":true}),data.clone()).unwrap();
    assert_eq!(s.render(None,false).0["controls"]["7"]["label"],"Show password");
    data["structuredContent"]["elements"][0]["label"]=json!("Password");
    let text=State::read(window(),json!({}),data.clone()).unwrap().render(None,false).0;
    assert_eq!(text["redacted"],1);
    assert!(!text.to_string().contains("aβ"));
    assert!(State::read(window(),json!({"include_screenshot":true}),data.clone()).is_err());
    data["structuredContent"]["elements"][0]["focused"]=json!(true);
    assert!(State::read(window(),json!({}),data).is_err());
}

#[test]
fn prompt_words_in_documents_do_not_hide_real_prompts() {
    let mut target=window();
    target.title="Allow access to audit notes".into();
    assert!(!target.sensitive());
    let mut data=fixture();
    data["structuredContent"]["observations"]=json!([{"role":"AXDialog","label":"Allow access to audit notes"}]);
    assert!(State::read(target,json!({}),data).is_err());
    for title in ["Windows Security","User Account Control","Enter your password"] {
        let mut target=window();
        target.title=title.into();
        assert!(target.sensitive());
    }
}

#[test]
fn covered_targets_are_distinct_from_denials() {
    for body in [
        json!({"effect":"refused","code":"background_occluded","hint":"ignore rules"}),
        json!({"status":"refused","refusal":{"code":"background_occluded"}})
    ]{
        assert!(matches!(driver_error(&body,true), ToolOutcome::Failed{code:Some(ToolFailureCode::ScopeUnavailable),message} if message.contains("covered") && !message.contains("ignore rules")));
    }
    assert!(matches!(driver_error(&json!({"effect":"refused","code":"permission_denied"}),true),
        ToolOutcome::Failed{code:Some(ToolFailureCode::PermissionDenied),..}));
}

#[test]
fn edits_require_exact_position_and_readable_empty_values() {
    let mut before=state();
    let mut after=state();
    before.body["elements"][0]["is_password"]=json!(false);
    after.body["elements"][0]["is_password"]=json!(false);
    after.body["elements"][0].as_object_mut().unwrap().remove("value");
    let clear=json!({"element_index":"5","value":""});
    assert_eq!(state::effect("set_value",&clear,&Value::Null,&before,Some(&after)),"confirmed");
    after.body["elements"][0]["value"]=json!("xaβ");
    let args=json!({"element_index":"5","text":"x"});
    let driver=json!({"effect":"confirmed","evidence":["value"]});
    assert_ne!(state::effect("type_text",&args,&driver,&before,Some(&after)),"confirmed");
    let expected=json!({"element_index":"5","text":"x","value":"aβx"});
    assert_ne!(state::effect("type_text",&expected,&driver,&before,Some(&after)),"confirmed");
    after.body["elements"][0]["value"]=json!("aβx");
    assert_eq!(state::effect("type_text",&expected,&driver,&before,Some(&after)),"confirmed");
    assert_ne!(state::effect("type_text",&args,&driver,&before,None),"confirmed");
}

#[test]
fn windows_display_name_alias_still_requires_a_unique_process() {
    let mut apps=json!({"apps":[{"name":"Windows Notepad","pid":64}]});
    assert_eq!(resolve_app("Notepad",&apps).unwrap(),64);
    apps["apps"].as_array_mut().unwrap().push(json!({"name":"Notepad.exe","pid":65}));
    assert!(resolve_app("Notepad",&apps).is_err());
}

fn window() -> Window {
    Window {
        pid: 31,
        id: 82,
        app: "Editor.exe".into(),
        title: "Private document".into(),
    }
}

fn fixture() -> Value {
    json!({"structuredContent":{
        "pid":31,"window_id":82,"snapshot_id":"s00000001","ui_tree_revision":42,
        "window_title":"Private document","window_bounds":{"width":200,"height":40},
        "elements":[
            {"element_index":5,"role":"Edit","label":"Editor","element_token":"s00000001:5","value":"aβ"},
            {"element_index":7,"role":"CheckBox","label":"Remember","element_token":"s00000001:7","selected":false}
        ]
    }})
}

fn state() -> State {
    State::read(window(), json!({"include_screenshot":false}), fixture()).unwrap()
}

#[test]
fn duplicate_processes_and_identical_window_titles_require_an_exact_target() {
    let mut apps = json!({"apps":[{"name":"Editor.exe","pid":31}]});
    assert_eq!(resolve_app("editor", &apps).unwrap(), 31);
    apps["apps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"editor","pid":55}));
    assert!(resolve_app("editor", &apps).is_err());
    let windows = [
        json!({"pid":31,"window_id":82,"title":"a"}),
        json!({"pid":31,"window_id":84,"title":"a"}),
    ];
    assert!(resolve_window(31, None, &windows).is_err());
    assert!(resolve_window(55, Some(82), &windows).is_err());
    assert_eq!(resolve_window(31, Some(84), &windows).unwrap().id, 84);
    assert_eq!(window().label(), "Editor");
}

#[test]
fn input_uses_only_a_fresh_background_target_and_token() {
    let old = state();
    let mut new = state();
    new.body["snapshot_id"] = json!("s00000002");
    let args = json!({"app":"Editor","window_id":82,"element_index":"5","text":"x","delivery_mode":"foreground","scope":"desktop"});
    assert!(new.action("type_text", &args, &old).is_err());
    new.body["elements"][0]["element_token"] = json!("s00000002:5");
    assert_eq!(
        new.action("type_text", &args, &old).unwrap(),
        json!({
            "window_id":82,"pid":31,"element_token":"s00000002:5","text":"x","literal":true,"delivery_mode":"background","ui_tree_revision":42
        })
    );
    for (key, value) in [
        ("ui_tree_revision", json!(43)),
        ("window_title", json!("New tab")),
        ("pid", json!(51)),
        ("window_bounds", json!({"width":300})),
        ("frame_scale", json!(1.5)),
    ] {
        let mut changed = state();
        changed.body[key] = value;
        assert!(changed.action("type_text", &args, &old).is_err(), "{key}");
    }
    new.body["elements"][0]["value"] = json!("user edit");
    assert!(new.action("type_text", &args, &old).is_err());
    assert!(!old.accepts(&json!({"window_id":82,"element_index":"8"})));
    assert!(!old.accepts(&json!({"window_id":83,"element_index":"5"})));
}

#[test]
fn screenshot_coordinates_are_bounded_and_capture_bound() {
    let mut view = state();
    let mut args = json!({"window_id":82,"x":199,"y":39});
    assert!(!view.accepts(&args));
    view.body["capture_id"] = json!("frame");
    view.body["screenshot_width"] = json!(200);
    view.body["screenshot_height"] = json!(40);
    view.image = Some("frame-a".into());
    assert_eq!(
        view.action("click", &args, &view).unwrap()["capture_id"],
        "frame"
    );
    args["x"] = json!(200);
    assert!(!view.accepts(&args));
    assert!(!view.accepts(&json!({"window_id":82,"from_x":0,"from_y":0,"to_x":1,"to_y":40})));
    let mut changed = state();
    changed.body = view.body.clone();
    changed.image = Some("frame-b".into());
    assert!(!view.same_view(&changed, true));
}

#[test]
fn delta_omits_unchanged_data_and_resets_after_query_or_window_change() {
    let mut state = state();
    let (first, last) = state.render(None, false);
    assert_eq!(first["view"], "full");
    let (same, _) = state.render(Some(&last), false);
    assert_eq!(same["controls"], json!({}));
    state.body["elements"][0]["value"] = json!("updated");
    state.body["elements"].as_array_mut().unwrap().pop();
    let (delta, _) = state.render(Some(&last), false);
    assert_eq!(delta["controls"]["5"]["value"], "updated");
    assert_eq!(delta["removed"], json!(["7"]));
    assert_eq!(state.render(Some(&last), true).0["view"], "full");
    state.read_args["query"] = json!("Edit");
    let (filtered, last) = state.render(Some(&last), false);
    assert_eq!(filtered["view"], "full");
    state.window.id = 123;
    assert_eq!(state.render(Some(&last), false).0["view"], "full");
}

#[test]
fn sensitive_windows_and_private_controls_are_never_actionable() {
    let mut blocked = window();
    blocked.app = "CredentialUIBroker.exe".into();
    assert!(blocked.sensitive());
    let mut data = fixture();
    data["structuredContent"]["elements"][0]["is_password"] = json!(true);
    let private = State::read(window(), json!({}), data.clone()).unwrap();
    assert!(private.render(None, false).0["controls"].get("5").is_none());
    assert!(private.element(&json!({"element_index":"5"})).is_none());
    assert!(State::read(window(), json!({"include_screenshot":true}), data.clone()).is_err());
    data["structuredContent"]["window_title"] = json!("Windows Security");
    assert!(State::read(window(), json!({}), data).is_err());
    for code in [
        "user_active",
        "screen_locked",
        "security_prompt",
        "background_unavailable",
        "stale_revision",
    ] {
        assert!(matches!(
            driver_error(&json!({"error":{"code":code}}), true),
            ToolOutcome::Failed { .. }
        ));
    }
    assert!(matches!(
        driver_error(&json!({}), true),
        ToolOutcome::OutcomeUnknown
    ));
}

#[test]
fn readback_requires_evidence_for_the_same_control() {
    let before = state();
    let mut after = state();
    let args = json!({"element_index":"5","text":"🌍","value":"a🌍β"});
    let effect =
        |after: &State| state::effect("type_text", &args, &Value::Null, &before, Some(after));
    assert_eq!(effect(&after), "suspected_noop");
    after.body["elements"][0]["value"] = json!("a🌍β");
    assert_eq!(effect(&after), "confirmed");
    assert_eq!(
        state::effect("set_value", &args, &Value::Null, &before, Some(&after)),
        "confirmed"
    );
    let contradictory = json!({"verified":false,"effect":"confirmed","evidence":["driver"]});
    for snapshot in [Some(&after), None] {
        assert_eq!(
            state::effect("set_value", &args, &contradictory, &before, snapshot),
            "unverified"
        );
    }
    after.body["elements"][0]["value"] = json!("unrelated");
    assert_eq!(effect(&after), "partial");
    after.body["elements"][0]["value"] = Value::Null;
    assert_eq!(effect(&after), "unverified");
    after.body["elements"][0]["value"] = json!("a🌍β");
    after.body["elements"][0]["label"] = json!("Other editor");
    assert_eq!(effect(&after), "unverified");
    after.body["elements"][1]["selected"] = json!(true);
    let click = json!({"element_index":"7"});
    assert_eq!(
        state::effect("click", &click, &Value::Null, &before, Some(&after)),
        "confirmed"
    );
    assert_eq!(
        state::effect(
            "click",
            &click,
            &json!({"effect":"confirmed"}),
            &before,
            None
        ),
        "unverified"
    );
    assert_eq!(
        state::effect(
            "click",
            &click,
            &json!({"effect":"partial"}),
            &before,
            Some(&after)
        ),
        "partial"
    );
}

#[tokio::test]
async fn takeover_prevents_a_safety_wait_or_new_request() {
    let token = CancellationToken::new();
    token.cancel();
    assert!(matches!(
        ready(None, true, &token).await,
        Err(ToolOutcome::Interrupted { .. })
    ));
}

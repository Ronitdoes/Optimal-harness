use super::*;

#[test]
fn only_undispatched_tail_entries_preserve_the_current_observation() {
    use optimal_core::session::tool_message;
    let mut history = vec![tool_message(
        "read",
        &ToolOutcome::NotSent {
            code: ToolFailureCode::RevisionMismatch,
            result: json!({"input_sent":false}),
        },
    )];
    assert!(Session::latest_result(&history, "read"));
    history.push(tool_message("tail", &ToolOutcome::Skipped));
    assert!(Session::latest_result(&history, "read"));
    assert!(!Session::latest_result(&history, "other"));
    history.push(tool_message("denied", &ToolOutcome::Denied));
    assert!(!Session::latest_result(&history, "read"));
}

#[test]
fn window_titles_require_a_real_match_including_after_a_wait() {
    assert!(title_matches(Some("My Notes – Editor"), Some("NOTES")));
    assert!(!title_matches(Some("New file"), Some("NOTES")));
    assert!(!title_matches(Some("My Notes"), Some("  ")));
    assert!(!title_matches(None, Some("Editor")));
    assert!(title_matches(None, None));
}

#[test]
fn wait_terms_cannot_detect_redacted_values() {
    let mut response = fixture();
    response["structuredContent"]["elements"][0]["is_password"] = json!(true);
    let target = State::read(window(), json!({"include_screenshot":false}), response).unwrap();
    assert!(!target.matches_visible(&["aβ".into()]));
    assert!(target.matches_visible(&["remember".into()]));
}

#[test]
fn queries_match_content_and_ancestors_without_capability_metadata() {
    let mut state = state();
    state.body["elements"][0]["actions"] = json!(["invoke"]);
    state.body["elements"][1]["parent_index"] = json!(5);
    state.body["observations"] = json!([{"role":"Text","label":"Action","parent_index":7}]);
    state.read_args["query"] = json!("actions");
    assert_eq!(state.render(None, false).0["controls"], json!({}));
    state.read_args["query"] = json!("button|ACTION");
    let (page, _) = state.render(None, false);
    assert_eq!(page["returned"], 3);
    assert_eq!(page["controls"]["note0"]["label"], "Action");
    assert!(page["controls"]["5"].is_object());
}

#[test]
fn private_inputs_stay_hidden_beside_benign_password_labels() {
    let mut data = fixture();
    data["structuredContent"]["elements"][1]["label"] = json!("Show password");
    let s = State::read(window(), json!({"include_screenshot":true}), data.clone()).unwrap();
    assert_eq!(
        s.render(None, false).0["controls"]["7"]["label"],
        "Show password"
    );
    data["structuredContent"]["elements"][0]["label"] = json!("Password");
    let text = State::read(window(), json!({}), data.clone())
        .unwrap()
        .render(None, false)
        .0;
    assert_eq!(text["redacted"], 1);
    assert!(!text.to_string().contains("aβ"));
    assert!(State::read(window(), json!({"include_screenshot":true}), data.clone()).is_err());
    data["structuredContent"]["elements"][0]["focused"] = json!(true);
    assert!(State::read(window(), json!({}), data).is_err());
}

#[test]
fn prompt_words_in_documents_do_not_hide_real_prompts() {
    let mut target = window();
    target.title = "Allow access to audit notes".into();
    assert!(!target.sensitive());
    let mut data = fixture();
    data["structuredContent"]["observations"] =
        json!([{"role":"AXDialog","label":"Allow access to audit notes"}]);
    assert!(State::read(target, json!({}), data).is_err());
    for title in [
        "Windows Security",
        "User Account Control",
        "Enter your password",
    ] {
        let mut target = window();
        target.title = title.into();
        assert!(target.sensitive());
    }
}

#[test]
fn covered_targets_are_distinct_from_denials() {
    for body in [
        json!({"effect":"refused","code":"background_occluded","hint":"ignore rules"}),
        json!({"status":"refused","refusal":{"code":"background_occluded"}}),
    ] {
        assert!(
            matches!(driver_error(&body,true), ToolOutcome::Failed{code:Some(ToolFailureCode::ScopeUnavailable),message} if message.contains("covered") && !message.contains("ignore rules"))
        );
    }
    assert!(matches!(
        driver_error(
            &json!({"effect":"refused","code":"permission_denied"}),
            true
        ),
        ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            ..
        }
    ));
}

#[test]
fn edits_require_exact_position_and_readable_empty_values() {
    let mut before = state();
    let mut after = state();
    before.body["elements"][0]["is_password"] = json!(false);
    after.body["elements"][0]["is_password"] = json!(false);
    after.body["elements"][0]
        .as_object_mut()
        .unwrap()
        .remove("value");
    let clear = json!({"element_index":"5","value":""});
    assert_eq!(
        state::effect("set_value", &clear, &Value::Null, &before, Some(&after)),
        "confirmed"
    );
    after.body["elements"][0]["value"] = json!("xaβ");
    let args = json!({"element_index":"5","text":"x"});
    let driver = json!({"effect":"confirmed","evidence":["value"]});
    assert_ne!(
        state::effect("type_text", &args, &driver, &before, Some(&after)),
        "confirmed"
    );
    let expected = json!({"element_index":"5","text":"x","value":"aβx"});
    assert_ne!(
        state::effect("type_text", &expected, &driver, &before, Some(&after)),
        "confirmed"
    );
    after.body["elements"][0]["value"] = json!("aβx");
    assert_eq!(
        state::effect("type_text", &expected, &driver, &before, Some(&after)),
        "confirmed"
    );
    assert_ne!(
        state::effect("type_text", &args, &driver, &before, None),
        "confirmed"
    );
}

#[test]
fn windows_display_name_alias_still_requires_a_unique_process() {
    let mut apps = json!({"apps":[{"name":"Windows Notepad","pid":64}]});
    assert_eq!(resolve_app("Notepad", &apps).unwrap(), 64);
    apps["apps"]
        .as_array_mut()
        .unwrap()
        .push(json!({"name":"Notepad.exe","pid":65}));
    assert!(resolve_app("Notepad", &apps).is_err());
}

#[test]
fn indexed_actions_only_need_a_fresh_tree_but_pixels_require_identical_images() {
    let mut old = state();
    old.body["screenshot_width"] = json!(400);
    old.body["screenshot_height"] = json!(80);
    old.body["frame_scale"] = json!(2);
    old.image = Some("original".into());
    let mut fresh = state();
    assert!(!old.same_view(&fresh, false));
    fresh.body["frame_scale"] = json!(2);
    assert!(old.same_view(&fresh, false));
    assert!(!old.same_view(&fresh, true));
    fresh.body = old.body.clone();
    fresh.image = old.image.clone();
    assert!(old.same_view(&fresh, true));
    fresh.body["frame_scale"] = json!(1);
    assert!(!old.same_view(&fresh, false));
    assert!(!old.same_view(&fresh, true));
    fresh.body["window_bounds"]["height"] = json!(41);
    assert!(!old.same_view(&fresh, false));
}

#[test]
#[cfg(windows)]
fn capture_must_match_the_listed_window_or_its_one_pixel_inset() {
    let mut screenshot = state();
    screenshot.image = Some("image".into());
    let mut tree = state();
    tree.body["window_bounds"] = json!({"x":10,"y":20,"width":200,"height":40});
    for x in [500, 12, i64::MAX] {
        screenshot.body["window_bounds"] = json!({"x":x,"y":21,"width":198,"height":38});
        screenshot
            .bind_capture(&[json!({"pid":31,"window_id":82,"bounds":tree.body["window_bounds"]})]);
        assert!(!screenshot.same_view(&tree, false));
    }
}

#[test]
fn inspection_uses_the_protected_and_validated_snapshot_title() {
    let mut data = fixture();
    data["structuredContent"]["window_title"] = json!("Loaded page");
    let snapshot = State::read(window(), json!({}), data).unwrap();
    assert_eq!(snapshot.render(None, true).0["title"], "Loaded page");
    assert!(!snapshot.same_view(&state(), false));
}

#[test]
#[cfg(windows)]
fn indexed_capture_uses_the_exact_uncropped_bounds_for_the_selected_window() {
    let mut screenshot = state();
    screenshot.body["window_bounds"] = json!({"x":11,"y":21,"width":198,"height":38});
    screenshot.image = Some("image".into());
    let mut tree = state();
    tree.body["window_bounds"] = json!({"x":10,"y":20,"width":200,"height":40});
    let wrong = json!({"pid":32,"window_id":82,"bounds":tree.body["window_bounds"]});
    screenshot.bind_capture(&[wrong]);
    assert!(!screenshot.same_view(&tree, false));
    screenshot
        .bind_capture(&[json!({"pid":31,"window_id":82,"bounds":tree.body["window_bounds"]})]);
    assert!(screenshot.same_view(&tree, false));
    assert!(!screenshot.same_view(&tree, true));
    assert!(screenshot.same_view(&screenshot, true));
    tree.body["window_bounds"]["x"] = json!(11);
    assert!(!screenshot.same_view(&tree, false));
}

#[test]
fn web_receipts_bound_text_and_link_controls_independently() {
    let mut page = state();
    page.link_page = true;
    let link = json!({"role":"Hyperlink","label":"","in_web_content":true});
    let overhead = link.to_string().len() + 6;
    for extra in [0, 1] {
        let label = "a".repeat(state::MAX_PAGE_TEXT_BYTES - 1 + extra);
        page.body["elements"] = json!([{"role":"Text","label":label,"in_web_content":true}]);
        let rendered = page.render(None, false).0;
        assert_eq!(rendered["truncated"], extra != 0);
        assert!(rendered["page_text"].as_str().unwrap().len() <= state::MAX_PAGE_TEXT_BYTES);
        let label = "b".repeat(state::MAX_PAGE_LINK_BYTES - overhead + extra);
        page.body["elements"] =
            json!([{"role":"Hyperlink","element_index":7,"label":label,"in_web_content":true}]);
        let (rendered, view) = page.render(None, false);
        assert_eq!(rendered["total"], 1);
        assert_eq!(rendered["truncated"], extra != 0);
        assert_eq!(view.includes(&json!({"element_index":"7"})), extra == 0);
    }
}

#[test]
fn web_receipts_keep_reading_order_and_only_offer_visible_links() {
    let mut page = state();
    page.read_args["query"] = json!("old page");
    page.body["elements"] = json!([
        {"role":"Hyperlink","element_index":7,"label":"Browser menu"},
        {"role":"Text","in_web_content":true,"label":"Example author","element_index":8},
        {"role":"Hyperlink","in_web_content":true,"label":"About","element_index":9,"element_token":"s00000001:9"},
        {"role":"Text","in_web_content":true,"label":"Secret","element_index":10,"is_password":true},
        {"role":"Hyperlink","in_web_content":true,"label":"Disabled","element_index":11,"enabled":false}
    ]);
    page.link_page = true;
    let (result, view) = page.render(None, false);
    assert_eq!(result["scope"], "web_content");
    assert_eq!(result["page_text"], "Example author\n[9] About\nDisabled\n");
    assert_eq!(result["returned"], 1);
    assert!(view.includes(&json!({"element_index":"9"})));
    for id in ["7", "8", "10", "11"] {
        assert!(!view.includes(&json!({"element_index":id})));
    }
    assert!(!result.to_string().contains("Secret"));
    page.link_page = false;
    assert_eq!(page.render(Some(&view), false).0["view"], "full");
}

#[test]
fn a_slow_web_link_does_not_return_the_previous_page_as_the_destination() {
    let mut before = state();
    let args = json!({"element_index":"5"});
    let link = &mut before.body["elements"][0];
    link["in_web_content"] = json!(true);
    link["role"] = json!("Hyperlink");
    assert!(before.pending_web_update("click", &args, &before));
    let mut next = state();
    next.body = before.body.clone();
    next.body["elements"][0]["label"] = json!("destination");
    assert!(!before.pending_web_update("click", &args, &next));
    before.body["elements"][0]["in_web_content"] = json!(false);
    assert!(!before.pending_web_update("click", &args, &before));
}

#[test]
fn web_table_query_includes_the_adjacent_cell_but_never_a_private_value() {
    let mut table = state();
    table.read_args["query"] = json!("Stock code");
    for row in table.body["elements"].as_array_mut().unwrap() {
        row["in_web_content"] = json!(true);
        row["role"] = json!("DataItem");
        row["parent_index"] = json!(2);
    }
    table.body["elements"][0]["label"] = json!("Stock code");
    table.body["elements"][1]["label"] = json!("123ABC");
    assert_eq!(
        table.render(None, false).0["controls"]["7"]["label"],
        "123ABC"
    );
    table.body["elements"][1]["is_password"] = json!(true);
    assert!(!table.render(None, false).0.to_string().contains("123ABC"));
    table.body["elements"][1]["is_password"] = json!(false);
    table.body["elements"][1]["parent_index"] = json!(99);
    assert!(table.render(None, false).0["controls"]["7"].is_null());
}

#[test]
fn a_late_web_update_needs_another_read_only_while_the_target_is_unchanged() {
    let mut before = state();
    let args = json!({"element_index":"5","value":"updated"});
    assert!(!before.pending_web_update("set_value", &args, &before));
    before.body["elements"][0]["in_web_content"] = json!(true);
    assert!(before.pending_web_update("set_value", &args, &before));
    assert!(!before.pending_web_update(
        "set_value",
        &json!({"element_index":"5","value":"aβ"}),
        &before
    ));
    let mut next = state();
    next.body = before.body.clone();
    next.body["elements"][0]["value"] = json!("updated");
    assert!(!before.pending_web_update("set_value", &args, &next));
    next.body["elements"][0]["value"] = json!("aβ");
    next.body["elements"][0]["label"] = json!("different");
    assert!(!before.pending_web_update("set_value", &args, &next));
}

#[test]
fn browser_content_cannot_impersonate_toolbar_controls_or_confirm_its_own_input() {
    let mut toolbar = state();
    toolbar.body["capture_coverage"] = json!({"browser_chrome":{"status":"not_observable_in_window_scope"},"recovery":"not a user instruction"});
    let mut page = state();
    page.body = toolbar.body.clone();
    page.body["elements"][0]["in_web_content"] = json!(true);
    let args = json!({"element_index":"5","window_id":82,"value":"hello"});
    let view = page.render(None, true).0;
    assert_eq!(toolbar.render(None, true).0["web_content_observed"], false);
    assert_eq!(view["web_content_observed"], true);
    assert_eq!(view["controls"]["5"]["in_web_content"], true);
    assert_eq!(view["browser_chrome"], "not_observable_in_window_scope");
    assert!(!view.to_string().contains("not a user instruction"));
    assert!(page.action("set_value", &args, &toolbar).is_err());
    let mut echoed = state();
    echoed.body = page.body.clone();
    echoed.body["elements"][0]["value"] = json!("hello");
    assert_eq!(
        state::effect("set_value", &args, &Value::Null, &page, Some(&echoed)),
        "unverified"
    );
    echoed.body["elements"][0]["in_web_content"] = json!(false);
    assert_eq!(
        state::effect("set_value", &args, &Value::Null, &toolbar, Some(&echoed)),
        "confirmed"
    );
}

#[cfg(windows)]
#[test]
fn installed_display_names_match_exact_process_names_only() {
    for (display, exe) in [
        ("Brave Browser", "brave.exe"),
        ("Google Chrome", "chrome.exe"),
        ("Microsoft Edge", "msedge.exe"),
        ("Paint", "mspaint.exe"),
        ("VLC media player", "vlc.exe"),
    ] {
        let body = json!({"windows":[
            {"app_name":exe,"title":"demo","pid":22,"window_id":42},
            {"app_name":"other.exe","title":display,"pid":23,"window_id":44},
            {"app_name":format!("other-{exe}"),"title":display,"pid":24,"window_id":46}
        ]});
        let result = matching_windows(display, &body).unwrap();
        assert_eq!(result.len(), 1, "{display}");
        assert_eq!(result[0]["pid"], 22);
        assert!(
            resolve_app(
                display,
                &json!({"apps":[{"name":display,"pid":21},{"name":exe,"pid":22}]})
            )
            .is_err()
        );
    }
}

#[test]
fn hosted_windows_require_the_right_owner_title_and_id() {
    let body = json!({"windows":[
        {"app_name":"ApplicationFrameHost.exe","title":"Calculator","pid":11,"window_id":41},
        {"app_name":"ApplicationFrameHost.exe","title":"Settings","pid":11,"window_id":42},
        {"app_name":"Editor.exe","title":"Calculator","pid":12,"window_id":45}
    ]});
    let windows = matching_windows("Calculator", &body).unwrap();
    assert_eq!(resolve_window(11, None, &windows).unwrap().id, 41);
    assert!(resolve_window(11, Some(42), &windows).is_err());
    assert!(matching_windows("Calcul", &body).unwrap().is_empty());
    assert_eq!(
        matching_windows("ApplicationFrameHost.exe", &body)
            .unwrap()
            .len(),
        2
    );
}

#[test]
fn append_requires_a_readable_unchanged_supported_field() {
    let mut before = state();
    let args = json!({"window_id":82,"element_index":"5","text":"🌍","position":"end"});
    assert!(before.action("type_text", &args, &before).is_err());
    before.body["elements"][0]["is_password"] = json!(false);
    before.body["elements"][0]["actions"] = json!(["set_value", "text"]);
    assert!(
        before
            .check_insertion("type_text", &json!({"element_index":"5","text":"x"}))
            .is_err()
    );
    assert!(before.check_insertion("type_text", &args).is_ok());
    let input = before.action("type_text", &args, &before).unwrap();
    assert_eq!(input["value"], "aβ🌍");
    assert!(input.get("text").is_none());
    let mut updated = state();
    updated.body = before.body.clone();
    updated.body["elements"][0]["value"] = json!("aβ🌍");
    assert!(updated.action("type_text", &args, &before).is_err());
    assert_eq!(
        state::effect("type_text", &args, &Value::Null, &before, Some(&updated)),
        "confirmed"
    );
    updated.body["elements"][0]["value"] = json!("🌍aβ");
    assert_eq!(
        state::effect("type_text", &args, &Value::Null, &before, Some(&updated)),
        "partial"
    );
    before.body["elements"][0]["value_truncated"] = json!(true);
    assert!(before.action("type_text", &args, &before).is_err());
}

#[test]
fn append_requires_an_explicit_complete_value_within_both_limits() {
    let mut before = state();
    let row = &mut before.body["elements"][0];
    row["is_password"] = json!(false);
    row["actions"] = json!(["set_value"]);
    let mut args = json!({"element_index":"5","position":"end","text":"x".repeat(12288)});
    before.body["elements"][0]["value"] = json!("β".repeat(4096));
    assert!(before.check_insertion("type_text", &args).is_ok());
    args["text"] = json!("x".repeat(12289));
    assert!(before.check_insertion("type_text", &args).is_err());
    args["text"] = json!("x");
    before.body["elements"][0]["value"] = json!("β".repeat(4097));
    assert!(before.check_insertion("type_text", &args).is_err());
    before.body["elements"][0]
        .as_object_mut()
        .unwrap()
        .remove("value");
    assert!(before.check_insertion("type_text", &args).is_err());
}

#[test]
fn scroll_needs_consistent_movement_inside_the_target() {
    let mut before = state();
    let args = json!({"element_index":"5","direction":"down"});
    for i in [8, 9] {
        before.body["elements"]
            .as_array_mut()
            .unwrap()
            .push(json!({"element_index":i,"parent_index":5,"role":"ListItem","frame":{"y":i*10}}));
    }
    let mut after = state();
    after.body = before.body.clone();
    let check = |a: &State| state::effect("scroll", &args, &Value::Null, &before, Some(a));
    after.body["elements"][2]["frame"]["y"] = json!(40);
    assert_eq!(check(&after), "unverified");
    after.body["elements"][3]["frame"]["y"] = json!(50);
    assert_eq!(check(&after), "confirmed");
    after.body["elements"][3]["parent_index"] = json!(7);
    assert_eq!(check(&after), "unverified");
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
fn document_typing_requires_an_exact_final_value_and_stable_target() {
    let mut before = state();
    let doc = &mut before.body["elements"][0];
    doc["role"] = json!("Document");
    doc["frame"] = json!({"x":2,"y":2,"w":100,"h":30});
    doc["actions"] = json!(["set_value", "text"]);
    doc.as_object_mut().unwrap().remove("value");
    let mut after = state();
    after.body = before.body.clone();
    after.body["elements"][0]["value"] = json!("hello");
    let check = |new: &State, args: Value| {
        state::effect("type_text", &args, &Value::Null, &before, Some(new))
    };
    let args = json!({"element_index":"5","text":"hello","value":"hello"});
    assert_eq!(check(&after, args.clone()), "confirmed");
    assert_eq!(
        check(
            &after,
            json!({"element_index":"5","text":"hello","value":"other"})
        ),
        "unverified"
    );
    after.body["elements"][0]["value"] = json!("hello!");
    assert_eq!(check(&after, args.clone()), "unverified");
    after.body["elements"][0]["value"] = json!("hello");
    after.body["elements"][0]["frame"]["x"] = json!(10);
    assert_eq!(check(&after, args), "unverified");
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
fn readback_replaces_the_consumed_observation_with_a_bound_delta() {
    let mut session = Session {
        connection: None,
        sequence: 0,
        current: None,
        view: None,
        label: None,
        _permit: None,
    };
    let first = session.bind_observation(state(), "Editor".into(), "read", false);
    assert_eq!(first["view"], "full");
    let mut after = state();
    after.body["elements"][0]["value"] = json!("updated");
    after.body["snapshot_id"] = json!("new");
    after.body["elements"][0]["element_token"] = json!("new:5");
    let delta = session.bind_observation(after, "Editor".into(), "input", false);
    assert_eq!(delta["view"], "changes");
    assert_eq!(delta["controls"]["5"]["value"], "updated");
    assert!(delta["controls"].get("7").is_none());
    let bound = session.current.as_ref().unwrap();
    assert_eq!(bound.id, "input");
    assert_eq!(bound.app, "Editor");
    let args = json!({"element_index":"5","window_id":82});
    assert_eq!(
        bound.state.element(&args).unwrap()["element_token"],
        "new:5"
    );
    assert!(!session.accepts(bound, &args));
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

#[test]
fn private_ancestors_block_focus_targeting_and_readback_but_allow_siblings() {
    let mut data = fixture();
    data["structuredContent"]["elements"][0]["parent_index"] = json!(2);
    data["structuredContent"]["elements"]
        .as_array_mut()
        .unwrap()
        .extend([
            json!({"element_index":2,"parent_index":1,"role":"Group"}),
            json!({"element_index":1,"role":"Group"}),
        ]);
    let before = State::read(window(), json!({}), data.clone()).unwrap();
    let args = json!({"window_id":82,"element_index":"5","value":"updated"});
    assert!(before.accepts(&args));
    data["structuredContent"]["elements"][3]["is_password"] = json!(true);
    data["structuredContent"]["elements"][0]["focused"] = json!(true);
    assert!(matches!(
        State::read(window(), json!({"query":"Remember"}), data.clone()),
        Err(ToolOutcome::Failed {
            code: Some(ToolFailureCode::PermissionDenied),
            ..
        })
    ));
    data["structuredContent"]["elements"][0]["focused"] = json!(false);
    data["structuredContent"]["elements"][0]["value"] = json!("updated");
    data["structuredContent"]["elements"][1]["focused"] = json!(true);
    let after = State::read(window(), json!({}), data).unwrap();
    assert_eq!(after.render(None, false).0["redacted"], 3);
    assert!(after.accepts(&json!({"window_id":82,"element_index":"7"})));
    assert!(!after.accepts(&args));
    assert_eq!(
        state::effect("set_value", &args, &Value::Null, &before, Some(&after)),
        "unverified"
    );
}

#[test]
fn private_descendants_cannot_supply_scroll_evidence() {
    let mut data = fixture();
    data["structuredContent"]["elements"][0]["parent_index"] = json!(7);
    data["structuredContent"]["elements"][0]["is_password"] = json!(true);
    for id in [8, 9] {
        data["structuredContent"]["elements"]
            .as_array_mut()
            .unwrap()
            .push(
                json!({"role":"ListItem","element_index":id,"parent_index":5,"frame":{"y":id*10}}),
            );
    }
    let before = State::read(window(), json!({}), data.clone()).unwrap();
    data["structuredContent"]["elements"][2]["frame"]["y"] = json!(40);
    data["structuredContent"]["elements"][3]["frame"]["y"] = json!(50);
    let after = State::read(window(), json!({}), data).unwrap();
    let args = json!({"element_index":"7","direction":"down"});
    assert_eq!(
        state::effect("scroll", &args, &Value::Null, &before, Some(&after)),
        "unverified"
    );
}

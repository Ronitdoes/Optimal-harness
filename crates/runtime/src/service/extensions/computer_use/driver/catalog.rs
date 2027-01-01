use super::*;

pub(in crate::service::extensions) fn catalog() -> Value {
    let app = json!({"type":"string","minLength":1,"maxLength":128,"description":"Exact running app name or decimal process ID."});
    let window = json!({"type":"integer","minimum":1});
    let element = json!({"type":"string","pattern":"^[0-9]{1,9}$"});
    let coordinate = json!({"type":"integer","minimum":0,"maximum":32767});
    let tool = |name: &str, description: &str, mut props: Value, required: &[&str]| {
        if name != "list_apps" {
            props["app"] = app.clone();
        }
        if !matches!(name, "list_apps" | "list_windows") {
            props["window_id"] = window.clone();
        }
        json!({"name":name, "description":description, "inputSchema":{
            "type":"object","properties":props,"required":required,"additionalProperties":false
        }})
    };
    let mut click = tool(
        "click",
        "Click the latest control or a point in its window screenshot.",
        json!({
            "element_index":element,"x":coordinate,"y":coordinate,
            "button":{"enum":["left","right","middle"]},"count":{"type":"integer","minimum":1,"maximum":3}
        }),
        &["app", "window_id"],
    );
    click["inputSchema"]["oneOf"] = json!([
        {"required":["element_index"],"not":{"anyOf":[{"required":["x"]},{"required":["y"]}]}},
        {"required":["x","y"],"not":{"required":["element_index"]}}
    ]);
    json!({"tools":[
        tool("list_apps","List running desktop apps and their process IDs.",json!({}),&[]),
        tool("list_windows","List the windows of one running application.",json!({}),&["app"]),
        tool("get_app_state","Read one window. Query labels, roles, values or automation IDs separated by |. Check returned and total counts. Use full to refresh. Reuse a fresh action observation. For nested controls after a direct_controls view, read again.",json!({
            "query":{"type":"string","minLength":1,"maxLength":256},
            "title":{"type":"string","minLength":1,"maxLength":256,"description":"Select a unique matching window by title substring."},
            "wait_for":{"type":"string","minLength":1,"maxLength":256,"description":"Wait up to 3 seconds for a visible accessibility label, role, automation ID or value. Returns matched and the final view."},
            "full":{"type":"boolean"},"include_screenshot":{"type":"boolean"}
        }),&["app","include_screenshot"]),
        click,
        tool("type_text","Choose position for nonempty fields. Use caret for literal insertion with optional expected final value. Use end to append by replacing the checked contents of a readable plain Edit field.",json!({
            "element_index":element,"text":{"type":"string","minLength":1,"maxLength":16384},
            "position":{"enum":["caret","end"]},"value":{"type":"string","maxLength":16384}
        }),&["app","window_id","element_index","text"]),
        tool("set_value","Replace a control value.",json!({"element_index":element,"value":{"type":"string","maxLength":16384}}),&["app","window_id","element_index","value"]),
        tool("press_key","Send a key to the observed control. On Windows, Enter immediately after a verified browser address replacement can focus and submit that native address bar.",json!({"element_index":element,"key":{"type":"string","minLength":1,"maxLength":32},"modifiers":{"type":"array","maxItems":4,"uniqueItems":true,"items":{"enum":["ctrl","shift","alt","cmd","option"]}}}),&["app","window_id","element_index","key"]),
        tool("scroll","Scroll the indicated control.",json!({"element_index":element,"direction":{"enum":["up","down","left","right"]},"amount":{"type":"integer","minimum":1,"maximum":100}}),&["app","window_id","element_index","direction"]),
        tool("drag","Drag within the latest window screenshot in image pixels.",json!({"from_x":coordinate,"from_y":coordinate,"to_x":coordinate,"to_y":coordinate}),&["app","window_id","from_x","from_y","to_x","to_y"])
    ]})
}

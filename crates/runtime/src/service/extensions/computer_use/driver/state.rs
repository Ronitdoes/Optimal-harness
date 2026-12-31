use super::*;
#[cfg(windows)]
mod direct;

const MAX_VIEW_BYTES: usize = 48 * 1024;
const MAX_FIELD_CHARS: usize = 4096;
const MAX_INPUT_CHARS: usize = 16_384;

#[derive(Debug, PartialEq, Eq, Clone)]
pub(super) struct Window {
    pub pid: u32,
    pub id: u64,
    pub app: String,
    pub title: String,
}

impl Window {
    pub fn target(&self) -> Value {
        json!({"pid":self.pid,"window_id":self.id})
    }

    pub fn label(&self) -> String {
        let label: String = self
            .app
            .trim_end_matches(".exe")
            .chars()
            .filter(|c| c.is_alphanumeric() || " -_".contains(*c))
            .take(22)
            .collect();
        if label.trim().is_empty() {
            "Optimal".into()
        } else {
            label
        }
    }

    pub fn sensitive(&self) -> bool {
        let app = self.app.to_lowercase();
        matches!(
            app.trim_end_matches(".exe"),
            "consent"
                | "credentialuibroker"
                | "logonui"
                | "lockapp"
                | "winlogon"
                | "securityagent"
                | "loginwindow"
                | "authorizationhost"
                | "coreauthui"
                | "pinentry"
                | "polkit-gnome-authentication-agent-1"
                | "polkit-kde-authentication-agent-1"
        ) || protected_title(&self.title)
    }
}

fn protected_title(title: &str) -> bool {
    let title = title.trim().to_lowercase();
    [
        "user account control",
        "windows security",
        "windows hello",
        "enter your password",
        "authentication required",
        "administrator password",
        "unlock keychain",
        "permission request",
        "allow access to",
        "system permissions",
        "security & privacy",
        "privacy & security",
        "authorize application",
    ]
    .iter()
    .any(|word| title == *word || title.starts_with(&format!("{word}:")))
}

fn prompt_label(title: &str) -> bool {
    let label = title.trim().to_lowercase();
    protected_title(&label)
        || [
            "allow access to ",
            "permission request ",
            "enter your password ",
            "authorize application ",
        ]
        .iter()
        .any(|s| label.starts_with(s))
}

fn sensitive(row: &Value) -> bool {
    let private = |field: &str| {
        let text = row[field].as_str().unwrap_or_default().to_ascii_lowercase();
        text.contains("password") || text.contains("securetext") || text.contains("passcode")
    };
    if row["is_password"] == true || row["secure"] == true || private("role") || private("subrole")
    {
        return true;
    }
    let role = row["role"]
        .as_str()
        .unwrap_or_default()
        .to_ascii_lowercase();
    let ordinary_label = matches!(
        role.as_str(),
        "checkbox"
            | "axcheckbox"
            | "button"
            | "axbutton"
            | "hyperlink"
            | "axlink"
            | "link"
            | "text"
            | "statictext"
            | "axstatictext"
            | "label"
    ) && row["value"].as_str().is_none_or(str::is_empty)
        && row["label"]
            .as_str()
            .is_none_or(|s| !s.contains([':', '\n', '\r']));
    !ordinary_label && (private("label") || private("automation_id"))
}

fn matches_query(row: &Value, terms: &[String]) -> bool {
    terms.is_empty()
        || ["role", "label", "value", "automation_id"]
            .iter()
            .any(|key| {
                row[*key].as_str().is_some_and(|s| {
                    let normalized = s.to_lowercase();
                    terms.iter().any(|term| normalized.contains(term))
                })
            })
}

fn rows(body: &Value) -> impl Iterator<Item = &Value> {
    body["elements"].as_array().into_iter().flatten()
}

fn labels(body: &Value) -> impl Iterator<Item = &Value> {
    body["observations"].as_array().into_iter().flatten()
}

fn find(body: &Value, index: u64) -> Option<&Value> {
    let mut matches = rows(body).filter(|e| e["element_index"] == index);
    let first = matches.next()?;
    matches.next().is_none().then_some(first)
}

fn index(args: &Value) -> Option<u64> {
    args["element_index"].as_str()?.parse().ok()
}

fn parent_indices(body: &Value) -> BTreeMap<u64, Option<u64>> {
    rows(body)
        .filter_map(|row| Some((row["element_index"].as_u64()?, row["parent_index"].as_u64())))
        .collect()
}

fn private_controls(body: &Value) -> BTreeSet<u64> {
    let mut private = rows(body)
        .filter(|row| sensitive(row))
        .filter_map(|row| row["element_index"].as_u64())
        .collect::<BTreeSet<_>>();
    if private.is_empty() {
        return private;
    }
    let parents = parent_indices(body);
    for (&index, &parent) in &parents {
        let mut ancestor = parent;
        for _ in 0..parents.len() {
            let Some(id) = ancestor else { break };
            if private.contains(&id) {
                break;
            }
            ancestor = parents.get(&id).copied().flatten();
        }
        if ancestor.is_some() {
            private.insert(index);
        }
    }
    private
}

fn hidden(row: &Value, private: &BTreeSet<u64>) -> bool {
    row["element_index"]
        .as_u64()
        .is_some_and(|i| private.contains(&i))
        || row["parent_index"]
            .as_u64()
            .is_some_and(|i| private.contains(&i))
        || sensitive(row)
}

pub(super) struct State {
    pub window: Window,
    pub read_args: Value,
    pub body: Value,
    pub image: Option<String>,
    pub captured: Instant,
    pub(super) indexed_bounds: Option<Value>,
    private: BTreeSet<u64>,
    #[cfg(windows)]
    direct: Option<desktop_app::DirectControls>,
    pub(super) scoped: bool,
}

impl State {
    pub fn read(
        mut window: Window,
        read_args: Value,
        mut response: Value,
    ) -> Result<Self, ToolOutcome> {
        let body = response["structuredContent"].take();
        if body["pid"] != window.pid
            || body["window_id"] != window.id
            || body["ui_tree_revision"].as_u64().is_none()
            || !body["elements"].is_array()
            || body["snapshot_id"].as_str().is_none()
        {
            return Err(stale());
        }
        let private = private_controls(&body);
        if window.sensitive()
            || body["app_name"].as_str().is_some_and(|app| {
                Window {
                    app: app.to_owned(),
                    ..window.clone()
                }
                .sensitive()
            })
            || body["window_title"].as_str().is_some_and(protected_title)
            || (prompt_label(&window.title)
                || body["window_title"].as_str().is_some_and(prompt_label))
                && rows(&body).any(|row| {
                    matches!(row["role"].as_str(), Some("Button" | "AXButton"))
                        && row["label"].as_str().is_some_and(|s| {
                            matches!(
                                s.trim().to_ascii_lowercase().as_str(),
                                "allow" | "deny" | "approve" | "yes" | "no" | "authorize"
                            )
                        })
                })
            || rows(&body).chain(labels(&body)).any(|row| {
                (row["focused"] == true || read_args["include_screenshot"] == true)
                    && hidden(row, &private)
                    || matches!(
                        row["role"].as_str(),
                        Some("Dialog" | "AXSheet" | "AXDialog")
                    ) && row["label"].as_str().is_some_and(prompt_label)
            })
        {
            return Err(protected());
        }
        if let Some(title) = body["window_title"].as_str() {
            window.title = title.to_owned();
        }
        let image =
            if read_args["include_screenshot"] == true && body["screenshot_frame_valid"] != false {
                screenshot(&response)
            } else {
                None
            };
        Ok(Self {
            window,
            read_args,
            body,
            image,
            private,
            captured: Instant::now(),
            indexed_bounds: None,
            #[cfg(windows)]
            direct: None,
            scoped: false,
        })
    }

    pub(super) fn has_web_content(&self) -> bool {
        rows(&self.body)
            .chain(labels(&self.body))
            .any(|row| row["in_web_content"] == true || row["role"] == "Document")
    }

    #[cfg(windows)]
    pub(super) fn bind_capture(&mut self, windows: &[Value]) {
        if self.image.is_none() || !self.body["frame_scale"].is_null() {
            return;
        }
        let Some(row) = windows
            .iter()
            .find(|row| row["pid"] == self.window.pid && row["window_id"] == self.window.id)
        else {
            return;
        };
        let bounds = &row["bounds"];
        let captured = &self.body["window_bounds"];
        let matches = |inset: i64| {
            [("x", "width"), ("y", "height")]
                .into_iter()
                .all(|(axis, size)| {
                    bounds[axis]
                        .as_i64()
                        .and_then(|n| n.checked_add(inset))
                        .is_some_and(|n| captured[axis] == n)
                        && bounds[size]
                            .as_i64()
                            .is_some_and(|n| n > 2 * inset && captured[size] == n - 2 * inset)
                })
        };
        if matches(0) || matches(1) {
            self.indexed_bounds = Some(bounds.clone());
        }
    }

    pub(super) fn pending_web_update(&self, name: &str, args: &Value, after: &Self) -> bool {
        let Some((old, new)) = self.element(args).zip(after.element(args)) else {
            return false;
        };
        if old["in_web_content"] != true
            || !same_control(old, new)
            || old["frame"] != new["frame"]
            || self.window != after.window
        {
            return false;
        }
        match name {
            "set_value" | "type_text" => {
                old["value"] == new["value"]
                    && args.get("value").is_none_or(|value| value != &new["value"])
            }
            "click" if old["role"] == "CheckBox" => {
                old["selected"].is_boolean() && old["selected"] == new["selected"]
            }
            _ => false,
        }
    }

    fn same_revision(&self, other: &Self) -> bool {
        #[cfg(windows)]
        if self.scoped {
            return self.direct.is_some() && self.direct == other.direct;
        }
        self.body["ui_tree_revision"] == other.body["ui_tree_revision"]
    }

    pub fn same_view(&self, other: &Self, pixels: bool) -> bool {
        let bounds = if pixels {
            &self.body["window_bounds"]
        } else {
            self.indexed_bounds
                .as_ref()
                .unwrap_or(&self.body["window_bounds"])
        };
        self.window == other.window
            && self.same_revision(other)
            && bounds == &other.body["window_bounds"]
            && [
                "pid",
                "window_id",
                "window_title",
                "app_name",
                "frame_scale",
            ]
            .iter()
            .all(|key| self.body[key] == other.body[key])
            && (!pixels
                || self.image.is_some()
                    && self.image == other.image
                    && ["screenshot_width", "screenshot_height"]
                        .iter()
                        .all(|key| self.body[key] == other.body[key]))
    }

    pub fn element(&self, args: &Value) -> Option<&Value> {
        let i = index(args)?;
        let row = find(&self.body, i)?;
        let token = format!("{}:{i}", self.body["snapshot_id"].as_str()?);
        (row["element_token"] == token && row["enabled"] != false && !hidden(row, &self.private))
            .then_some(row)
    }

    pub fn accepts(&self, args: &Value) -> bool {
        if args["window_id"] != self.window.id {
            return false;
        }
        if args.get("element_index").is_some() {
            return self.element(args).is_some();
        }
        let inside = |x: &str, y: &str| {
            let axis = |key: &str, size: &str| {
                args[key]
                    .as_u64()
                    .zip(self.body[size].as_u64())
                    .is_some_and(|(v, n)| v < n)
            };
            axis(x, "screenshot_width") && axis(y, "screenshot_height")
        };
        self.image.is_some()
            && self.body["capture_id"].is_string()
            && (inside("x", "y") || inside("from_x", "from_y") && inside("to_x", "to_y"))
    }

    fn append_base(&self, args: &Value) -> Result<&str, &'static str> {
        let original = self
            .element(args)
            .filter(|row| {
                row["is_password"] == false
                    && row["value"].is_string()
                    && row["role"] == "Edit"
                    && row["actions"]
                        .as_array()
                        .is_some_and(|a| a.iter().any(|v| v == "set_value"))
            })
            .and_then(editable_value)
            .filter(|value| value.chars().count() <= MAX_FIELD_CHARS)
            .ok_or("Append needs a fully readable plain text field that supports replacement.")?;
        let Some(text) = args["text"].as_str() else {
            return Err("Append needs text.");
        };
        if original.chars().count() + text.chars().count() > MAX_INPUT_CHARS
            || args.get("value").is_some()
        {
            return Err(
                "Append accepts only text and a combined field length up to 16384 characters.",
            );
        }
        Ok(original)
    }

    pub fn check_insertion(&self, name: &str, args: &Value) -> Result<(), &'static str> {
        if name != "type_text" {
            return Ok(());
        }
        if args["position"] == "end" {
            return self.append_base(args).map(|_| ());
        }
        if args.get("position").is_none()
            && self
                .element(args)
                .and_then(editable_value)
                .is_some_and(|value| !value.is_empty())
        {
            return Err(
                "The field contains text and the caret may be hidden. Choose position=end to append to a plain field or position=caret for intentional insertion.",
            );
        }
        Ok(())
    }

    pub fn action(&self, name: &str, args: &Value, before: &Self) -> Result<Value, ToolOutcome> {
        let pixel = args.get("element_index").is_none();
        if !before.same_view(self, pixel) || !self.accepts(args) {
            return Err(stale());
        }
        let mut out = self.window.target();
        out["delivery_mode"] = json!("background");
        out["ui_tree_revision"] = self.body["ui_tree_revision"].clone();
        if let Some(row) = self.element(args) {
            let old = before.element(args).ok_or_else(stale)?;
            if !same_control(old, row)
                || [
                    "frame", "value", "selected", "checked", "expanded", "focused",
                ]
                .iter()
                .any(|k| old[k] != row[k])
            {
                return Err(stale());
            }
            out["element_token"] = row["element_token"].clone();
        } else if name == "click" {
            out["capture_id"] = self.body["capture_id"].clone();
        }
        if name == "type_text" {
            if args["position"] == "end" {
                let original = self
                    .append_base(args)
                    .map_err(|reason| failed(ToolFailureCode::ScopeUnavailable, reason))?;
                let text = args["text"].as_str().ok_or_else(stale)?;
                out["value"] = json!(format!("{original}{text}"));
                return Ok(out);
            }
            out["literal"] = json!(true);
        }
        for key in [
            "x",
            "y",
            "from_x",
            "from_y",
            "to_x",
            "to_y",
            "text",
            "value",
            "key",
            "modifiers",
            "button",
            "count",
            "direction",
            "amount",
        ] {
            if name == "type_text" && key == "value" {
                continue;
            }
            if let Some(value) = args.get(key) {
                out[key] = value.clone();
            }
        }
        Ok(out)
    }

    pub fn render(&self, previous: Option<&View>, full: bool) -> (Value, View) {
        let mut view = View {
            window: self.window.clone(),
            query: self.read_args["query"].clone(),
            scoped: self.scoped,
            rows: BTreeMap::new(),
        };
        let terms = self.read_args["query"]
            .as_str()
            .unwrap_or_default()
            .split('|')
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_lowercase)
            .collect::<Vec<_>>();
        let mut selected = BTreeSet::new();
        let parents = parent_indices(&self.body);
        if !terms.is_empty() {
            for row in rows(&self.body)
                .chain(labels(&self.body))
                .filter(|r| !hidden(r, &self.private) && matches_query(r, &terms))
            {
                let mut current = row["element_index"]
                    .as_u64()
                    .or_else(|| row["parent_index"].as_u64());
                while let Some(id) = current {
                    if !selected.insert(id) {
                        break;
                    }
                    current = parents.get(&id).copied().flatten();
                }
            }
        }
        let mut used = 0;
        let mut redacted = 0;
        let mut truncated =
            self.body["truncated"] == true || self.body["elements_complete"] == false;
        let controls =
            rows(&self.body).filter_map(|r| Some((r["element_index"].as_u64()?.to_string(), r)));
        let notes = labels(&self.body)
            .enumerate()
            .map(|(i, r)| (format!("note{i}"), r));
        for (key, row) in controls.chain(notes) {
            if hidden(row, &self.private) {
                redacted += 1;
                continue;
            }
            if !terms.is_empty()
                && !row["element_index"]
                    .as_u64()
                    .map_or_else(|| matches_query(row, &terms), |i| selected.contains(&i))
            {
                continue;
            }
            let mut data = json!({});
            for k in [
                "role",
                "label",
                "automation_id",
                "value",
                "selected",
                "checked",
                "expanded",
                "enabled",
                "focused",
                "in_web_content",
                "parent_index",
                "actions",
            ] {
                if let Some(value) = row.get(k) {
                    data[k] = match value.as_str() {
                        Some(s) if s.chars().count() > MAX_FIELD_CHARS => {
                            truncated = true;
                            json!(s.chars().take(MAX_FIELD_CHARS).collect::<String>())
                        }
                        _ => value.clone(),
                    };
                }
            }
            if let Some(value) = editable_value(row)
                && data.get("value").is_none()
            {
                data["value"] = json!(value);
            }
            used += data.to_string().len() + key.len() + 5;
            if used > MAX_VIEW_BYTES {
                truncated = true;
                break;
            }
            view.rows.insert(key, data);
        }
        let baseline = previous.filter(|p| {
            !full && p.window == view.window && p.query == view.query && p.scoped == self.scoped
        });
        let changed = view
            .rows
            .iter()
            .filter(|(k, v)| baseline.is_none_or(|p| p.rows.get(*k) != Some(*v)))
            .collect::<BTreeMap<_, _>>();
        let removed: Vec<_> = baseline
            .into_iter()
            .flat_map(|p| p.rows.keys())
            .filter(|k| !view.rows.contains_key(*k))
            .collect();
        let mut result = json!({"window_id":self.window.id,"pid":self.window.pid,"title":self.window.title,
            "view":if baseline.is_some(){"changes"}else{"full"},"controls":changed,"removed":removed,
            "truncated":truncated,"total":self.body["total_element_count"].as_u64().unwrap_or(parents.len() as u64).saturating_add(labels(&self.body).count() as u64),
            "returned":view.rows.len(),"redacted":redacted});
        if self.scoped {
            result["scope"] = json!("direct_controls");
        }
        if let Some(
            status @ ("not_observable_in_window_scope" | "may_be_incomplete_in_window_scope"),
        ) = self.body["capture_coverage"]["browser_chrome"]["status"].as_str()
        {
            result["browser_chrome"] = json!(status);
            result["web_content_observed"] = json!(self.has_web_content());
        }
        if self.read_args["include_screenshot"] == true {
            result["screenshot"] = json!(if self.image.is_some() {
                "Temporary window image attached"
            } else {
                "No usable image within 2 MiB. Use control indexes."
            });
        }
        (result, view)
    }
}

pub(super) struct View {
    window: Window,
    query: Value,
    scoped: bool,
    rows: BTreeMap<String, Value>,
}

impl View {
    pub fn includes(&self, args: &Value) -> bool {
        args["element_index"]
            .as_str()
            .is_none_or(|k| self.rows.contains_key(k))
    }
}

fn same_control(old: &Value, new: &Value) -> bool {
    [
        "role",
        "label",
        "automation_id",
        "parent_index",
        "element_index",
    ]
    .iter()
    .all(|k| old[k] == new[k])
        && (old["in_web_content"] == true) == (new["in_web_content"] == true)
}

fn editable_value(row: &Value) -> Option<&str> {
    if sensitive(row) || row["truncated"] == true || row["value_truncated"] == true {
        return None;
    }
    match row.get("value") {
        Some(v) => v.as_str(),
        None if row["role"] == "Edit" && row["is_password"] == false => Some(""),
        _ => None,
    }
}

fn inserted(old: &str, new: &str, text: &str) -> bool {
    if text.is_empty() || old.len().checked_add(text.len()) != Some(new.len()) {
        return false;
    }
    let prefix = old
        .bytes()
        .zip(new.bytes())
        .take_while(|(a, b)| a == b)
        .count();
    let suffix = old
        .bytes()
        .rev()
        .zip(new.bytes().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let start = old.len().saturating_sub(suffix);
    let end = prefix + text.len();
    start <= prefix
        && new
            .get(new.ceil_char_boundary(start)..new.floor_char_boundary(end))
            .is_some_and(|part| part.contains(text))
}

fn scrolled(args: &Value, before: &State, after: &State) -> bool {
    let (axis, sign) = match args["direction"].as_str() {
        Some("down") => ("y", -1.0),
        Some("up") => ("y", 1.0),
        Some("right") => ("x", -1.0),
        Some("left") => ("x", 1.0),
        _ => return false,
    };
    let Some(parent) = index(args) else {
        return false;
    };
    let old = rows(&before.body)
        .filter_map(|row| Some((row["element_index"].as_u64()?, row)))
        .collect::<BTreeMap<_, _>>();
    let mut offsets = Vec::new();
    for new in rows(&after.body) {
        let Some(id) = new["element_index"].as_u64() else {
            continue;
        };
        let Some(previous) = old.get(&id) else {
            continue;
        };
        if before.private.contains(&id)
            || after.private.contains(&id)
            || !same_control(previous, new)
        {
            continue;
        }
        let Some((from, to)) = previous["frame"][axis]
            .as_f64()
            .zip(new["frame"][axis].as_f64())
        else {
            continue;
        };
        if (to - from) * sign <= 0.0 {
            continue;
        }
        let mut ancestor = previous["parent_index"].as_u64();
        for _ in 0..32 {
            let Some(id) = ancestor else {
                break;
            };
            if id == parent {
                if offsets.contains(&(to - from)) {
                    return true;
                }
                offsets.push(to - from);
                break;
            }
            ancestor = old.get(&id).and_then(|row| row["parent_index"].as_u64());
        }
    }
    false
}

pub(super) fn effect(
    name: &str,
    args: &Value,
    driver: &Value,
    before: &State,
    after: Option<&State>,
) -> &'static str {
    let reported = driver["effect"].as_str();
    if reported == Some("partial") {
        return "partial";
    }
    if reported == Some("refused") {
        return "refused";
    }
    if driver["verified"] == false
        || index(args).is_some_and(|id| {
            before.private.contains(&id) || after.is_some_and(|a| a.private.contains(&id))
        })
    {
        return "unverified";
    }
    if let Some((old, new)) = before
        .element(args)
        .zip(after.and_then(|a| find(&a.body, index(args)?)))
        .filter(|(old, new)| same_control(old, new))
    {
        if matches!(name, "type_text" | "set_value") {
            if old["in_web_content"] == true {
                return "unverified";
            }
            let Some(b) = editable_value(new) else {
                return "unverified";
            };
            if name == "set_value" && args["value"] == b {
                return "confirmed";
            }
            if name == "type_text"
                && old["role"] == "Document"
                && !before.body["capture_coverage"]["browser_chrome"].is_object()
                && old.get("value").is_none()
                && old["truncated"] != true
                && old["value_truncated"] != true
                && old["frame"].is_object()
                && old["frame"] == new["frame"]
                && old["actions"]
                    .as_array()
                    .is_some_and(|a| a.iter().any(|v| v == "text"))
                && !b.is_empty()
                && args["text"] == b
                && args.get("value").is_none_or(|v| v == b)
            {
                return "confirmed";
            }
            let Some(a) = editable_value(old) else {
                return "unverified";
            };
            if name == "type_text"
                && let Some(text) = args["text"].as_str()
            {
                if args["position"] == "end" {
                    if b.strip_prefix(a) == Some(text) {
                        return "confirmed";
                    }
                } else if inserted(a, b, text) {
                    if args.get("value").is_none() {
                        return if a.is_empty() {
                            "confirmed"
                        } else {
                            "unverified"
                        };
                    }
                    if args["value"] == b {
                        return "confirmed";
                    }
                }
            }
            return if a == b { "suspected_noop" } else { "partial" };
        }
        if name == "scroll"
            && let Some(after) = after
            && old["frame"] == new["frame"]
            && scrolled(args, before, after)
        {
            return "confirmed";
        }
        if name == "click"
            && ["selected", "checked", "expanded"]
                .iter()
                .any(|k| old[k].is_boolean() && new[k].is_boolean() && old[k] != new[k])
        {
            return "confirmed";
        }
    }
    if matches!(name, "type_text" | "set_value") {
        return "unverified";
    }
    match reported {
        Some("confirmed") if driver["evidence"].as_array().is_some_and(|e| !e.is_empty()) => {
            "confirmed"
        }
        Some("suspected_noop") => "suspected_noop",
        _ => "unverified",
    }
}

use super::*;

const MAX_VIEW_BYTES: usize = 48 * 1024;
const MAX_FIELD_CHARS: usize = 4096;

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
    ["user account control","windows security","windows hello","enter your password",
        "authentication required","administrator password","unlock keychain","permission request",
        "allow access to","system permissions","security & privacy","privacy & security","authorize application"]
        .iter().any(|word| title == *word || title.starts_with(&format!("{word}:")))
}

fn prompt_label(title: &str) -> bool {
    let label=title.trim().to_lowercase();
    protected_title(&label) || ["allow access to ", "permission request ", "enter your password ", "authorize application "]
        .iter().any(|s|label.starts_with(s))
}

fn sensitive(row: &Value) -> bool {
    let private = |field:&str| {
        let text=row[field].as_str().unwrap_or_default().to_ascii_lowercase();
        text.contains("password") || text.contains("securetext") || text.contains("passcode")
    };
    if row["is_password"]==true || row["secure"]==true || private("role") || private("subrole") {
        return true;
    }
    let role=row["role"].as_str().unwrap_or_default().to_ascii_lowercase();
    !matches!(role.as_str(),"checkbox"|"axcheckbox"|"button"|"axbutton"|"hyperlink"|"axlink"|"link"|"text"|"statictext"|"axstatictext"|"label")
        && (private("label") || private("automation_id"))
}

fn matches_query(row:&Value,terms:&[String])->bool {
    terms.is_empty() || ["role","label","value","automation_id"].iter().any(|key|{
        row[*key].as_str().is_some_and(|s|{
            let normalized=s.to_lowercase();
            terms.iter().any(|term|normalized.contains(term))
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

pub(super) struct State {
    pub window: Window,
    pub read_args: Value,
    pub body: Value,
    pub image: Option<String>,
}

impl State {
    pub fn read(
        window: Window,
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
        if window.sensitive()
            || body["app_name"].as_str().is_some_and(|app| {
                Window {
                    app: app.to_owned(),
                    ..window.clone()
                }
                .sensitive()
            })
            || body["window_title"].as_str().is_some_and(protected_title)
            || (prompt_label(&window.title) || body["window_title"].as_str().is_some_and(prompt_label))
                && rows(&body).any(|row| matches!(row["role"].as_str(),Some("Button"|"AXButton"))
                    && row["label"].as_str().is_some_and(|s|matches!(s.trim().to_ascii_lowercase().as_str(),"allow"|"deny"|"approve"|"yes"|"no"|"authorize")))
            || rows(&body).chain(labels(&body)).any(|row| {
                sensitive(row)
                    && (row["focused"] == true || read_args["include_screenshot"] == true)
                    || matches!(
                        row["role"].as_str(),
                        Some("Dialog" | "AXSheet" | "AXDialog")
                    ) && row["label"].as_str().is_some_and(prompt_label)
            })
        {
            return Err(protected());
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
        })
    }

    pub fn same_view(&self, other: &Self, pixels: bool) -> bool {
        self.window == other.window
            && [
                "pid",
                "window_id",
                "window_title",
                "app_name",
                "window_bounds",
                "ui_tree_revision",
                "frame_scale",
                "screenshot_width",
                "screenshot_height",
            ]
            .iter()
            .all(|key| self.body[key] == other.body[key])
            && (!pixels || self.image.is_some() && self.image == other.image)
    }

    pub fn element(&self, args: &Value) -> Option<&Value> {
        let i = index(args)?;
        let row = find(&self.body, i)?;
        let token = format!("{}:{i}", self.body["snapshot_id"].as_str()?);
        (row["element_token"] == token && row["enabled"] != false && !sensitive(row)).then_some(row)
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
            if name == "type_text" && key=="value" {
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
            rows: BTreeMap::new(),
        };
        let terms = self.read_args["query"].as_str().unwrap_or_default().split('|')
            .map(str::trim).filter(|s|!s.is_empty()).map(str::to_lowercase).collect::<Vec<_>>();
        let mut selected = BTreeSet::new();
        let parents = rows(&self.body).filter_map(|row|Some((row["element_index"].as_u64()?,row["parent_index"].as_u64()))).collect::<BTreeMap<_,_>>();
        let private = rows(&self.body).filter(|row|sensitive(row)).filter_map(|row|row["element_index"].as_u64()).collect::<BTreeSet<_>>();
        let hidden = |row:&Value| {
            if sensitive(row) {return true;}
            if private.is_empty(){return false;}
            let mut parent = row["parent_index"].as_u64();
            for _ in 0..parents.len(){
                let Some(id)=parent else{return false;};
                if private.contains(&id){return true;}
                parent=parents.get(&id).copied().flatten();
            }
            parent.is_some()
        };
        if !terms.is_empty(){
            for row in rows(&self.body).chain(labels(&self.body)).filter(|r| !hidden(r) && matches_query(r,&terms)) {
                let mut current = row["element_index"].as_u64().or_else(||row["parent_index"].as_u64());
                while let Some(id)=current {
                    if !selected.insert(id){break;}
                    current=parents.get(&id).copied().flatten();
                }
            }
        }
        let mut used = 0;
        let mut redacted=0;
        let mut truncated =
            self.body["truncated"] == true || self.body["elements_complete"] == false;
        let controls =
            rows(&self.body).filter_map(|r| Some((r["element_index"].as_u64()?.to_string(), r)));
        let notes = labels(&self.body)
            .enumerate()
            .map(|(i, r)| (format!("note{i}"), r));
        for (key, row) in controls.chain(notes) {
            if hidden(row) {
                redacted+=1;
                continue;
            }
            if !terms.is_empty() && !row["element_index"].as_u64().map_or_else(||matches_query(row,&terms),|i|selected.contains(&i)) {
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
            if let Some(value)=editable_value(row) && data.get("value").is_none(){
                data["value"]=json!(value);
            }
            used += data.to_string().len() + key.len() + 5;
            if used > MAX_VIEW_BYTES {
                truncated = true;
                break;
            }
            view.rows.insert(key, data);
        }
        let baseline =
            previous.filter(|p| !full && p.window == view.window && p.query == view.query);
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
            "truncated":truncated,"total":self.body["total_element_count"].as_u64().unwrap_or(parents.len() as u64),
            "returned":view.rows.len(),"redacted":redacted});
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
    if driver["verified"] == false {
        return "unverified";
    }
    if let Some((old, new)) = before
        .element(args)
        .zip(after.and_then(|a| find(&a.body, index(args)?)))
        .filter(|(old, new)| same_control(old, new))
    {
        if matches!(name, "type_text" | "set_value")
            && let Some((a, b)) = old["value"].as_str().zip(new["value"].as_str())
        {
            if name == "set_value" && args["value"] == b
                || name == "type_text" && args["text"].as_str().is_some_and(|t| inserted(a, b, t))
            {
                return "confirmed";
            }
            return if a == b { "suspected_noop" } else { "partial" };
        }
        if name == "click"
            && ["selected", "checked", "expanded"]
                .iter()
                .any(|k| old[k].is_boolean() && new[k].is_boolean() && old[k] != new[k])
        {
            return "confirmed";
        }
    }
    match reported {
        Some("confirmed") if driver["evidence"].as_array().is_some_and(|e| !e.is_empty()) => {
            "confirmed"
        }
        Some("suspected_noop") => "suspected_noop",
        _ => "unverified",
    }
}

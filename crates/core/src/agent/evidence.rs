use super::*;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Effect {
    LaunchRequested,
    Confirmed,
    Uncertain,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ToolEvidence {
    pub message_index: usize,
    pub call_id: String,
    pub tool: String,
    pub status: String,
    pub exit_code: Option<i64>,
    pub partial: bool,
    pub revision: Option<String>,
    pub path: Option<String>,
    pub lines: Option<(u64, u64)>,
    pub revision_changed: bool,
    pub failed_items: usize,
}

fn failed_items(data: &Value) -> usize {
    data["results"].as_array().map_or(0, |items| {
        items
            .iter()
            .filter(|item| item["status"] == "failed")
            .count()
    })
}

#[derive(Default)]
pub(super) struct Ledger {
    pub(super) records: Vec<ToolEvidence>,
    replay: BTreeMap<[u8; 32], Effect>,
    browser_tab: Option<u64>,
    unresolved_checks: BTreeMap<[u8; 32], &'static str>,
    read_frontiers: BTreeMap<(String, String), (u64, u64)>,
    command: Option<&'static str>,
    edit: Option<&'static str>,
    partial_search: bool,
    stale_read: bool,
    desktop: BTreeMap<String, DesktopProgress>,
}

const MAX_UNCHANGED_READS: usize = 2;
const MAX_FAILED_INPUTS: usize = 3;
const MAX_RECOVERY_STEPS: usize = 8;

#[derive(Default)]
struct DesktopProgress {
    read: Option<[u8; 32]>,
    last_request: Option<[u8; 32]>,
    unchanged: usize,
    failures: usize,
    recovery_steps: usize,
    failed_tool: Option<String>,
}

fn desktop_scope(args: &Map<String, Value>) -> String {
    let input = args.get("arguments").unwrap_or(&Value::Null);
    if let Some(id) = input["window_id"].as_u64() {
        return format!("window-{id}");
    }
    let app = input["app"]
        .as_str()
        .unwrap_or_default()
        .trim()
        .to_lowercase();
    format!("app-{}", app.trim_end_matches(".exe"))
}

fn desktop_read(tool: &str) -> bool {
    matches!(
        tool,
        "list_windows" | "list_apps" | "get_app_state" | "query"
    )
}

impl DesktopProgress {
    fn observe(&mut self, args: &Map<String, Value>, outcome: &Value) {
        let Some(tool) = args.get("tool").and_then(Value::as_str) else {
            return;
        };
        let data = &outcome["result"];
        if outcome["status"] == "skipped" {
            return;
        }
        let reading = desktop_read(tool);
        if !reading && (data["verified"] == true || data["launch_requested"] == true) {
            *self = Self::default();
            return;
        }
        if self.failures > 0 {
            self.recovery_steps += 1;
        }
        if reading {
            let key = if outcome["status"] == "success" {
                let mut h = Sha256::new();
                h.update(tool);
                h.update(serde_json::to_vec(data).expect("desktop read"));
                h.finalize().into()
            } else {
                fingerprint("mcp_call", args, None)
            };
            let request = fingerprint("mcp_call", args, None);
            self.unchanged = if self.read == Some(key) && self.last_request == Some(request) {
                self.unchanged + 1
            } else {
                0
            };
            self.read = Some(key);
            self.last_request = Some(request);
        } else {
            self.read = None;
            self.unchanged = 0;
            if outcome["status"] == "not_sent"
                || outcome["status"] == "failed"
                || crate::tools::unverified_effect(data) && data["changed"] != true
            {
                self.failures += 1;
                self.failed_tool = Some(tool.to_owned());
            }
        }
    }

    fn blocked(&self, tool: &str, args: &Map<String, Value>) -> Option<&'static str> {
        if self.unchanged >= MAX_UNCHANGED_READS
            && self.last_request == Some(fingerprint("mcp_call", args, None))
        {
            Some(
                "Identical desktop inspections returned no new information. No calls ran. Use the latest view or change the target or query.",
            )
        } else if self.recovery_steps >= MAX_RECOVERY_STEPS && !desktop_read(tool) {
            Some(
                "Desktop recovery reached its limit for this target without a verified result. Inspect any uncertain effects or report the remaining blocker. No calls ran.",
            )
        } else if self.failures >= MAX_FAILED_INPUTS && self.failed_tool.as_deref() == Some(tool) {
            Some(
                "Repeated desktop input made no progress. No calls ran. Choose a genuinely different supported control or report the blocker. Never replay uncertain input.",
            )
        } else {
            None
        }
    }
}

pub(super) fn complete_success(result: &Value) -> bool {
    let data = &result["result"];
    result["status"] == "success"
        && data.is_object()
        && failed_items(data) == 0
        && !partial(data)
        && !crate::tools::unverified_effect(data)
        && data["exit_code"].as_i64().is_none_or(|code| code == 0)
}

fn partial(data: &Value) -> bool {
    data["truncated"] == true || data["fully_read"] == false || data["coverage_complete"] == false
}

fn launch_app<'a>(name: &str, args: &'a Map<String, Value>) -> Option<&'a str> {
    if name == "mcp_call"
        && args.get("server")?.as_str()? == crate::tools::COMPUTER_USE_SERVER
        && args.get("tool")? == "open_app"
    {
        args.get("arguments")?["app"].as_str()
    } else {
        None
    }
}

fn normalize_http(args: &mut Map<String, Value>) {
    args.remove("timeout_seconds");
    args.remove("max_bytes");
    if let Some(Value::String(method)) = args.get_mut("method") {
        method.make_ascii_uppercase();
    }
    if let Some(Value::String(address)) = args.get_mut("url")
        && let Ok(mut url) = url::Url::parse(address)
    {
        url.set_fragment(None);
        *address = url.into();
    }
    let headers = match args.get("headers") {
        Some(Value::Object(map)) => Some(map.clone()),
        Some(Value::String(s)) => serde_json::from_str::<Map<String, Value>>(s).ok(),
        _ => None,
    };
    if let Some(headers) = headers {
        if headers.is_empty() {
            args.remove("headers");
        } else {
            args.insert(
                "headers".into(),
                Value::Object(
                    headers
                        .into_iter()
                        .map(|(k, v)| (k.to_ascii_lowercase(), v))
                        .collect(),
                ),
            );
        }
    }
}

pub(super) fn fingerprint(
    name: &str,
    args: &Map<String, Value>,
    browser_tab: Option<u64>,
) -> [u8; 32] {
    let mut hash = Sha256::new();
    hash.update(name.as_bytes());
    hash.update([0]);
    let mut normalized = Value::Object(args.clone());
    if name == "http_request" {
        normalize_http(normalized.as_object_mut().expect("arguments object"));
    } else if name == crate::browser::ACT && args.contains_key("observation_id") {
        normalized["observation_id"] = Value::from(browser_tab);
    } else if let Some(app) = launch_app(name, args) {
        normalized["arguments"]["app"] = Value::String(app.to_lowercase());
        if let Some(input) = normalized["arguments"].as_object_mut() {
            input.remove("observe");
        }
    } else if name == "mcp_call"
        && normalized["server"] == crate::tools::COMPUTER_USE_SERVER
        && normalized["tool"] == "type_text"
        && let Some(input) = normalized["arguments"].as_object_mut()
    {
        input.remove("value");
        if input.get("position").is_some_and(|p| p == "caret") {
            input.remove("position");
        }
    }
    normalized.sort_all_objects();
    hash.update(serde_json::to_vec(&normalized).expect("JSON arguments"));
    hash.finalize().into()
}

pub(super) fn mutation(name: &str, args: &Map<String, Value>) -> bool {
    let flag = |k: &str| args.get(k).and_then(Value::as_bool) == Some(true);
    match name {
        "bg_process" => !matches!(
            args.get("action").and_then(Value::as_str),
            Some("list" | "logs" | "port_owner")
        ),
        "http_request" => args
            .get("method")
            .and_then(Value::as_str)
            .is_some_and(|m| !m.eq_ignore_ascii_case("GET") && !m.eq_ignore_ascii_case("HEAD")),
        "write_file" => !flag("propose"),
        "delete_file" => !flag("preview"),
        "execute_command" => true,
        "mcp_call" => {
            args.get("server").and_then(Value::as_str) != Some(crate::tools::COMPUTER_USE_SERVER)
                || !matches!(
                    args.get("tool").and_then(Value::as_str),
                    Some("get_app_state" | "list_apps" | "list_windows" | "query")
                )
        }
        crate::browser::ACT => args.get("action").and_then(Value::as_str) != Some("wait_for"),
        crate::subagent::TOOL => !matches!(
            args.get("action").and_then(Value::as_str),
            Some("wait" | "status")
        ),
        "edit_file" | "delete_directory" | "batch_file_ops" => true,
        _ => false,
    }
}

fn effect(status: &str) -> Option<Effect> {
    match status {
        "success" | "applied" => Some(Effect::Confirmed),
        "interrupted" | "outcome_unknown" | "output_omitted" => Some(Effect::Uncertain),
        _ => None,
    }
}

impl Ledger {
    pub(super) fn restore(&mut self, history: &[Message], start: usize) {
        let mut batch = BTreeMap::new();
        for (index, message) in history.iter().enumerate().skip(start) {
            if message.role != Role::Tool {
                batch.clear();
            }
            for block in &message.content {
                match block {
                    Content::ToolCall(call) if message.role == Role::Assistant => {
                        batch.insert(call.id.as_str(), call);
                    }
                    Content::ToolResult { call_id, result } if message.role == Role::Tool => {
                        if let Some(call) = batch.remove(call_id.as_str()) {
                            let args = crate::tools::parse_arguments(
                                call,
                                Some(crate::tools::SHELL_MODES),
                            )
                            .or_else(|_| serde_json::from_str(&call.arguments))
                            .unwrap_or_default();
                            self.observe(index, call_id, &call.name, &args, result, true);
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub(super) fn observe(
        &mut self,
        index: usize,
        id: &str,
        name: &str,
        args: &Map<String, Value>,
        result: &Value,
        resuming: bool,
    ) {
        let data = &result["result"];
        let status = result["status"].as_str().unwrap_or_default();
        if name == "mcp_call"
            && args.get("server").and_then(Value::as_str) == Some(crate::tools::COMPUTER_USE_SERVER)
        {
            self.desktop
                .entry(desktop_scope(args))
                .or_default()
                .observe(args, result);
        }
        let unverified = crate::tools::unverified_effect(data);
        let state = if matches!(name, crate::browser::ACT | "mcp_call")
            && ((matches!(status, "success" | "applied") && unverified)
                || result["code"] == "cleanup_unconfirmed")
        {
            Some(Effect::Uncertain)
        } else {
            effect(status)
        };
        let confirmed = state == Some(Effect::Confirmed);
        if let Some(state) = state
            && (resuming || state == Effect::Uncertain)
            && mutation(name, args)
        {
            let key = fingerprint(name, args, self.browser_tab);
            if state == Effect::Uncertain {
                self.replay.insert(key, state);
            } else {
                let restored = if launch_app(name, args).is_some() {
                    Effect::LaunchRequested
                } else {
                    state
                };
                self.replay.entry(key).or_insert(restored);
            }
        }
        if crate::browser::is_browser(name) && confirmed && data["observation_id"].is_string() {
            self.browser_tab = data["active_tab"].as_u64();
        }
        let failed = failed_items(data);
        let lines = data["lines"].as_array().and_then(|lines| {
            Some((
                lines.first()?["number"].as_u64()?,
                lines.last()?["number"].as_u64()?,
            ))
        });
        let mut is_partial = partial(data) || failed > 0 || unverified;
        if name == "read_file"
            && confirmed
            && let (Some(path), Some(revision)) = (data["path"].as_str(), data["revision"].as_str())
        {
            let req = (
                args.get("start_line")
                    .and_then(Value::as_u64)
                    .unwrap_or(1)
                    .max(1),
                args.get("byte_offset").and_then(Value::as_u64).unwrap_or(0),
            );
            let key = (path.to_owned(), revision.to_owned());
            let prev = self.read_frontiers.get(&key).copied();
            let contiguous_from_start =
                req == (1, 0) || prev.is_some_and(|frontier| req <= frontier);
            if contiguous_from_start {
                if data["truncated"] == true
                    && let Some(next_line) = data["next_line"]
                        .as_u64()
                        .or_else(|| data["next"]["start_line"].as_u64())
                {
                    let next = (
                        next_line,
                        data["next_byte_offset"]
                            .as_u64()
                            .or_else(|| data["next"]["byte_offset"].as_u64())
                            .unwrap_or(0),
                    );
                    if prev.is_none_or(|frontier| next > frontier) {
                        self.read_frontiers.insert(key, next);
                    }
                } else if data["truncated"] != true
                    && data["next_line"].is_null()
                    && !data["lines"]
                        .as_array()
                        .is_some_and(|lines| lines.iter().any(|l| l["line_truncated"] == true))
                {
                    is_partial = false;
                }
            }
        }
        self.records.push(ToolEvidence {
            message_index: index,
            call_id: id.into(),
            tool: name.into(),
            status: status.into(),
            exit_code: data["exit_code"].as_i64(),
            partial: is_partial,
            revision: data["revision"].as_str().map(str::to_owned),
            path: data["path"].as_str().map(str::to_owned),
            lines,
            revision_changed: data["revision_changed"] == true,
            failed_items: failed,
        });
        match name {
            "execute_command" => {
                let issue = if !confirmed {
                    Some(
                        "The command has no confirmed successful result. Check its recorded outcome before claiming success.",
                    )
                } else if data["exit_code"].as_i64().is_some_and(|code| code != 0) {
                    Some(
                        "The command exited unsuccessfully. Check the failure and rerun the relevant tests before claiming they passed.",
                    )
                } else if data["exit_code"] != 0 {
                    Some("The command exit status is unavailable. Its result is unverified.")
                } else if data["stdout"].as_str().is_some_and(|s| {
                    s.lines().any(|line| line.trim() == "running 0 tests")
                        && !s.lines().any(|line| {
                            line.starts_with("running ") && !line.starts_with("running 0 ")
                        })
                }) {
                    Some(
                        "The test command reported zero tests. Check the filter before claiming a pass.",
                    )
                } else {
                    None
                };
                let key = fingerprint(name, args, self.browser_tab);
                if let Some(reason) = issue {
                    self.unresolved_checks.insert(key, reason);
                } else {
                    self.unresolved_checks.remove(&key);
                }
                self.command = issue.or_else(|| self.unresolved_checks.values().next().copied());
            }
            "edit_file" | "write_file" | "delete_file" | "delete_directory" | "batch_file_ops" => {
                self.edit = if status == "applied" {
                    self.command = Some(
                        "The workspace changed. Earlier checks do not verify the current revision.",
                    );
                    (failed > 0).then_some(
                        "Some batch items failed. Review individual results before claiming the entire change was applied.",
                    )
                } else {
                    Some(
                        "The operation did not confirm a live change. Inspect the current file before claiming the edit was applied.",
                    )
                };
            }
            "read_file" => self.stale_read = confirmed && data["revision_changed"] == true,
            "search" => self.partial_search = !confirmed || partial(data),
            _ => {}
        }
    }

    pub(super) fn guidance(&self) -> Option<&'static str> {
        if self.replay.values().any(|s| *s == Effect::Uncertain) {
            return Some(
                "A previous operation may have executed. Check its effects with read-only tools. Do not replay an uncertain change.",
            );
        }
        if self
            .desktop
            .values()
            .any(|d| d.unchanged >= MAX_UNCHANGED_READS || d.failures >= 2)
        {
            return Some(
                "Desktop steps made no progress. Use the latest observation, change strategy or report the specific blocker. Do not repeat unchanged reads or uncertain actions.",
            );
        }
        if self.stale_read {
            return Some(
                "A file revision changed. Discard evidence from its previous revision and reread any missing ranges.",
            );
        }
        if self.partial_search {
            return Some(
                "Search coverage is incomplete. Qualify scope or search the missing paths before claiming absence.",
            );
        }
        self.edit.or(self.command)
    }

    pub(super) fn desktop_warning(&self, calls: &[BoundCall]) -> Option<String> {
        for entry in calls {
            let call = &entry.call;
            if call.is_computer_use()
                && let Some(tool) = call.arguments().get("tool").and_then(Value::as_str)
                && let Some(progress) = self.desktop.get(&desktop_scope(call.arguments()))
                && let Some(reason) = progress.blocked(tool, call.arguments())
            {
                return Some(reason.to_owned());
            }
        }
        None
    }

    pub(super) fn replay_warning(&self, calls: &[BoundCall]) -> Option<(usize, &'static str)> {
        if self.replay.is_empty() {
            return None;
        }
        calls.iter().enumerate().find_map(|(index,entry)| {
            let call = &entry.call;
            let key = fingerprint(call.name(), call.arguments(), self.browser_tab);
            let state = self.replay.get(&key)?;
            Some((index,match state {
                Effect::LaunchRequested => "Launch already requested. Inspect the app with get_app_state or list_apps before proceeding.",
                Effect::Confirmed => "The operation already completed. Use the existing result instead of repeating the batch. Inspect the current state if needed.",
                Effect::Uncertain => "The previous execution is uncertain. The duplicate batch was withheld. Inspect its effects or report the uncertainty.",
            }))
        })
    }

    pub(super) fn advance(&mut self) {
        self.replay.retain(|_, state| *state != Effect::Confirmed);
    }

    pub(super) fn needs_review(&self) -> bool {
        self.command.is_some() || self.edit.is_some() || self.partial_search
    }

    pub(super) fn conflict(&self, text: &str) -> Option<&'static str> {
        if !self.needs_review() {
            return None;
        }
        let mut code = false;
        for line in text.lines() {
            let line = line.trim();
            if line.starts_with("```") {
                code = !code;
                continue;
            }
            if code || line.starts_with(['>', '"', '\'']) {
                continue;
            }
            let claim = line
                .trim_start_matches("- ")
                .trim_matches(['*', '.', '!'])
                .to_ascii_lowercase();
            let problem = match claim.as_str() {
                "all tests passed"
                | "all tests pass"
                | "tests passed"
                | "tests pass"
                | "all checks passed"
                | "all checks pass"
                | "build succeeded"
                | "build passed"
                | "verification passed" => self.command,
                "changes applied"
                | "all changes applied"
                | "file updated"
                | "edit applied"
                | "file deleted" => self.edit,
                "no matches found" | "no matches" | "no results found" | "no matches anywhere"
                    if self.partial_search =>
                {
                    Some(
                        "The search did not establish repository-wide absence. Check its scope and skipped files.",
                    )
                }
                _ => None,
            };
            if problem.is_some() {
                return problem;
            }
        }
        None
    }
}

pub(super) fn receipt(index: usize, call_id: &str, result: &Value) -> String {
    use std::fmt::Write;
    let data = result.get("result").unwrap_or(result);
    let status = result["status"].as_str().unwrap_or("unverified");
    let mut text = format!(
        "#{index} {status} id={}",
        &call_id[..call_id.floor_char_boundary(64)]
    );
    if let Some(exit) = data["exit_code"].as_i64() {
        let _ = write!(text, " exit={exit}");
    }
    let failed = failed_items(data);
    if failed > 0 {
        let _ = write!(text, " failed_items={failed}");
    }
    if crate::tools::unverified_effect(data) {
        text.push_str(" verified=false");
    }
    if partial(data) {
        text.push_str(" partial");
    }
    if data["revision_changed"] == true {
        text.push_str(" changed");
    }
    if let Some(lines) = data["lines"].as_array()
        && let (Some(first), Some(last)) = (lines.first(), lines.last())
        && let (Some(a), Some(b)) = (first["number"].as_u64(), last["number"].as_u64())
    {
        let _ = write!(text, " lines={a}-{b}");
    }
    for (key, value) in [
        ("code", &result["code"]),
        ("rev", &data["revision"]),
        ("path", &data["path"]),
        ("output", &data["command_output_ref"]),
        ("message", &result["message"]),
    ] {
        if let Some(s) = value.as_str() {
            let _ = write!(text, " {key}={:?}", &s[..s.floor_char_boundary(160)]);
        }
    }
    if data["command_output_ref"].is_string() {
        let _ = write!(
            text,
            " stdout offset {} stderr offset {}",
            data["stdout_next_offset"], data["stderr_next_offset"]
        );
    }
    text
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn observe(ledger: &mut Ledger, name: &str, args: Value, result: Value) {
        ledger.observe(
            ledger.records.len(),
            "c",
            name,
            args.as_object().unwrap(),
            &result,
            false,
        );
    }

    #[test]
    fn desktop_recovery_limits_follow_the_window_and_leave_verification_available() {
        let mut ledger = Ledger::default();
        let make = |id, tool: &str, index| json!({"server":"open-computer-use","tool":tool,"arguments":{"app":"Editor","window_id":id,"element_index":index}});
        for i in 0..=MAX_RECOVERY_STEPS {
            observe(
                &mut ledger,
                "mcp_call",
                make(7, "set_value", i),
                json!({"status":"not_sent"}),
            );
        }
        let input = make(7, "press_key", 9);
        let input = input.as_object().unwrap();
        let scope = desktop_scope(input);
        let progress = &ledger.desktop[&scope];
        assert!(progress.blocked("press_key", input).is_some());
        assert!(progress.blocked("get_app_state", input).is_none());
        assert!(
            !ledger
                .desktop
                .contains_key(&desktop_scope(make(8, "set_value", 9).as_object().unwrap()))
        );
    }

    #[test]
    fn adding_launch_inspection_never_allows_duplicate_launch() {
        let mut input =
            json!({"server":"open-computer-use","tool":"open_app","arguments":{"app":"Editor"}});
        let key = |v: &Value| fingerprint("mcp_call", v.as_object().unwrap(), None);
        let launch = key(&input);
        input["arguments"]["observe"] = json!(true);
        assert_eq!(launch, key(&input));
    }

    #[test]
    fn checks_are_scoped_and_zero_tests_is_not_a_pass() {
        let mut l = Ledger::default();
        let tests = json!({"command":"cargo test"});
        let success = json!({"status":"success","result":{"exit_code":0}});
        observe(
            &mut l,
            "execute_command",
            tests.clone(),
            json!({"status":"success","result":{"exit_code":2}}),
        );
        observe(
            &mut l,
            "execute_command",
            json!({"command":"echo hello"}),
            success.clone(),
        );
        assert!(l.conflict("**All tests passed.**").is_some());
        for valid in [
            "Tests failed.",
            "> Tests passed.",
            "```text\nTests passed.\n```",
            "Not all tests passed.",
        ] {
            assert!(l.conflict(valid).is_none());
        }
        observe(
            &mut l,
            "execute_command",
            tests.clone(),
            json!({"status":"success","result":{"exit_code":0,"stdout":"running 0 tests\n"}}),
        );
        assert!(l.conflict("Tests passed.").is_some());
        observe(&mut l, "execute_command", tests, success);
        assert!(l.conflict("Tests passed.").is_none());
        observe(
            &mut l,
            "edit_file",
            json!({}),
            json!({"status":"applied","result":{"revision":"abc"}}),
        );
        assert!(l.conflict("Tests passed.").is_some());
    }

    #[test]
    fn mixed_batches_and_partial_search_cannot_support_global_claims() {
        let mut l = Ledger::default();
        observe(
            &mut l,
            "batch_file_ops",
            json!({}),
            json!({"status":"applied","result":{"results":[{"status":"applied"},{"status":"failed"}]}}),
        );
        assert_eq!(l.records[0].failed_items, 1);
        assert!(l.conflict("All changes applied.").is_some());
        observe(
            &mut l,
            "search",
            json!({}),
            json!({"status":"success","result":{"coverage_complete":false}}),
        );
        assert!(l.conflict("No matches found.").is_some());
        assert!(l.conflict("No matches in the scanned files.").is_none());
    }

    #[test]
    fn read_only_operations_are_repeatable_and_unknown_effects_survive_other_work() {
        let mut l = Ledger::default();
        let status = json!({"status":"outcome_unknown"});
        for (name, args) in [
            ("http_request", json!({"method":"GET"})),
            ("bg_process", json!({"action":"logs"})),
            ("read_file", json!({"path":"a"})),
            ("write_file", json!({"propose":true})),
        ] {
            observe(&mut l, name, args, status.clone());
        }
        assert!(l.replay.is_empty());
        observe(
            &mut l,
            "execute_command",
            json!({"command":"echo check"}),
            status,
        );
        l.advance();
        assert_eq!(l.replay.len(), 1);
        assert_eq!(l.records.len(), 5);
    }

    #[test]
    fn desktop_progress_bounds_recovery_but_allows_verified_repeat_clicks() {
        let mut p = DesktopProgress::default();
        let click = json!({"tool":"click","arguments":{"app":"Editor","element_index":"7"}});
        let click = click.as_object().unwrap();
        let read = json!({"tool":"get_app_state","arguments":{"app":"Editor"}});
        let read = read.as_object().unwrap();
        for _ in 0..3 {
            p.observe(read, &json!({"status":"success","result":{"controls":{}}}));
        }
        assert!(p.blocked("get_app_state", read).is_some());
        for i in 0..3 {
            assert!(p.blocked("click", click).is_none());
            p.observe(click, &json!({"status":"not_sent"}));
            p.observe(read, &json!({"status":"success","result":{"total":i}}));
        }
        assert!(p.blocked("click", click).is_some());
        assert!(p.blocked("press_key", click).is_none());
        for _ in 0..5 {
            p.observe(
                click,
                &json!({"status":"success","result":{"verified":true}}),
            );
            assert!(p.blocked("click", click).is_none());
        }
    }

    #[test]
    fn external_receipts_block_only_uncertain_mutations() {
        let mut l = Ledger::default();
        let unknown = json!({"status":"outcome_unknown"});
        for (tool, args) in [
            (
                "mcp_call",
                json!({"server":"open-computer-use","tool":"get_app_state"}),
            ),
            ("mcp_list_tools", json!({"server":"fixture"})),
            ("subagent", json!({"action":"wait"})),
            ("subagent", json!({"action":"status"})),
            ("browser_act", json!({"action":"wait_for"})),
        ] {
            observe(&mut l, tool, args, unknown.clone());
        }
        assert!(l.replay.is_empty());
        let launch = |app: &str| json!({"server":"open-computer-use","tool":"open_app","arguments":{"app":app}});
        observe(&mut l, "mcp_call", launch("Editor"), unknown.clone());
        observe(
            &mut l,
            "mcp_call",
            json!({"server":"other","tool":"get_app_state"}),
            unknown.clone(),
        );
        observe(&mut l, "subagent", json!({"action":"message"}), unknown);
        observe(
            &mut l,
            "mcp_call",
            json!({"server":"open-computer-use","tool":"type_text"}),
            json!({"status":"success","result":{"verified":false}}),
        );
        assert!(l.records.last().unwrap().partial);
        l.advance();
        assert_eq!(l.replay.len(), 4);
        assert!(l.replay.contains_key(&fingerprint(
            "mcp_call",
            launch("EDITOR").as_object().unwrap(),
            None
        )));
        assert!(l.guidance().unwrap().contains("Do not replay"));
    }

    #[test]
    fn http_header_forms_share_replay_identity_but_values_remain_significant() {
        let key = |headers: Value| {
            fingerprint(
                "http_request",
                json!({"method":"POST","url":"http://localhost","headers":headers})
                    .as_object()
                    .unwrap(),
                None,
            )
        };
        let object = key(json!({"X-Test":"One"}));
        assert_eq!(object, key(json!(r#"{"x-test":"One"}"#)));
        assert_ne!(object, key(json!({"x-test":"one"})));
    }

    #[test]
    fn expected_text_cannot_bypass_an_uncertain_insertion() {
        let input = json!({"server":"open-computer-use","tool":"type_text","arguments":{"element_index":"1","text":"abc"}});
        let key = |v: &Value| fingerprint("mcp_call", v.as_object().unwrap(), None);
        let mut with_expected = input.clone();
        with_expected["arguments"]["value"] = json!("012abc");
        with_expected["arguments"]["position"] = json!("caret");
        assert_eq!(key(&input), key(&with_expected));
        let mut other = input.clone();
        other["arguments"]["text"] = json!("different");
        assert_ne!(key(&input), key(&other));
    }

    #[test]
    fn older_structured_mcp_receipts_stay_uncertain_when_resumed() {
        let saved = json!({"status":"success","result":{"structuredContent":{"verified":false}}});
        assert!(receipt(0, "write", &saved).contains("verified=false"));
        let mut l = Ledger::default();
        l.observe(
            0,
            "write",
            "mcp_call",
            json!({"server":"fixture","tool":"post"})
                .as_object()
                .unwrap(),
            &saved,
            true,
        );
        l.advance();
        assert!(l.records[0].partial);
        assert!(l.replay.values().any(|state| *state == Effect::Uncertain));
    }

    #[test]
    fn resumed_launch_and_uncertain_desktop_effect_survive_discovery() {
        let mut history = Vec::new();
        for (tool, outcome) in [
            (
                "open_app",
                ToolOutcome::Success {
                    result: json!({"launch_requested":true}),
                },
            ),
            ("click", ToolOutcome::OutcomeUnknown),
            ("list_apps", ToolOutcome::Success { result: json!({}) }),
        ] {
            let mut message = Message::text(Role::Assistant, "");
            message.content = vec![Content::ToolCall(ToolCall {
                id: "same-id".into(),
                name: "mcp_call".into(),
                arguments:
                    json!({"server":"open-computer-use","tool":tool,"arguments":{"app":"Editor"}})
                        .to_string(),
            })];
            history.push(message);
            history.push(tool_message("same-id", &outcome));
        }
        let mut l = Ledger::default();
        l.restore(&history, 0);
        l.advance();
        assert_eq!(l.replay.len(), 2);
        assert!(
            l.replay
                .values()
                .any(|state| *state == Effect::LaunchRequested)
        );
        assert!(l.replay.values().any(|state| *state == Effect::Uncertain));
    }

    #[test]
    fn restore_links_batch_local_ids_and_skips_prior_tasks() {
        let mut l = Ledger::default();
        let mut history = Vec::new();
        for n in 0..3 {
            let mut m = Message::text(Role::Assistant, "");
            m.content = vec![Content::ToolCall(ToolCall {
                id: "id".into(),
                name: "edit_file".into(),
                arguments: json!({"path":n}).to_string(),
            })];
            history.push(m);
            history.push(tool_message(
                "id",
                &ToolOutcome::Applied {
                    result: json!({"path":"a","revision":n.to_string()}),
                },
            ));
        }
        l.restore(&history, 2);
        assert_eq!(l.records.len(), 2);
        assert_eq!(l.records[1].message_index, 5);
        assert_eq!(l.records[1].revision.as_deref(), Some("2"));
        assert_eq!(l.replay.len(), 2);
        l.advance();
        assert!(l.replay.is_empty());
    }

    #[test]
    fn paged_read_continuation_clears_partial_at_eof_but_rejects_gaps_and_revisions() {
        let mut l = Ledger::default();
        observe(
            &mut l,
            "read_file",
            json!({"path":"a.txt"}),
            json!({"status":"success","result":{
                "path":"a.txt","revision":"rev1","fully_read":false,"truncated":true,
                "next_line":3,"next_byte_offset":0,"lines":[{"number":1},{"number":2}]
            }}),
        );
        assert!(l.records[0].partial);
        observe(
            &mut l,
            "read_file",
            json!({"path":"a.txt","start_line":3}),
            json!({"status":"success","result":{
                "path":"a.txt","revision":"rev1","fully_read":false,"truncated":false,
                "next_line":null,"lines":[{"number":3},{"number":4}]
            }}),
        );
        assert!(!l.records[1].partial);

        observe(
            &mut l,
            "read_file",
            json!({"path":"long.txt","start_line":1,"byte_offset":0}),
            json!({"status":"success","result":{
                "path":"long.txt","revision":"revL","fully_read":false,"truncated":true,
                "next_line":1,"next_byte_offset":100,"lines":[{"number":1,"byte_offset":0}]
            }}),
        );
        assert!(l.records[2].partial);
        observe(
            &mut l,
            "read_file",
            json!({"path":"long.txt","start_line":1,"byte_offset":100}),
            json!({"status":"success","result":{
                "path":"long.txt","revision":"revL","fully_read":false,"truncated":false,
                "next_line":null,"lines":[{"number":1,"byte_offset":100}]
            }}),
        );
        assert!(!l.records[3].partial);

        observe(
            &mut l,
            "read_file",
            json!({"path":"gap.txt","start_line":1}),
            json!({"status":"success","result":{
                "path":"gap.txt","revision":"revG","fully_read":false,"truncated":true,
                "next_line":3,"lines":[{"number":1},{"number":2}]
            }}),
        );
        observe(
            &mut l,
            "read_file",
            json!({"path":"gap.txt","start_line":5}),
            json!({"status":"success","result":{
                "path":"gap.txt","revision":"revG","fully_read":false,"truncated":false,
                "next_line":null,"lines":[{"number":5}]
            }}),
        );
        assert!(l.records[5].partial);

        observe(
            &mut l,
            "read_file",
            json!({"path":"a.txt","start_line":3}),
            json!({"status":"success","result":{
                "path":"a.txt","revision":"rev2","fully_read":false,"truncated":false,
                "next_line":null,"lines":[{"number":3}]
            }}),
        );
        assert!(l.records[6].partial);

        observe(
            &mut l,
            "read_file",
            json!({"path":"tail.txt","start_line":2}),
            json!({"status":"success","result":{
                "path":"tail.txt","revision":"revT","fully_read":false,"truncated":false,
                "next_line":null,"lines":[{"number":2}]
            }}),
        );
        assert!(l.records[7].partial);

        observe(
            &mut l,
            "read_file",
            json!({"path":"clipped.txt","start_line":1}),
            json!({"status":"success","result":{
                "path":"clipped.txt","revision":"revC","fully_read":false,"truncated":false,
                "next_line":null,"lines":[{"number":1,"line_truncated":true,"remaining_chars":50}]
            }}),
        );
        assert!(l.records[8].partial);
    }
}

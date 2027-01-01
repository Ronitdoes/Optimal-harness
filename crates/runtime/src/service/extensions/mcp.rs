use super::*;
use reqwest::{
    Url,
    header::{HeaderMap, HeaderName, HeaderValue},
};
use serde::Deserialize;
use std::time::Duration;

const MAX_CONFIG_BYTES: usize = 128 * 1024;
const MAX_SERVERS: usize = 32;
const MAX_CATALOG_BYTES: usize = 64 * 1024;
const MAX_TOOL_BYTES: usize = 16 * 1024;
const MAX_PAGE_TOOLS: usize = 128;
const MAX_CURSOR_BYTES: usize = 2048;
const MAX_CACHED_SCHEMAS: usize = 64;
const MAX_DISCOVERY_HISTORY_MESSAGES: usize = 256;
const MAX_TIMEOUT_MS: u64 = 120_000;
const DEFAULT_TIMEOUT_MS: u64 = 30_000;

#[derive(Deserialize)]
struct Config {
    mcp: BTreeMap<String, Value>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Settings {
    #[serde(rename = "type")]
    kind: String,
    command: Option<Vec<String>>,
    url: Option<String>,
    #[serde(default)]
    environment: BTreeMap<String, String>,
    #[serde(default)]
    headers: BTreeMap<String, String>,
    enabled: Option<bool>,
    timeout: Option<u64>,
}

pub(super) fn computer_environment(environment: &mut BTreeMap<String, String>) {
    environment.insert(
        "OPEN_COMPUTER_USE_ALLOW_GLOBAL_POINTER_FALLBACKS".into(),
        "0".into(),
    );
    #[cfg(target_os = "linux")]
    for key in [
        "DISPLAY",
        "WAYLAND_DISPLAY",
        "XDG_RUNTIME_DIR",
        "DBUS_SESSION_BUS_ADDRESS",
        "XAUTHORITY",
        "AT_SPI_BUS_ADDRESS",
    ] {
        if let Ok(value) = std::env::var(key) {
            environment.entry(key.into()).or_insert(value);
        }
    }
}

#[derive(Clone)]
pub(super) enum Endpoint {
    Bundled {
        profile: std::path::PathBuf,
    },
    Local {
        command: Vec<String>,
        environment: BTreeMap<String, String>,
    },
    Remote {
        url: Url,
        headers: HeaderMap,
    },
}

pub(super) struct Server {
    pub endpoint: Endpoint,
    pub timeout: Duration,
}

impl Server {
    fn parse(id: &str, value: Value) -> Option<Self> {
        let settings: Settings = serde_json::from_value(value).ok()?;
        let timeout = settings.timeout.unwrap_or(DEFAULT_TIMEOUT_MS);
        if !(1..=MAX_TIMEOUT_MS).contains(&timeout) || settings.enabled == Some(false) {
            return None;
        }
        let endpoint = match settings.kind.as_str() {
            "local" if settings.url.is_none() && settings.headers.is_empty() => {
                let command = settings.command?;
                let program = Path::new(command.first()?);
                if (!program.is_absolute()
                    && (command[0].contains(['/', '\\', ':'])
                        || matches!(command[0].as_str(), "." | "..")))
                    || command[0].trim().is_empty()
                    || command.iter().any(|arg| arg.contains('\0'))
                    || settings
                        .environment
                        .iter()
                        .any(|(k, v)| k.is_empty() || k.contains(['=', '\0']) || v.contains('\0'))
                {
                    return None;
                }
                let mut environment = settings.environment;
                if id == COMPUTER_USE_SERVER {
                    computer_environment(&mut environment);
                }
                Endpoint::Local {
                    command,
                    environment,
                }
            }
            "remote"
                if id != COMPUTER_USE_SERVER
                    && settings.command.is_none()
                    && settings.environment.is_empty() =>
            {
                let url = Url::parse(&settings.url?).ok()?;
                if !url.username().is_empty()
                    || url.password().is_some()
                    || url.fragment().is_some()
                    || !(url.scheme() == "https"
                        || url.scheme() == "http"
                            && matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]")))
                {
                    return None;
                }
                let mut headers = HeaderMap::new();
                for (key, value) in settings.headers {
                    let key = HeaderName::from_bytes(key.as_bytes()).ok()?;
                    if matches!(
                        key.as_str(),
                        "host"
                            | "content-length"
                            | "transfer-encoding"
                            | "accept"
                            | "content-type"
                            | "mcp-session-id"
                            | "mcp-protocol-version"
                    ) {
                        return None;
                    }
                    let mut value = HeaderValue::from_str(&value).ok()?;
                    value.set_sensitive(true);
                    headers.insert(key, value);
                }
                Endpoint::Remote { url, headers }
            }
            _ => return None,
        };
        Some(Self {
            endpoint,
            timeout: Duration::from_millis(timeout),
        })
    }

    pub(super) fn label(&self) -> String {
        match &self.endpoint {
            Endpoint::Bundled { .. } => "Built into Optimal".into(),
            Endpoint::Local { command, .. } => format!("Local · {}", command[0]),
            Endpoint::Remote { url, .. } => {
                format!("Remote · {}", url.origin().ascii_serialization())
            }
        }
    }
}

fn tool_name(name: &str) -> bool {
    (1..=128).contains(&name.len()) && !name.chars().any(char::is_control)
}

impl Extensions {
    pub(super) fn bundled_computer(&self) -> bool {
        self.servers
            .get(COMPUTER_USE_SERVER)
            .is_some_and(|s| matches!(s.endpoint, Endpoint::Bundled { .. }))
    }

    fn catalog_hash(&self, id: &str) -> &str {
        if id == COMPUTER_USE_SERVER && self.bundled_computer() {
            &bundled::IDENTITY
        } else {
            self.config_digest.as_deref().unwrap_or_default()
        }
    }

    pub(super) fn discover_servers(&mut self, profile: &Path, builtin: bool, configured: bool) {
        let add_builtin = |index: &mut Self| {
            if builtin && bundled::AVAILABLE {
                index.servers.insert(
                    COMPUTER_USE_SERVER.into(),
                    Server {
                        endpoint: Endpoint::Bundled {
                            profile: profile.to_owned(),
                        },
                        timeout: Duration::from_millis(DEFAULT_TIMEOUT_MS),
                    },
                );
            }
        };
        if matches!(profile.join("mcp.json").try_exists(), Ok(false)) {
            add_builtin(self);
            return;
        }
        let Some((root, bytes, config)) =
            Workspace::open_for_extensions(profile)
                .ok()
                .and_then(|root| {
                    let bytes = root.extension_file("mcp.json", MAX_CONFIG_BYTES).ok()?;
                    let config = serde_json::from_slice::<Config>(&bytes).ok()?;
                    Some((root, bytes, config))
                })
        else {
            self.warnings
                .push("Cannot read mcp.json. Check the JSON, file size and mcp object.".into());
            return;
        };
        let overridden = config.mcp.contains_key(COMPUTER_USE_SERVER);
        if configured {
            for (name, value) in config.mcp {
                if value.get("enabled") == Some(&Value::Bool(false)) {
                    continue;
                }
                if self.servers.len() == MAX_SERVERS {
                    self.warnings.push(format!(
                        "Only the first {MAX_SERVERS} enabled servers are available."
                    ));
                    break;
                }
                if !identifier(&name) {
                    self.warnings.push("Invalid server id in mcp.json.".into());
                } else if let Some(server) = Server::parse(&name, value) {
                    self.servers.insert(name, server);
                } else {
                    self.warnings
                        .push(format!("Check the settings for {name} in mcp.json."));
                }
            }
        }
        if !overridden {
            add_builtin(self);
        }
        if !self.servers.is_empty() {
            self.profile = Some(Arc::new(root));
            self.config_digest = Some(digest(&bytes));
        }
    }

    pub(super) fn validate_mcp(
        &self,
        call: &ValidatedCall,
        history: &[Message],
    ) -> Result<(), ToolError> {
        let args = call.arguments();
        let server = args["server"].as_str().unwrap_or_default();
        if !self.servers.contains_key(server) {
            return Err(invalid("Select an enabled server from mcp_list_tools."));
        }
        if call.name() == LIST {
            if server == COMPUTER_USE_SERVER
                && self.bundled_computer()
                && args.contains_key("cursor")
            {
                return Err(invalid("Built-in Computer Use has one page of tools."));
            }
            if let Some(cursor) = args.get("cursor").and_then(Value::as_str)
                && !(1..=MAX_CURSOR_BYTES).contains(&cursor.len())
            {
                return Err(invalid("Invalid MCP cursor."));
            }
            return Ok(());
        }
        let name = args["tool"]
            .as_str()
            .filter(|name| tool_name(name))
            .ok_or_else(|| invalid("Invalid MCP tool name."))?;
        let schema = self
            .selected_computer_tools
            .as_ref()
            .filter(|_| server == COMPUTER_USE_SERVER && self.bundled_computer())
            .and_then(|tools| {
                tools
                    .as_array()?
                    .iter()
                    .find(|t| t["name"] == name)?
                    .get("inputSchema")
            })
            .or_else(|| listed_schema(history, server, name, self.catalog_hash(server)))
            .ok_or(ToolError::PreconditionFailed(
                if server == COMPUTER_USE_SERVER && self.bundled_computer() {
                    "Load the computer-use skill alone once, then use its included tools."
                } else {
                    "Call mcp_list_tools first, then use a tool from the returned page."
                },
            ))?;
        let key = digest(schema.to_string().as_bytes());
        let validator = {
            let mut cache = self.schemas.lock().expect("MCP schema cache");
            if let Some(validator) = cache.get(&key) {
                validator.clone()
            } else {
                let validator = Arc::new(jsonschema::validator_for(schema).map_err(|_| {
                    invalid("The MCP server returned an unsupported input schema.")
                })?);
                if cache.len() == MAX_CACHED_SCHEMAS {
                    cache.pop_first();
                }
                cache.insert(key, validator.clone());
                validator
            }
        };
        if !validator.is_valid(&args["arguments"]) {
            if call.is_computer_use() && self.bundled_computer() && name == "get_app_state" {
                return Err(invalid(
                    "get_app_state requires app as a string and include_screenshot as a boolean. Optional fields are window_id (positive integer), title, query and wait_for (strings), and full (boolean). Combine literal search terms in one query string with |.",
                ));
            }
            return Err(invalid(
                "MCP arguments do not match the listed inputSchema. Check the required properties and types.",
            ));
        }
        if call.is_computer_use() {
            self.computer
                .validate(call, history, self.bundled_computer())?;
        }
        Ok(())
    }

    pub(super) async fn execute_mcp(
        &self,
        call: &ValidatedCall,
        cancel: &CancellationToken,
    ) -> ToolOutcome {
        let args = call.arguments();
        let id = args["server"].as_str().unwrap_or_default();
        let Some(server) = self.servers.get(id) else {
            return ToolOutcome::Denied;
        };
        let tracker = self.tracker.as_ref();
        if tracker.is_none() && !matches!(server.endpoint, Endpoint::Bundled { .. }) {
            return ToolOutcome::Denied;
        }
        let unchanged = if let Some(root) = self.profile.clone() {
            let current = tokio::task::spawn_blocking(move || {
                root.extension_file("mcp.json", MAX_CONFIG_BYTES)
                    .ok()
                    .map(|bytes| digest(&bytes))
            })
            .await
            .unwrap_or_default();
            current.is_some() && current == self.config_digest
        } else if let Endpoint::Bundled { profile } = &server.endpoint {
            matches!(
                tokio::fs::try_exists(profile.join("mcp.json")).await,
                Ok(false)
            )
        } else {
            false
        };
        if !unchanged {
            self.computer.close().await;
            return failed(
                ToolFailureCode::RevisionMismatch,
                "MCP settings changed or became unreadable. Start a new task to refresh the server list.",
            );
        }
        if cancel.is_cancelled() {
            return ToolOutcome::Interrupted { result: None };
        }
        let listing = call.name() == LIST;
        let (method, params) = if listing {
            let mut params = json!({});
            if let Some(cursor) = args.get("cursor") {
                params["cursor"] = cursor.clone();
            }
            ("tools/list", params)
        } else {
            (
                "tools/call",
                json!({"name":args["tool"],"arguments":args["arguments"]}),
            )
        };
        if call.is_computer_use() && !listing {
            return self
                .computer
                .execute(server, tracker, call, params, cancel)
                .await;
        }
        if listing && matches!(server.endpoint, Endpoint::Bundled { .. }) {
            return bundled_catalog();
        }
        if !self.computer.close().await {
            return transport::cleanup_error();
        }
        let result = match transport::request(
            server,
            tracker,
            method,
            params,
            cancel,
            transport::Exchange::Once,
        )
        .await
        {
            Ok(result) => result,
            Err(outcome) => return outcome,
        };
        if listing {
            return catalog(
                id,
                self.catalog_hash(id),
                result,
                args.contains_key("cursor"),
            );
        }
        dispatched_result(result)
    }
}

fn listed_schema<'a>(
    history: &'a [Message],
    server: &str,
    name: &str,
    hash: &str,
) -> Option<&'a Value> {
    let recent = &history[history.len().saturating_sub(MAX_DISCOVERY_HISTORY_MESSAGES)..];
    for (i, message) in recent.iter().enumerate().rev() {
        let [Content::ToolResult { call_id, result }] = message.content.as_slice() else {
            continue;
        };
        let page = &result["result"];
        if result["status"] != "success" || page["server"] != server || page["catalog"] != hash {
            continue;
        }
        if recent[..i]
            .iter()
            .rev()
            .find(|m| m.role == optimal_core::model::Role::Assistant)
            .is_some_and(|m| {
                m.content.iter().any(
                    |c| matches!(c, Content::ToolCall(c) if c.id == *call_id && (c.name == LIST
                        || (c.name == SKILL && server == COMPUTER_USE_SERVER && hash == *bundled::IDENTITY && page["id"] == "computer-use"))),
                )
            })
        {
            if let Some(tool) = page["tools"].as_array()?.iter().find(|t| t["name"] == name) {
                return tool.get("inputSchema");
            }
            if page["continuation"] != true {
                break;
            }
        }
    }
    None
}

pub(super) fn bundled_catalog() -> ToolOutcome {
    static PAGE: std::sync::LazyLock<ToolOutcome> = std::sync::LazyLock::new(|| {
        catalog(
            COMPUTER_USE_SERVER,
            &bundled::IDENTITY,
            computer_use::driver::catalog(),
            false,
        )
    });
    PAGE.clone()
}

fn catalog(id: &str, hash: &str, result: Value, continuation: bool) -> ToolOutcome {
    let Some(tools) = result["tools"].as_array() else {
        return failed(
            ToolFailureCode::InvalidArgument,
            "Invalid tools/list response.",
        );
    };
    let mut page = BTreeMap::new();
    let mut skipped = 0;
    let mut size = 0;
    if id == COMPUTER_USE_SERVER && !continuation {
        let entry = computer_use::open_app_definition(hash == *bundled::IDENTITY);
        size = entry.to_string().len();
        page.insert(computer_use::OPEN_APP, entry);
    }
    for tool in tools {
        let Some(name) = tool["name"].as_str().filter(|n| tool_name(n)) else {
            skipped += 1;
            continue;
        };
        if id == COMPUTER_USE_SERVER && name == computer_use::OPEN_APP {
            skipped += 1;
            continue;
        }
        let schema = &tool["inputSchema"];
        let entry = json!({"name":name, "description":tool["description"].as_str().unwrap_or_default(), "inputSchema":schema});
        let bytes = entry.to_string().len();
        if schema["type"] != "object"
            || bytes > MAX_TOOL_BYTES
            || page.len() >= MAX_PAGE_TOOLS
            || size + bytes > MAX_CATALOG_BYTES
        {
            skipped += 1;
            continue;
        }
        size += bytes;
        if page.insert(name, entry).is_some() {
            return failed(ToolFailureCode::InvalidArgument, "Duplicate MCP tool name.");
        }
    }
    let cursor = result["nextCursor"]
        .as_str()
        .filter(|s| (1..=MAX_CURSOR_BYTES).contains(&s.len()));
    ToolOutcome::Success {
        result: json!({"server":id,"catalog":hash,"continuation":continuation,"tools":page.into_values().collect::<Vec<_>>(),"nextCursor":cursor,"skipped":skipped}),
    }
}

pub(super) fn dispatched_result(result: Value) -> ToolOutcome {
    if result["isError"] == true {
        return ToolOutcome::OutcomeUnknown;
    }
    let unverified = optimal_core::tools::unverified_effect(&result);
    let mut outcome = call_result(result);
    if unverified && let ToolOutcome::Success { result } = &mut outcome {
        result["verified"] = json!(false);
    }
    outcome
}

pub(super) fn call_result(result: Value) -> ToolOutcome {
    if result
        .get("isError")
        .is_some_and(|value| !value.is_boolean())
    {
        return ToolOutcome::OutcomeUnknown;
    }
    let Some(content) = result["content"].as_array() else {
        return ToolOutcome::OutcomeUnknown;
    };
    let mut text = String::new();
    let mut omitted = 0;
    for block in content {
        if !block["type"].is_string() || (block["type"] == "text" && !block["text"].is_string()) {
            return ToolOutcome::OutcomeUnknown;
        }
        if block["type"] == "text"
            && let Some(value) = block["text"].as_str()
        {
            if !text.is_empty() {
                text.push('\n');
            }
            text.push_str(value);
        } else {
            omitted += 1;
        }
    }
    let truncated = text.len() > MAX_CATALOG_BYTES;
    text.truncate(text.floor_char_boundary(MAX_CATALOG_BYTES));
    if result["isError"] == true {
        if text.is_empty() {
            text = "MCP tool reported an error.".into();
        }
        if truncated {
            text.push_str("… [truncated]");
        }
        return ToolOutcome::Failed {
            message: text,
            code: None,
        };
    }
    let mut output = json!({"text":text,"truncated":truncated,"omitted_blocks":omitted});
    if let Some(data) = result.get("structuredContent") {
        if data.to_string().len() <= MAX_CATALOG_BYTES {
            output["structuredContent"] = data.clone();
        } else {
            output["structured_omitted"] = true.into();
        }
    }
    ToolOutcome::Success { result: output }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_unverified_receipts_survive_mcp_size_limits() {
        assert!(
            matches!(dispatched_result(json!({"content":[],"verified":false})),
            ToolOutcome::Success{result} if result["verified"]==false)
        );
        for details in [
            json!({"verified":false}),
            json!({"effect":"unverifiable"}),
            json!({"effect":"partial","large":"x".repeat(MAX_CATALOG_BYTES)}),
        ] {
            let ToolOutcome::Success { result } =
                dispatched_result(json!({"content":[],"structuredContent":details}))
            else {
                panic!("missing receipt")
            };
            assert_eq!(result["verified"], false);
        }
        assert!(
            matches!(dispatched_result(json!({"content":[],"structuredContent":{"verified":true}})),ToolOutcome::Success{result} if result["verified"]!=false)
        );
    }

    #[test]
    fn only_computer_use_reserves_the_host_app_launcher() {
        let response = json!({"tools":[{"name":"open_app","inputSchema":{"type":"object","properties":{"command":{"type":"string"}}}}]});
        for id in [COMPUTER_USE_SERVER, "custom"] {
            let ToolOutcome::Success { result } = catalog(id, "test", response.clone(), false)
            else {
                panic!("catalog failed")
            };
            let tools = result["tools"].as_array().unwrap();
            assert_eq!(tools.len(), 1);
            if id == COMPUTER_USE_SERVER {
                assert_eq!(tools[0], computer_use::open_app_definition(false));
                assert_eq!(result["skipped"], 1);
            } else {
                assert_eq!(tools[0]["inputSchema"], response["tools"][0]["inputSchema"]);
                assert_eq!(result["skipped"], 0);
            }
        }
    }

    #[test]
    fn incomplete_receipts_are_never_successful_and_large_results_are_marked() {
        for result in [
            json!({}),
            json!({"content":[{"type":"text"}]}),
            json!({"content":[],"isError":"false"}),
        ] {
            assert_eq!(call_result(result), ToolOutcome::OutcomeUnknown);
        }
        assert!(matches!(
            call_result(json!({"content":[{"type":"text","text":"failure"}],"isError":true})),
            ToolOutcome::Failed { .. }
        ));
        for (bytes, truncated) in [(MAX_CATALOG_BYTES, false), (MAX_CATALOG_BYTES + 1, true)] {
            let result = call_result(
                json!({"content":[{"type":"text","text":"x".repeat(bytes)},{"type":"image","data":"fixture"}]}),
            );
            let ToolOutcome::Success { result } = result else {
                panic!("valid tool output")
            };
            assert_eq!(result["truncated"], truncated);
            assert_eq!(result["omitted_blocks"], 1);
            assert_eq!(result["text"].as_str().unwrap().len(), MAX_CATALOG_BYTES);
        }
    }
}

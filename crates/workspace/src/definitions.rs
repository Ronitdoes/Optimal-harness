use optimal_core::tools::{Field, FieldType, ToolDefinition};

pub(super) fn definitions() -> Vec<ToolDefinition> {
    static DEFINITIONS: optimal_core::cache::Cache<(), Vec<ToolDefinition>> =
        optimal_core::cache::Cache::new(10);
    DEFINITIONS
        .get(&())
        .unwrap_or_else(|| DEFINITIONS.insert((), build_definitions(), 512 * 1024))
        .as_ref()
        .clone()
}

fn build_definitions() -> Vec<ToolDefinition> {
    use FieldType::{
        Boolean, Enum, Integer, ObjectArray, String as Text, StringArray, StringOrObject,
    };
    type Fields = &'static [(&'static str, FieldType, bool)];
    const EDIT_FIELDS: Fields = &[
        ("path", Text, true),
        ("revision", Text, true),
        ("old_text", Text, true),
        ("new_text", Text, true),
    ];
    use optimal_core::tools::SHELL_MODES;
    const BATCH_OP_FIELDS: &[(&str, FieldType, bool)] = &[
        ("action", Enum(&["write", "edit", "delete"]), true),
        ("path", Text, true),
        ("revision", Text, false),
        ("content", Text, false),
        ("old_text", Text, false),
        ("new_text", Text, false),
    ];
    const BG_ACTIONS: &[&str] = &["start", "list", "logs", "write", "stop", "port_owner"];
    const WAIT_KINDS: &[&str] = &["port", "http", "sleep", "process_exit", "log_match"];
    const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];
    const STREAMS: &[&str] = &["stdout", "stderr"];
    const LOG_STREAMS: &[&str] = &["stdout", "stderr", "combined"];
    const DIFF_SCOPES: &[&str] = &["all", "staged", "unstaged"];
    const SEARCH_MODES: &[&str] = &["content", "filename"];

    let scope = if cfg!(unix) {
        "on a local filesystem using an absolute or project-relative path"
    } else {
        "on a fixed local NTFS drive with a revision for edits"
    };
    let read_help = format!(
        "Read up to 2000 lines of a UTF-8 file {scope}. Defaults: max_line_chars 2000 (64–65536), 65536-byte page budget. start_line is 1-based; byte_offset is a 0-based UTF-8 offset within start_line (after any BOM on line 1). Continue with next_line and next_byte_offset; reached_eof marks EOF and truncation_reason gives line_limit, line_width, or byte_budget."
    );
    let definitions: Vec<(&str, &str, Fields)> = vec![
        (
            "read_file",
            read_help.as_str(),
            &[
                ("path", Text, true),
                ("start_line", Integer, false),
                ("max_lines", Integer, false),
                ("byte_offset", Integer, false),
                ("max_line_chars", Integer, false),
            ],
        ),
        (
            "list_files",
            if cfg!(unix) {
                "List a local directory (. for root). Set offset to continue a truncated listing (check next_offset and total_entries). Set include_revisions for file revisions. Skipped search entries set excluded_from_default_search."
            } else {
                "List a directory on a fixed NTFS drive (. for root). Set offset to continue a truncated listing (check next_offset and total_entries). Set include_revisions for file revisions. Skipped search entries set excluded_from_default_search."
            },
            &[
                ("path", Text, false),
                ("include_revisions", Boolean, false),
                ("offset", Integer, false),
            ],
        ),
        (
            "search",
            r"Regex search in content (default) or filename mode (path defaults to ., case-sensitive by default). Skips build dirs, nested Git repos, and lockfiles unless include_excluded or include_lockfiles is true. Strips leading UTF-8 BOM. Returns matches (max_matches: 1–1000, default 100); set include_hits for structured hits.",
            &[
                ("path", Text, false),
                ("pattern", Text, true),
                ("mode", Enum(SEARCH_MODES), false),
                ("max_matches", Integer, false),
                ("include_excluded", Boolean, false),
                ("include_lockfiles", Boolean, false),
                ("case_sensitive", Boolean, false),
                ("include_hits", Boolean, false),
            ],
        ),
        (
            "write_file",
            "Create a UTF-8 file or replace one with revision (returns new revision). With revision, propose: true previews without writing. restore_deleted: true restores the latest deletion in this run (omit content/revision/propose).",
            &[
                ("path", Text, true),
                ("content", Text, false),
                ("revision", Text, false),
                ("restore_deleted", Boolean, false),
                ("propose", Boolean, false),
            ],
        ),
        (
            "propose_edit",
            "Propose a diff using a revision from read_file without changing the file; apply with edit_file. Use edit_file directly when no separate review diff is needed.",
            EDIT_FIELDS,
        ),
        (
            "edit_file",
            "Apply a targeted edit to a UTF-8 file directly in one call using its revision (returns new revision). Use propose_edit first only when a review diff is needed before applying.",
            EDIT_FIELDS,
        ),
        (
            "delete_file",
            "Delete one UTF-8 or binary file using its revision from read_file or list_files(include_revisions: true). Deletion runs directly in one call; omit preview unless you need a dry run that reports bytes and SHA-256 without deleting. Binary deletions set binary: true.",
            &[
                ("path", Text, true),
                ("revision", Text, true),
                ("preview", Boolean, false),
            ],
        ),
        (
            "delete_directory",
            "Delete one empty local directory (rejects non-empty dirs, roots, and reparse points).",
            &[("path", Text, true)],
        ),
        (
            "batch_file_ops",
            "Apply 1–64 revision-checked write/edit/delete ops under one approval. Validation errors reject the whole batch before dispatch; stale revisions fail only that item (status: 'partial').",
            &[("operations", ObjectArray(BATCH_OP_FIELDS), true)],
        ),
        (
            "execute_command",
            "Run a live Windows command: cmd (default), powershell, pwsh, or argv (program + args only; do not pass command). powershell/pwsh decode CLIXML stderr unless raw_stderr: true. Use powershell/argv or unicode_output: true for non-ASCII. timeout_seconds: 1–600 (default 240). path defaults to workspace. Check result.succeeded or result.exit_code (non-zero exits still return status: success).",
            &[
                ("command", Text, false),
                ("path", Text, false),
                ("shell", Enum(SHELL_MODES), false),
                ("program", Text, false),
                ("args", StringArray, false),
                #[cfg(not(unix))]
                ("unicode_output", Boolean, false),
                ("raw_stderr", Boolean, false),
                ("timeout_seconds", Integer, false),
            ],
        ),
        (
            "git_status",
            "Show staged, unstaged, and untracked changes for either directory path or single file (not both). Returns porcelain and path_base; set include_changes: true for structured changes.",
            &[
                ("path", Text, false),
                ("file", Text, false),
                ("include_changes", Boolean, false),
            ],
        ),
        (
            "git_diff",
            "Show git diff and status for either directory path or single file (not both; use file, not path, for a file). Supports include_changes, stat (line counts), scope (all/staged/unstaged), and range (Windows ref or A..B).",
            &[
                ("path", Text, false),
                ("file", Text, false),
                ("include_changes", Boolean, false),
                ("stat", Boolean, false),
                ("scope", Enum(DIFF_SCOPES), false),
                ("range", Text, false),
            ],
        ),
        (
            "read_command_output",
            "Page (max_bytes: 4–16384) or regex-filter stdout/stderr from the 16 most recent truncated commands via command_output_ref.",
            &[
                ("output_ref", Text, true),
                ("stream", Enum(STREAMS), true),
                ("offset", Integer, false),
                ("max_bytes", Integer, false),
                ("pattern", Text, false),
            ],
        ),
        (
            "bg_process",
            "Manage persistent background processes/ConPTYs: start (cmd/powershell/pwsh/argv, path?, pty?), list, logs (session_id; defaults to tail unless offset is set), write (session_id, input, append_newline?; false flushes without newline), stop (session_id), port_owner (port). pty: true runs PowerShell interactively; non-PTY PowerShell stderr decodes CLIXML. Prefer wait_for with process_exit, log_match, port, or http instead of sleep polling.",
            &[
                ("action", Enum(BG_ACTIONS), true),
                ("session_id", Text, false),
                ("command", Text, false),
                ("path", Text, false),
                ("shell", Enum(SHELL_MODES), false),
                ("program", Text, false),
                ("args", StringArray, false),
                ("pty", Boolean, false),
                ("unicode_output", Boolean, false),
                ("stream", Enum(STREAMS), false),
                ("offset", Integer, false),
                ("max_bytes", Integer, false),
                ("pattern", Text, false),
                ("input", Text, false),
                ("append_newline", Boolean, false),
                ("port", Integer, false),
            ],
        ),
        (
            "wait_for",
            "Wait for port, http (url, expected_status?), process_exit (session_id), log_match (session_id, pattern, stream?), or sleep (duration_ms: 1–30000). timeout_ms: 100–600000 (default 30000); poll_interval_ms: 50–5000 (default 200). Never use sleep to wait for subagents or background processes; use subagent(action=wait) or end your turn for subagents, and process_exit/log_match/port/http for processes.",
            &[
                ("kind", Enum(WAIT_KINDS), true),
                ("host", Text, false),
                ("port", Integer, false),
                ("url", Text, false),
                ("expected_status", Integer, false),
                ("duration_ms", Integer, false),
                ("timeout_ms", Integer, false),
                ("poll_interval_ms", Integer, false),
                ("session_id", Text, false),
                ("pattern", Text, false),
                ("stream", Enum(LOG_STREAMS), false),
            ],
        ),
        (
            "http_request",
            "Send an HTTP/HTTPS request directly without shell quoting issues. Supports method, url, headers (JSON object or JSON object string with string values), either inline body or body_file (workspace-relative or absolute path, not both), timeout_seconds (1–120, default 30), and max_bytes (64–262144, default 49152).",
            &[
                ("method", Enum(HTTP_METHODS), false),
                ("url", Text, true),
                ("headers", StringOrObject, false),
                ("body", Text, false),
                ("body_file", Text, false),
                ("timeout_seconds", Integer, false),
                ("max_bytes", Integer, false),
            ],
        ),
    ];

    definitions
        .into_iter()
        .map(|(name, description, fields)| ToolDefinition {
            name: name.into(),
            description: match name {
                "bg_process" if cfg!(unix) => "Manage session background processes. Use start (sh command or argv program/args, optional path and pty), list, logs, write, stop, or port_owner. Use session_id for logs, write and stop. Action-specific fields are required as listed in the action name: logs requires session_id, write requires session_id and input, stop requires session_id, and port_owner requires port. Prefer wait_for with process_exit, log_match, port, or http instead of sleep polling.".into(),
                "execute_command" if cfg!(unix) => "Run one approved foreground command as the current user. Use command for /bin/sh (sh), or program with literal args (argv; do not pass command). Supplying program without command or shell infers argv. Set path to an absolute or project-relative directory and timeout_seconds to 1–600 (default 60). Commands can access files outside the project. Changes are live and cannot be undone by Optimal. Do not start background jobs. Check result.succeeded or result.exit_code (non-zero exits still return status: success). For concurrent diagnostics use pwd or absolute system commands such as /bin/ls -la and /usr/bin/uname -a.".into(),
                "delete_file" if cfg!(unix) => "Delete one local file (UTF-8 or binary) using the revision from read_file or list_files(include_revisions: true). Deletion executes directly in one call; omit preview unless you need a dry run that inspects size and SHA-256 first. Text deletions include content; binary deletions set binary: true and omit content. A successful deletion retains a private recovery record.".into(),
                "write_file" if cfg!(unix) => "Create a UTF-8 file in an existing local directory or replace one using its revision. content is required unless restore_deleted is true. Set propose to true with a revision for a preview. Use restore_deleted alone with the path to restore a deletion in this run.".into(),
                _ => description.into(),
            },
            fields: fields
                .iter()
                .map(|&(name, kind, required)| (name.into(), Field { kind, required }))
                .collect(),
        })
        .collect()
}

#[cfg(any(unix, feature = "service"))]
pub(super) fn enabled(write: bool, shell: bool) -> Vec<ToolDefinition> {
    let mut tools = definitions();
    tools.retain(|tool| match tool.name.as_str() {
        "read_file" | "list_files" | "search" | "git_status" | "git_diff" => true,
        "write_file" | "propose_edit" | "edit_file" | "delete_file" | "delete_directory"
        | "batch_file_ops" => write,
        "execute_command" | "bg_process" | "wait_for" | "http_request" => shell,
        "read_command_output" => shell,
        _ => false,
    });
    tools
}

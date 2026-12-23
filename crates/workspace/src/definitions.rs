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
    use FieldType::{Boolean, Enum, Integer, ObjectArray, String as Text, StringArray};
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
    const WAIT_KINDS: &[&str] = &["port", "http", "sleep"];
    const HTTP_METHODS: &[&str] = &["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"];

    let scope = if cfg!(unix) {
        "on a local filesystem using an absolute or project-relative path"
    } else {
        "on a fixed local NTFS drive with a revision for edits"
    };
    let read_help = format!(
        "Read up to 2000 lines (max_lines: 1–2000) of a UTF-8 file {scope}. Serialized line entries have a 65536-byte budget per page, including JSON escaping and line metadata. By default a read returns a full page. start_line is one-based. byte_offset is a zero-based UTF-8 character boundary on that line after any BOM. fully_read covers this response only. If revision_changed is true, discard earlier pages. Continue with next_line and set byte_offset to next_byte_offset when present, or omit byte_offset for a new line."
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
            ],
        ),
        (
            "list_files",
            if cfg!(unix) {
                "List a local directory using an absolute or project-relative path. Use . for the project root. Set include_revisions for file revisions."
            } else {
                "List a directory on a fixed local NTFS drive. Paths can be absolute or relative to the workspace. Set include_revisions for file revisions."
            },
            &[("path", Text, false), ("include_revisions", Boolean, false)],
        ),
        (
            "search",
            r"Search with a regular expression in content or filename mode (case-sensitive by default; use (?i) or case_sensitive: false for case-insensitive matching). Filename mode matches local file paths. Use \.md$ for Markdown files. By default search skips target, node_modules, .next, .venv, __pycache__, nested Git checkouts, and lockfiles; set include_excluded: true or include_lockfiles: true to inspect them. When coverage_complete is false, check exclusions and limits before inferring absence. Results default to 100 matches (max 1000 via max_matches).",
            &[
                ("path", Text, false),
                ("pattern", Text, true),
                ("mode", Text, false),
                ("max_matches", Integer, false),
                ("include_excluded", Boolean, false),
                ("include_lockfiles", Boolean, false),
                ("case_sensitive", Boolean, false),
            ],
        ),
        (
            "write_file",
            "Create a new UTF-8 file or rewrite an existing file directly with a revision from read_file (returns the updated revision). With a revision, set propose to true to return an unapplied replacement patch. To restore the last deletion in this run, supply the same path and restore_deleted: true instead of content or revision (returns the recreated file's new revision).",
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
            "Use a revision from read_file to propose a precise edit. Review the diff, then use edit_file to apply it.",
            EDIT_FIELDS,
        ),
        (
            "edit_file",
            "Apply a precise edit directly to an existing UTF-8 file using a revision from read_file (returns the updated revision). If the file is in use or needs recovery, stop instead of deleting and recreating it.",
            EDIT_FIELDS,
        ),
        (
            "delete_file",
            "Delete one UTF-8 file with the revision from read_file. Set preview to true to inspect size and SHA-256 before deletion. The result includes the deleted text and may report pending_handles when a compatible reader is still open.",
            &[
                ("path", Text, true),
                ("revision", Text, true),
                ("preview", Boolean, false),
            ],
        ),
        (
            "delete_directory",
            "Delete one empty local directory. Requires write permission and follows the write approval rules. Non-empty directories are rejected.",
            &[("path", Text, true)],
        ),
        (
            "batch_file_ops",
            "Apply 1–64 revision-checked file operations (write, edit, delete) in one call under a single approval, returning per-file results and updated revisions.",
            &[("operations", ObjectArray(BATCH_OP_FIELDS), true)],
        ),
        (
            "execute_command",
            "Run a live Windows command with the curated environment. Use command with cmd (default), powershell (Windows PowerShell) or pwsh (PowerShell 7 if installed). For other direct executables use shell=argv with program and args only (do not use argv with program=cmd and /c; use shell=cmd for cmd command strings). Use shell=powershell or shell=argv for non-ASCII literals (cmd may mangle non-ASCII text via Windows code-page conversion). Set timeout_seconds to 1–600 (default 240). The working directory defaults to the workspace and accepts absolute and parent-relative paths. Changes affect real files immediately. For concurrent diagnostics use simple cmd built-ins (ver, dir /b) or shell=powershell directly (Get-Location, Get-ChildItem -Name, [Environment]::OSVersion.VersionString). Run external programs separately.",
            &[
                ("command", Text, false),
                ("path", Text, false),
                ("shell", Enum(SHELL_MODES), false),
                ("program", Text, false),
                ("args", StringArray, false),
                #[cfg(not(unix))]
                ("unicode_output", Boolean, false),
                ("timeout_seconds", Integer, false),
            ],
        ),
        (
            "git_status",
            "Show staged, unstaged and untracked file changes. Use path for a local directory or file for one exact local file. Use list_files to find empty directories.",
            &[("path", Text, false), ("file", Text, false)],
        ),
        (
            "git_diff",
            "Show staged and unstaged patches and untracked status. Use path for a local directory or file for one exact local file. If a directory result reaches the capture limit, request the relevant file directly.",
            &[("path", Text, false), ("file", Text, false)],
        ),
        (
            "read_command_output",
            "Read or regex-search stdout or stderr from one of the 16 most recent commands in the current run. Use command_output_ref as output_ref. Page up to 16384 bytes per call or pass pattern to filter matching lines.",
            &[
                ("output_ref", Text, true),
                ("stream", Text, true),
                ("offset", Integer, false),
                ("max_bytes", Integer, false),
                ("pattern", Text, false),
            ],
        ),
        (
            "bg_process",
            "Manage persistent session-scoped background processes and ConPTY terminals that survive across tool calls and turns until stopped or session shutdown. Shell modes are cmd, powershell, pwsh (if installed), or argv. Actions: 'start' (command/shell/program/args, path?, pty?), 'list', 'logs' (session_id, stream?, offset?, max_bytes?, pattern?), 'write' (session_id, input, append_newline?), 'stop' (session_id), 'port_owner' (port).",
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
                ("stream", Text, false),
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
            "Wait cleanly without shell polling loops. kind='port' waits for a TCP port (host?, port 1–65535), kind='http' waits for an HTTP status (url, expected_status 100–599), kind='sleep' waits duration_ms (1–30000). Bounds: timeout_ms 100–120000 (default 30000), poll_interval_ms 50–5000 (default 200). Optional session_id exits early with logs if that background process dies.",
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
            ],
        ),
        (
            "http_request",
            "Send an HTTP/HTTPS request directly without shell quoting issues. Supports method, url, headers (JSON object string), either inline body or local body_file (not both), timeout_seconds (1–120, default 30), and max_bytes (64–262144, default 49152).",
            &[
                ("method", Enum(HTTP_METHODS), false),
                ("url", Text, true),
                ("headers", Text, false),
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
                "bg_process" if cfg!(unix) => "Manage session background processes. Use start (sh command or argv program/args, optional path and pty), list, logs, write, stop, or port_owner. Use session_id for logs, write and stop.".into(),
                "execute_command" if cfg!(unix) => "Run one approved foreground command as the current user. Use command for /bin/sh (sh), or program with literal args (argv). Set path to an absolute or project-relative directory and timeout_seconds to 1–600 (default 60). Commands can access files outside the project. Changes are live and cannot be undone by Optimal. Do not start background jobs. For concurrent diagnostics use pwd or absolute system commands such as /bin/ls -la and /usr/bin/uname -a.".into(),
                "delete_file" if cfg!(unix) => "Delete one UTF-8 local file using its current revision. Set preview to true to check the diff, size and SHA-256 first. A successful deletion retains a private recovery record.".into(),
                "write_file" if cfg!(unix) => "Create a UTF-8 file in an existing local directory or replace one using its revision. Set propose to true with a revision for a preview. Use restore_deleted alone with the path to restore a deletion in this run.".into(),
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

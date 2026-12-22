# Harness QA findings

End-to-end testing of the Optimal agent harness and workspace tools on Windows 11 x64. Findings were first collected against commit `9af2efe` on 2026-12-21 and re-checked after commit `2520e16` ("resolve QA findings, bound tool-rejection loops, and polish Context UI"), which addressed most of them.

For current behavior see [architecture](architecture.md) and [workspace tools](phase-2.md). The results below are historical Windows observations through 0.1.11.

## Status of reported problems

| # | Problem | Status | Current evidence |
| --- | --- | --- | --- |
| 1 | `execute_command` rejected `timeout_seconds` > 600 with a vague error; Windows description omitted the range/default | **Fixed** | Live probe with 601 returns `invalid_timeout`: "timeout_seconds must be an integer between 1 and 600."; `InvalidTimeout` is used on Windows and Unix; description documents `1–600 (default 240)`. |
| 2 | `wait_for` reported a cleanly exited background session as a failure with misleading wording | **Fixed** | `wait.rs` returns a structured success `{kind, session_id, exited: true, exit_code, logs, waited/ready}`; live wait returned success with `exit_code: 0`. |
| 3 | Unknown background session reported "Workspace path was not found." | **Fixed** | Live `logs` for `proc-missing` returns `Background session 'proc-missing' was not found.` (`not_found`); `SessionNotFound` exists on Windows and Unix. |
| 4 | `write_file` with `restore_deleted` on an existing path returned generic `invalid_argument` | **Fixed** | Live call on an existing file returns `destination_exists` with the overwrite hint; `entry_exists` check added. |
| 5 | `batch_file_ops` reported top-level `applied` even when a sub-operation failed | **Fixed** | Live batch (one applied write, one failed edit) returns `status: "partial"` with `applied_count: 1`, `failed_count: 1`, and per-file results. |
| 6 | `git_status` rejected files while `git_diff` silently accepted missing files | **Fixed** | `git_status` accepts `file`; missing files return `not_found` for both `git_status` and `git_diff`; live checks confirmed. |
| 7 | Non-ASCII command text mangled through the default cmd wrapper | **Fixed (documented)** | Guidance to use `shell: "powershell"` or `shell: "argv"` for non-ASCII literals added to `definitions.rs` and `docs/phase-2.md`; cmd behavior is unchanged by design. |
| 8 | Invalid regex was masked by `path_excluded`; gitignored search roots returned empty success | **Fixed** | Invalid regex on `target` now returns `invalid_argument`; searching gitignored `audit/` now returns `truncation_reason: "path_excluded"`, `coverage_complete: false`, `excluded_directories_skipped: 1`, and a scope note. |
| 9 | Dead-code warnings (`theme::MODEL`, `definitions::enabled`) | **Fixed** | `MODEL` removed; `enabled` gated with `#[cfg(any(unix, feature = "service"))]`. |
| 10 | Stale release and verification docs | **Fixed** | The README distinguishes the 0.1.7 benchmark from 0.1.11 and documents manual packaging. [Windows verification](phases.md) no longer lists a missing MinGW compiler. |
| 11 | Windows build environment | **GNU verified** | The [GNU setup](phase-0.md#reproduce-on-windows-x64) builds the app. The earlier MSVC environment lacked `link.exe`. MSVC was not retested. |
| 12 | Harness `update_catalog` schema rejected the documented `protocol` field | **Fixed** | A safe probe with `protocol` and an empty `provider_id` returns "provider_id is required for remove_provider" (field accepted and no catalog mutation), matching the repo schema. |
| 13 | Removing a provider counted one provider instead of its models | **Fixed** | Removal counts the merged model list before hiding or deleting the provider. The catalog regression test removes two models and verifies that repeating the removal reports zero. |
| 14 | Strict Clippy failed across the workspace | **Fixed** | Local Windows GNU checks pass with all targets and features. CI runs tests and keeps Clippy optional. |

## Verification snapshot

- Earlier independent run on `9af2efe`: `optimal-core` 48, `optimal-providers` 56, `optimal-workspace` 84 passed + 2 ignored, `optimal-runtime` 79 passed + 1 ignored, `optimal-desktop` 91 passed + 1 ignored (plus `command_supervisor`), `optimal-integration` 47 passed; `cargo fmt --check`, packaging (11 tests), perf (20 tests), boundary checks, and `optimal-desktop --parity-smoke` all passed.
- Historical Windows record for `2520e16`: 417 passing tests, 0 failures, 4 ignored.
- For 0.1.11, the provider regression test and `cargo clippy --workspace --locked --offline --all-targets --all-features -- -D warnings` passed on Windows GNU.
- Independent retest: live probes against the installed 0.1.10 harness confirmed #1–#6, #8, and #12; that installed build still reports `models_removed: 1` for a 2-model provider because it predates 0.1.11. On the 0.1.11 source, `cargo test --locked -p optimal-providers mutate_catalog_at` passes (removes 2 models, repeat reports 0) and strict Clippy exits 0, confirming #13 and #14.

## Additional tool checks

- **`ask_user` — passed.** Select and free-text answers returned with structured per-question payloads.
- **`shell: "pwsh"` — passed.** Runs PowerShell 7.7.1 in UTF-8 from the WindowsApps install.
- **`update_catalog` — round-trip passed.** Added provider `qa-harness-mock` with two models, verified with `inspect_catalog`, then removed it; catalog restored (`has_user_overrides: false`).
- **Protected `.env` handling — not directly exercised.** A disposable `.env.qa-test` file was approved via `ask_user`, but the harness's protected-file gate blocked the write before execution; it was not retried and no `.env` file was touched. The repo's dotenv-protection tests pass.

## Tools exercised

`list_files`, `read_file`, `search`, `write_file`, `propose_edit`, `edit_file`, `delete_file`, `delete_directory`, `batch_file_ops`, `execute_command`, `read_command_output`, `git_status`, `git_diff`, `bg_process`, `wait_for`, `http_request`, `manage_tasks`, `inspect_catalog`, `fetch_provider_models`, `update_catalog`, `ask_user`.

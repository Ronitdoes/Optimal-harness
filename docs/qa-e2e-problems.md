# Harness problems faced during end-to-end QA, 0.1.12

Live pass on Windows 11 x64 (build 26300), 2026-12-23, against the installed
binary `0.1.12-004f78dbdd2f3ea7845945ec` and the checkout at `D:\projects\OPTIMAL`.
The full report, including passing checks, is in [qa-e2e-0112.md](qa-e2e-0112.md).

## Summary

| # | Severity | Area | Problem |
| --- | --- | --- | --- |
| 1 | Medium-High | Tool authorization | `InvalidDetail` validation errors become bare `denied` |
| 2 | Medium-High | `write_file` | `propose: false` is treated as a real proposal |
| 3 | Medium | Git views | Nested repositories and explicit paths inside them return empty success |
| 4 | Medium-Low | `manage_tasks` | `add`/`reorder` without `list_id` report "no active task list exists in this turn" |
| 5 | Low | Safety outcomes | Bare `denied` results and silent omission of hard-linked files from `list_files` |
| 6 | Low | Validation details | Remaining generic messages and mismatched error codes |
| 7 | Low | Locked files | `read_file` returns raw I/O `scope_unavailable` instead of `file_in_use` |
| 8 | Low | `read_file` | Any file over 1 MiB is rejected entirely, even for a single-line head request |
| 9 | Low | `execute_command` | PowerShell timeout interruption loses already-written partial output |
| 10 | Info | `inspect_catalog` | Bounded queries still return very large payloads |

## 1. `InvalidDetail` validation errors become bare `denied`

`Operation::parse` returns `Error::InvalidDetail` with explicit messages, but
`ToolPolicy::authorize` in `crates/workspace/src/policy.rs` only allows `Invalid`,
`EmptySearchPattern`, `InvalidRevision`, `InvalidStartLine`, `InvalidByteOffset`
and `InvalidTimeout`. Every `InvalidDetail` error becomes `Decision::Deny`, so
the caller receives only `{"status":"denied"}` before execution.

Observed live:

- `batch_file_ops` with `operations: []`
- `wait_for` with `duration_ms: 0`, `port: 70000`, or `expected_status: 99`
- `http_request` with both `body` and `body_file`, `max_bytes: 30`, or bad timeout bounds
- `write_file` with `propose: true` and no revision
- `write_file` with `restore_deleted: true` plus `content`, `revision` or `propose`

Expected messages exist in `operations.rs` and `requests.rs` (for example
"operations must contain between 1 and 64 items." and "propose requires a
revision from read_file.") and are present in the binary strings, but are
unreachable through authorization. The new regression tests call
`Operation::parse` directly and do not cover `WorkspaceRun::authorize`.

Suggested fix: allow `Error::InvalidDetail(_)` in `policy::authorize`, or allow
all validation errors and reserve `Deny` for grant/path-policy failures. Add
authorization-level tests for each validation message.

## 2. `write_file` `propose: false` is treated as a proposal

`operations.rs` checks `call.arguments().contains_key("propose")` instead of the
boolean value. A call with `propose: false`, no revision and content was denied
by problem 1 instead of being treated as a normal create. Combined with the
policy bug this makes an ordinary serialized `propose: false` field fail.

Suggested fix: use `flag("propose")` and apply the same fix to the
`restore_deleted` combination check.

## 3. Nested repositories are invisible to Git views

`try_git` only inspects the workspace root `.git`. `collect_untracked` skips
directories containing `.git`, and `is_path_allowed` rejects paths under them,
but neither reports an excluded directory and explicit paths fall through as
empty success.

Observed with a disposable nested repository `qa-e2e/`:

- Native `git status --porcelain -- qa-e2e` reported `?? qa-e2e/`, and inner Git
  reported `?? batch/edit.txt`.
- `git_status` and `git_diff` for `qa-e2e`, `qa-e2e/batch`, and
  `qa-e2e/batch/edit.txt` returned empty porcelain and empty patches.
- `git_status`/`git_diff` for missing `qa-e2e/no-such-file.txt` returned empty
  success; missing root `README-nope.md` correctly returned `not_found`.
- `excluded_directories` was always `[]`.

This hides submodules and nested checkouts. Suggested fix: report skipped nested
repositories in `excluded_directories` (or a scope note) and return
`not_found`/a typed error for explicit files under them, or parse nested `.git`
data.

The ignored-ancestor fix from the previous pass works: `target/qa-e2e-ignored`
is ignored by `/target/` and returns empty views matching `git check-ignore`.

## 4. `manage_tasks add`/`reorder` without `list_id` fail misleadingly

`resolve_target_list_id` in
`crates/runtime/src/storage/sqlite/journal/tasks.rs` uses
`allow_prior_fallback = true` for `update` but `false` for `add` and `reorder`.
A task list created in an earlier run/turn is found by `update` without
`list_id`, but `add` and `reorder` without `list_id` returned:

```text
invalid_argument: no active task list exists in this turn; create one first
```

This happened for both partial and complete `reorder` ID lists even though list
`tl-306-1` existed. Supplying `list_id` made all actions work. The tool
description says add targets the "current or specified `list_id`".

Also, `update` with one valid and one unknown id fails atomically with "task id
was not found in the active task list" without naming the bad id, and applies
none of the valid changes.

Suggested fix: use the same target-list fallback for add/reorder, and include
the unknown task id in the update error.

## 5. Bare denials and silent hard-link omission

The following returned only `{"status":"denied"}` with no message or code:
`read_file` on hard-linked files, ADS stream paths and junctions;
`delete_directory` on a junction and on `.`; `write_file` to ADS or junction
paths; and `search` in a directory whose matching file is a hard link. Some
rejections are intentional per unit tests, but the caller cannot distinguish
permission denial from a safety rejection.

`list_files` silently omitted all multiply linked files (`hardlink.txt`,
`linked-one.txt`, `linked-two.txt`) with no skipped count, while correctly
reporting `skipped_reparse_entries` for a junction. A directory containing only
hard-linked files appears empty. Hard-linked files also cannot be read or
deleted through the file tools because no revision can be obtained.

Suggested fix: include a skipped count/reason in `list_files` and attach a typed
message to Denied outcomes where it does not leak sensitive path detail.

## 6. Remaining generic or mismatched validation details

Generic "The workspace operation received an invalid argument." was returned for:

- `search` `max_matches: 0` and `1001`
- `read_command_output` `max_bytes: 3` (documented range 4–2048)
- `write_file` `restore_deleted: true` with no previous deletion
- `execute_command` with an empty command
- `http_request` with an `ftp://` URL or malformed `headers` JSON
- `git_status` with both `path` and `file`

Other mismatch:

- `write_file` targeting an existing directory returns `destination_exists`
  with "Read the file first to obtain its revision before overwriting." instead
  of `is_a_directory`/`not_a_directory`.
- `fetch_provider_models` connection refusal returns `invalid_argument` with
  "could not reach ... models endpoint"; an invalid URL returns
  `invalid_argument` with "invalid provider endpoint".

## 7. Locked-file read returns raw I/O error

With a file held with no sharing by another process:

- `edit_file` returned `file_in_use` with the documented recovery text.
- `read_file` returned `scope_unavailable` with
  "Workspace I/O failed: The process cannot access the file because it is being
  used by another process. (os error 32)".

Mapping sharing violations on reads to `file_in_use` would match edits.

## 8. `read_file` rejects files over 1 MiB entirely

A 1,260,000-byte UTF-8 file returned `limit_exceeded` ("The file exceeds the
1048576-byte read limit.") even with `max_lines: 1`, so its beginning cannot be
inspected with `read_file`. `search` can still match inside it. This limit is
documented, but partial reads of large logs are impossible.

## 9. PowerShell timeout interruption loses partial output

`execute_command` with `shell: "powershell"`, `Write-Output 'before'; Start-Sleep -Seconds 5`,
and `timeout_seconds: 1` returned `interruption_reason: "command_timeout"` with
empty stdout despite the first statement running. The equivalent cmd command
(`echo before & ping ...`) returned `before` in partial stdout. PowerShell
buffering likely causes the difference.

## 10. `inspect_catalog` bounded queries remain very large

`inspect_catalog({query:"openai", limit:3})` was bounded (about 52 provider
entries, 58 full model records, `truncated: true`) but still large enough to
consume a substantial share of a context window. The previous unbounded flood
is fixed; callers should still prefer `provider` plus a small `limit`.

## Testing blockers faced in this pass

- Another process (`codex.exe`) edited the checkout concurrently. The tree grew
  from 50 to 76 dirty entries; `crates/workspace/src/view/search.rs` changed at
  02:10 UTC and new files appeared (`health.rs`, `diagnostics.rs`, `context.rs`).
- `cargo fmt --all --check` failed on formatting differences in concurrently
  edited `search.rs` and `search_index.rs`.
- `cargo test --locked -p optimal-integration` could not compile against the
  in-progress tree (`AgentsWatch` visibility/missing fields first, then
  mismatched types in `optimal-runtime`).
- The repository-pinned MSVC toolchain has no `link.exe`; tests ran with the
  documented `1.100.0-x86_64-pc-windows-gnu` toolchain instead.
- `read_tool_output` is documented in `docs/phase-2.md` but was not offered in
  this session's tool list.
- `update_catalog`, `ask_user`, protected `.env` access and the
  `optimal-runtime`/`optimal-desktop` suites were not exercised; the first
  requires explicit approval, the second would interrupt the user, `.env` access
  is disallowed by the standing rule, and the desktop/runtime suites were
  blocked by the concurrent compile errors.
- All disposable fixtures (`qa-e2e/`, `qa-untracked-root.txt`,
  `target/qa-e2e-ignored/`, `%TEMP%\qa-e2e-out`) were removed after the pass.

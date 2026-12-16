# Harness Problems — Fix Guide

**Companion to:** `harness-test-problems-2026.md` (the problem inventory / audit reports).
**Purpose:** for every open problem, the concrete change and where it goes.
**Verified against:** this checkout (`crates/`, `apps/`) at the time of writing, plus live tool calls from inside the harness.

---

## 0. Read this first — most "unfixed" problems are already implemented here

Before changing code, reconcile **the running harness** with **this source tree**. Several problems that reproduce live are already solved in `crates/` and have passing tests, which means the host executing this session is an **older build** (or the tools simply are not exposed to this session). Concretely, in this tree:

| Claimed-open problem | Already present in source |
|---|---|
| M1 search has no cap | `crates/workspace/src/view/search.rs:11` — `DEFAULT_MAX_MATCHES = 100`, `MAX_SEARCH_MATCHES = 1000`; match-limit logic at `search.rs:255` |
| M1/M9 no lockfile / excluded override | `SearchOptions` (`search.rs:17-33`): `max_matches`, `include_excluded`, `include_lockfiles`, `case_sensitive`; wired to tool args at `crates/workspace/src/operations.rs:223-231` and documented in the schema at `crates/workspace/src/registry.rs:200-208` |
| L2 empty pattern generic error | `Error::EmptySearchPattern` — *"The search pattern must be non-empty."* (`crates/workspace/src/lib.rs:150-151`) |
| M5 reorder pins completed | Store honours requested order (`crates/session/.../journal.rs` per prior F4 deep-dive); presentation still pinned — see §M5 |
| H3 no persistent processes | `bg_process` (`crates/workspace/src/processes.rs:170/260/274/402/425`) with `start`/`list`/`logs`/`stop`/`port_owner`; registered at `registry.rs:313` |
| L6 no wait primitive | `wait_for` tool, parallel-eligible at `registry.rs:11` |
| M6 no HTTP tool | `http_request` tool (`crates/workspace/src/initialization.rs:43`, `registry.rs`) |
| M8 no batching | `batch_file_ops` tool — multi-file write/edit/delete in one approval (`registry.rs:331-335`) |
| L5 self-kill unguarded | Hint text at `crates/workspace/src/runner.rs:443` referencing `exit -1 (4294967295)` and steering callers to `bg_process … stop` |
| M3 no reported timeout | `Captured.elapsed_ms` + `Captured.timeout_seconds` (`crates/workspace/src/runner.rs:1022-1023`, set at `730-731`) |
| H1/H2 root audit timeout | `MAX_ENTRIES = 8192` copy cap (`crates/workspace/src/view.rs:27`); git porcelain skips gitignored large dirs and reparse points — test `git_status_skips_gitignored_large_dirs_and_reparse_points` (`crates/workspace/src/tests/git_and_search.rs:628`) |

**Therefore step 1 of every fix below is: rebuild and redeploy the harness from this tree, then re-run the live audit.** Only the genuinely-missing pieces (§H1,H2 / §M5 / §M7 / §L3 and the session exposure gap) need new code.

### 0.1 Required: decide the exposed tool set

The live session exposed only 14 tools (`list_files`, `read_file`, `search`, `write_file`, `edit_file`, `propose_edit`, `delete_file`, `delete_directory`, `execute_command`, `apply_patch`, `read_command_output`, `git_status`, `git_diff`, `manage_tasks`). This tree registers more (`bg_process`, `wait_for`, `http_request`, `batch_file_ops`). Fix: check the grant/profile that builds the tool list for this session and expose the missing tools (they are gated on `workspace.grant.allow_shell` — `operations.rs:387`), otherwise H3/L6/M6/M8 stay "fixed in code, unreachable in practice."

---

## H1 + H2 — `git_status`/`git_diff` and whole-workspace `search` time out

**Symptom:** `permission_audit_timed_out` — *"The workspace subprocess timed out while auditing workspace permissions. The permission audit checks the entire workspace root…"* (raised via `Error::SetupTimeout(&str)` → `lib.rs:166`, mapped to `ToolFailureCode::PermissionAuditTimedOut`, `crates/core/src/tools/mod.rs:382`). Root-scoped git (`prepare_git`, `view/git.rs:24`) and whole-workspace search must materialise a **copy of the tree**; with `target/` ~42 GB the copy/scan exceeds the deadline. Scoped `view::git` (`view/git.rs:178`, host argv, no copy) is fast — hence shell `git status` is instant.

**Fix (in order of value):**

1. **Never copy excluded trees.** In `snapshot_with_options` (`crates/workspace/src/view/snapshot.rs:64-118`) the ignore-rule check happens per directory (`:93-99`). For git, `prepare_git` calls it with `respect_ignore_rules: true, reparses: ReparsePolicy::Skip` (`view/git.rs:51-62`) — confirm `.gitignore`/built-in exclusions (target, node_modules, .next, .venv, __pycache__, nested checkouts) are evaluated **before** descending, and add the built-in exclusion set to that path so `target/` is `OmittedDirectory` (no walk, no copy). If it already is, the remaining cost is `copy_git_ancestors` + `git_metadata` + `ls-files`/`ls-tree` over the *repo* files — measure; the 8192-entry cap (`view.rs:27`) and `MAX_COPY` should bound it.
2. **Make the deadline honest and reported.** `SHELL_TIMEOUT`/`VIEW_TIMEOUT` (15 s, `view.rs:30`) vs `PREVIEW_SETUP_TIMEOUT` (120 s, `view.rs:32`) — pick a setup budget that reflects a real copy and return `elapsed_ms`/`timeout_seconds` in the failure so the user sees *what* was slow (`Captured` already carries them, `runner.rs:1022`).
3. **Fail soft, not cold.** When only the copy/scan timed out, return a partial result: porcelain for the paths already collected, plus `truncated: true` + `truncation_reason: "audit_timeout"` (mirrors the search truncation contract). A partial diff beats a hard failure.
4. **Give the error an out.** If the failing subtree is an excluded build dir, name it (`preview_isolation_message`/`reparse_snapshot_message` in `lib.rs:178-201` already show the "name the path" pattern) and suggest `include_excluded: false` scope or a narrower `path`.
5. **Bug to fix regardless:** for `search` with no `path`, route through the built-in walker used by scoped searches instead of the subprocess-backed root view (scoped searches never time out). This alone removes H2.

**Regression test:** a fixture repo with a multi-GB gitignored dir → `git_status`/`git_diff`/unscoped `search` must return within the deadline and report `excluded_directories`. `git_and_search.rs:628` is the template.

---

## H3 — No persistent shell/process sessions

**Status:** implemented (`bg_process`), likely unexposed (§0.1). If it *is* exposed but still reaps children, the bug is in the job-object ownership in `crates/workspace/src/processes.rs` `start` (`:170`).

**Fix:**
1. Expose `bg_process` (`start`/`list`/`logs`/`stop`/`port_owner`) — `registry.rs:313`, gated on `allow_shell` (`operations.rs:387`).
2. Verify the process is not parented to the per-call job object: the child must be created in a job owned by `WorkspaceInner.processes`, `JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE` **not** inherited from the tool call's job, and the process record kept in `mutation`/`processes` state that outlives the call.
3. Document the model in the tool description: "processes started by `bg_process` survive across calls and turns; `execute_command` children are killed when the call returns."
4. Add `elapsed_ms`, start time, and `port_owner(port)` to the `list` output so "never started" vs "started then reaped" is distinguishable.

**Test:** `crates/workspace/src/tests/processes.rs:53` already asserts survival across runs — run it in the release profile used by the session host.

---

## M1 — Unbounded `search` results

Implemented: cap `DEFAULT_MAX_MATCHES = 100`, `max_matches` (1..=1000), `truncated`/`truncation_reason`, lockfile + excluded defaults (`search.rs`, `operations.rs:223-231`). **Fix:** rebuild/redeploy; then confirm the running build reports `max_matches` and `truncation_reason` in results. If a caller legitimately needs more, raise `max_matches` per call rather than removing the cap.

## M2 — `apply_patch` isolation (FIXED, keep it)

Now works live. Guard against regressions: keep the `ReparsePolicy::Reject` + path-naming error (`view.rs:319-329`, `lib.rs:178-201`) and add a live-checkout smoke test so a stray junction in a build dir surfaces the path instead of a bare "isolation unavailable."

## M3 — No reported command timeout

Implemented: `Captured.timeout_seconds`/`elapsed_ms` (`runner.rs:730-731,1022-1023`), `Error::Timeout`/`WaitTimeout` → `ToolFailureCode::CommandTimeout` (`lib.rs:162-167,248`). **Fix:** include those fields in the JSON tool result for `execute_command` (currently only internal), and on kill return partial output + `command_output_ref`. Document that host commands default to `HOST_SHELL_TIMEOUT = 240s` (`view.rs:33`).

## M4 — Shell environment inherited wholesale

Credential-name filtering already works (`credential_filter`, `view.rs:296`). **Fix:** switch to an **allowlist** for host commands: `PATH`, `PATHEXT`, `SystemRoot`/`windir`, `TEMP`/`TMP`, `COMSPEC`, `USERPROFILE` (if required), locale vars; drop everything else unless a tool-specific grant adds it. Document the exact list in the `execute_command` description. Never echo env values into results by default.

## M5 — `manage_tasks` reorder silently pins completed tasks

Store layer is correct; the presentation/compaction layer pins completed items. **Fix:** in the task-list presenter (`crates/…/presentation` for tasks / `planning.rs` `compact_task_list_result`), stop partitioning by status when rendering a reorder result, **or** return an explicit `reorder_applied: false` + `pinned: [ids]` field. Do not silently echo a list that differs from the request.

**Test:** assert the returned order equals the requested order for a mixed completed/pending list (this is the missing assertion; the existing journal test covers only the store).

## M6 — Shell layering destroys inline JSON

**Fix:** add argv execution to `execute_command` (the runner already supports `Arguments::Argv` — `runner.rs:447`, used by git) so callers pass `["curl","-d","{…}"]` without a shell layer; plus the `http_request` tool (`initialization.rs:43`) for API smoke tests. Keep `Cmd` for interactive cases.

## M7 — UTF-16/mojibake; `unicode_output` garbles ASCII (regression)

The decoder (`runner.rs:836-960`) is heuristic: it treats NUL-interleaved spans as UTF-16LE. With `unicode: true` it can misclassify plain UTF-8 and emit CJK mojibake (reproduced live). **Fix:**
1. When `unicode: true`, **prefer strict UTF-8** and only fall back to UTF-16 on a BOM (`FF FE`) or unambiguous NUL-interleave (`every odd byte is 0`, both line ends). Gate the `seg.len() == 2 && seg[1] == 0` shortcut (`runner.rs:936`) behind an actual BOM.
2. Force UTF-8 at the source for the host path: set the console codepage (`chcp 65001`) / set `OutputEncoding` for PowerShell children rather than decoding heuristically.
3. For `Out-File`/redirected logs, detect a UTF-16 BOM in `read_file`/`read_command_output` and transcode, so NUL-interleaved logs are readable.
4. Add `encoding_detected` to the command result so the caller can tell which path was taken.

## M8 — Revision ceremony / no batching

**Fix:** `batch_file_ops` exists — expose it (§0.1). Additionally return `revision` in `list_files` results (cheap: the walker already stats each entry) and consider a "recently written in this run" revision cache. Keep revision checks themselves.

## M9 — Search excludes `node_modules`/`vendor` with no override

Implemented: `include_excluded` (and `include_lockfiles`) with a `scope_note` (`view.rs:264-272`, `search.rs:172-190`). **Fix:** redeploy; and make the default-excluded result **non-empty-but-explanatory** — currently a scoped call can return bare `not_found` when the directory is excluded, which reads as a bug. Return the `copy_status: "excluded"` + `scope_note` payload in that case too.

## L1 — Inconsistent error shapes

Many failures are coded; the stragglers are bare `{"status":"denied"}` (directory read, traversal) and codeless conflict/ambiguous messages. **Fix:** in `Error::tool_failure` (`lib.rs:211+`) give every arm a `(code, message)`; add `ToolFailureCode::IsADirectory` usage for directory reads with the hint "use `list_files`", and `Conflict`/`DestinationExists` for the blind-overwrite path with the specific cause.

## L2 — Empty-pattern search generic error

`Error::EmptySearchPattern` exists (`lib.rs:150-151`) and maps to `InvalidArgument` (`:226`). **Fix:** ensure the empty pattern reaches that variant rather than the generic argument parser error (check `operations.rs` search arg parsing order — validate non-empty before the generic `Invalid`).

## L3 — Isolated-mode ergonomics (`dir` denied, no git/python/cargo)

**Fix:** (a) explain in the preview result that the copy is an AppContainer and `dir` on the copy root is expected to be denied — or grant list rights on the copy root; (b) surface `OPTIMAL_TOOL_FILES` staging in the error when a build tool is missing ("git is not available in the isolated copy; set `OPTIMAL_TOOL_FILES`"); (c) document `&`-chain exit semantics (last command wins) in the `execute_command` description.

## L5 — Self-matching process kills

**Fix:** the hint exists (`runner.rs:443`). Add the actual guardrail: when a command contains a process-kill verb (`taskkill`, `Stop-Process`, `kill`), either refuse, or snapshot the caller's PID tree and refuse if the filter matches it; require `bg_process … stop` for managed processes. Return a coded `Busy`/`Invalid` error naming the self-match.

## L6 — Poll loops instead of a wait primitive

`wait_for` exists (`registry.rs:11`). **Fix:** expose it; document `wait_for` `port`/`http` kinds with timeout + early-exit-on-process-death, and route `timeout /t` failures (input redirection unsupported) to `wait_for`.

---

## Suggested order

1. **Rebuild + redeploy from this tree, and expose the full tool set** (§0) — resolves M1, M3(partial), M6, M8, M9, L2, L6, H3 by itself if the running build is stale.
2. **H1/H2** — excluded-tree fast path + fail-soft partial results + unscoped-search walker routing.
3. **M7** — encoding precedence fix (real regression, affects every command's output).
4. **M5, L1, L3, L5** — error-shape/guardrail polish.
5. **M4** — env allowlist.

## Verification

- Re-run the live audit from `harness-test-problems-2026.md` and record verdicts per ID (same method: drive every tool from inside the harness).
- Add the two missing regression tests: mixed-status reorder order fidelity (M5) and `unicode_output` plain-ASCII round-trip (M7).
- Keep the "big gitignored tree" fixture test green in CI — it is the guard for H1/H2.

# Harness Defect Report

Field report from running `optimal serve` as the tool-calling backend for an audit of this repository. See [Phase 2 workspace tools](phase-2.md) for the copy limits and [Architecture decisions](adr.md) for the edit and sandbox rules that these findings touch.

## 1. Scope and method

The service system prompt in `src/service.rs` was the active instruction set for the session, so every result below is production service behaviour rather than a test fixture.

Roughly fifty tool calls were made. Fifteen failed. The failures were not independent: a single defect in the workspace copy path accounts for all of them.

| Tool | Calls | Outcomes |
|---|---|---|
| `list_files` | 12 | All succeeded on subdirectories |
| `read_file` | 35 | 33 succeeded, 2 rejected a valid `max_lines` |
| `search` | 9 | 0 succeeded |
| `execute_command` | 4 | 0 succeeded |
| `git_status` | 2 | 0 succeeded |

## 2. Failure inventory

| Tool | Arguments | Returned error |
|---|---|---|
| `search` | `mode=filename`, `pattern=.`, `path=src` | exceeds a workspace input or output limit |
| `search` | `mode=filename`, `pattern=.`, `path=tests` | same |
| `search` | `mode=filename`, `pattern=.`, `path=docs` | same |
| `search` | `mode=filename`, `pattern=*.yml` | same |
| `search` | content regex over `src` | same |
| `search` | test-attribute regex over four files | same |
| `execute_command` | `find … \| xargs wc -l` | same |
| `execute_command` | `Get-ChildItem -Recurse …` | same |
| `execute_command` | `echo hi` | same |
| `execute_command` | `cargo --version` | same |
| `git_status` | none | same |
| `read_file` | `start_line=167`, `max_lines=450` | received an invalid argument |
| `read_file` | `start_line=554`, `max_lines=450` | same |

`echo hi` failing is the clearest signal that the command itself is never reached.

## 3. Root cause

`target/` is not excluded from workspace walks, and the entry cap is consumed before any requested path scoping applies.

`WorkspaceInner::allows` in `src/workspace.rs` denies `.git`, credential directories, `.env` files and stage prefixes, but not `target/`. The recursive `walk` in `src/workspace/view.rs` counts every visited node and returns `Error::Limit` past `MAX_ENTRIES`, which is 8,192. A Rust build directory exceeds that on its own, and this repository has one. The `.gitignore` entry for `/target/` shows the project already treats the directory as ignorable; the copy path simply never consults ignore rules.

That split matches the observed results exactly.

| Path | Walks or copies the tree | Result |
|---|---|---|
| `list_files` | No, one `read_dir` | Succeeded |
| `read_file` | No, one pinned handle | Succeeded |
| `search` | Yes | Failed |
| `execute_command` | Yes, `audited_sandbox` | Failed |
| `git_status`, `git_diff` | Yes, separate read-only copy | Failed |

`search` with `path=src` also failed. The sandbox copies the whole workspace root and only then scopes ripgrep, so the requested path has no effect on the copy budget. No choice of arguments available to the model can make search succeed while `target/` remains in scope. The same applies to `echo hi`, which fails during the copy and never executes.

## 4. Secondary defects

### 4.1 One error variant covers five unrelated limits

`Error::Limit` reports the tree budget in `view.rs`, the 32 MiB per-file and 128 MiB per-view copy caps, the 48 KiB command output cap in `runner.rs`, and the 30,000-unit command line cap. The caller cannot tell "the workspace is too large to copy" from "the command line is too long" or "the output was truncated", so it cannot choose a corrective action.

### 4.2 The error text names no offending path

Nothing in the returned message identifies which directory exhausted the budget or suggests that build artifacts are the cause. Nine search calls and four command calls were spent inferring the cause from source. Naming the offending top-level entry would have resolved it in one call.

### 4.3 `read_file` reports a size cap as an invalid argument

`max_lines=450` was rejected at two different offsets while 400 and 350 succeeded at the same offsets. A caller that receives "invalid argument" for a valid argument is invited to change arguments that are already correct. This should be a distinct limit error.

### 4.4 The system prompt has no fallback for an unavailable `search`

The service prompt instructs the model to prefer `search` with filename mode over listing directories one at a time, and says nothing about what to do when search is unavailable. The only working survey primitive was recursive `list_files` plus `read_file`, which is the approach the prompt discourages. That substitution cost roughly a dozen additional calls.

### 4.5 The edit and verify loop is unavailable, not merely slow

`edit_file` and `write_file` against a revision return an unapplied patch by design, and the only way to exercise such a patch is `execute_command` with `use_preview`. With the command runner failing during the copy, no change in this workspace can be validated. A fix-and-verify task could not have been completed in this environment.

### 4.6 Audit coverage lost

Without `git_status` and `git_diff` there is no evidence that the working tree was clean, so the audited docs cannot be confirmed to match the committed source. Without `execute_command` there is no way to run the locked test commands in [Phase 2](phase-2.md), [Phase 3](phase-3.md) or [Phase 4](phase-4.md), so the recorded evidence tables in those documents remain unverified by this session.

## 5. What worked

- Batching independent calls in one block executed and returned together, consistently.
- Partial reads returned `truncated` with `next_line`, which was enough to page a 960-line source file and a long design document.
- `read_file` returned a stable `revision`, and `edit_file` produced patches against it without conflict.
- `list_files` on subdirectories never failed and was the only reliable survey tool.
- Tool descriptions were accurate and explained the revision and preview contracts. No description mentions the 8,192-entry copy budget, which is the one documentation gap that mattered.

## 6. Recommended fixes

1. Deny `target/` and other build-artifact directories in `WorkspaceInner::allows`, or apply ignore rules during `walk`. This alone restores search, command execution and Git inspection.
2. Copy only the subtree of the requested path instead of the workspace root, so a scoped search is charged for a scoped copy.
3. Split `Error::Limit` into distinct tree, file, output and command-line variants, and include the offending path in the message.
4. Return a dedicated limit error when `read_file` exceeds its line cap.
5. Document a fallback survey strategy in the service prompt, and degrade to an ignore-aware internal walker when ripgrep or the copy budget is unavailable.
6. Have `list_files` mark directories that would exceed the copy budget, so the constraint is visible before calls are spent.

## 7. Verification status

These findings come from reading `src/workspace.rs`, `src/workspace/view.rs`, `src/workspace/files.rs`, `src/workspace/runner.rs` and the service prompt, cross-checked against the observed tool results. The fixes were not applied and no build or test run was possible, because the failing command runner is the same component that would verify them.
# Remove Workspace Restrictions and Sandboxing

## Goal

Allow the Optimal harness to read and modify files anywhere the user's Windows account can access, and remove temporary-copy sandboxing and AppContainer-based isolation.

## Current Behavior

- File tools only accept workspace-relative paths.
- `WorkspaceInner::scoped` in `crates/workspace/src/lib.rs` resolves every `path` and `file` argument through `Relative::parse`.
- `Relative::parse` in `crates/workspace/src/paths.rs` rejects absolute paths, drive prefixes, `..`, and paths deeper than 32 components.
- `WorkspaceInner::allows` also rejects configured protected paths and sensitive path components such as `.git`, `.env`, `.aws`, `.ssh`, and credential files.
- File tools return `Denied` (`Operation is outside the workspace grant.`) for paths outside the workspace.
- Shell commands already run directly as the Windows user through `CreateProcessW` with a Job Object for timeout and cleanup.
- Temporary-copy isolation is used by:
  - `apply_patch`
  - `execute_command` with `use_preview: true`
  - `inspect_command` in plan mode
  - the Git inspection fallback in `crates/workspace/src/view/git.rs`
- The AppContainer implementation exists only in `apps/cli/src/probes/isolation/windows.rs` for the `optimal isolation` probe and is not used by normal agent commands.

## Changes

### 1. Allow paths outside the workspace

- Replace workspace-only path parsing with a resolver that accepts:
  - workspace-relative paths such as `src/lib.rs`
  - parent-relative paths such as `../shared/config.json`
  - absolute Windows paths such as `D:\projects\other\file.txt`
- Resolve external paths through a pinned root at the nearest existing ancestor directory plus a relative remainder, reusing the existing handle-based NTFS operations for revision checks, atomic writes, recovery records, and size limits.
- Use a canonical key for revisions, per-path locks, run baselines, and undo entries.
- Apply the new path handling to:
  - `read_file`
  - `list_files`
  - `search`
  - `write_file`
  - `propose_edit`
  - `edit_file`
  - `delete_file`
  - `delete_directory`
  - `batch_file_ops`
  - `git_status` and `git_diff`
  - `http_request.body_file`
  - `execute_command` and `bg_process` working directories
- Record external file edits in run diffs and undo data alongside workspace edits.
- Extend workspace leases or add target-scoped leases so concurrent runs cannot race on external files.
- Update tool descriptions, system guidance, desktop permission text, CLI documentation, and path-related tests.

### 2. Remove temporary-copy sandboxing

- Remove `apply_patch`, `use_preview`, and `inspect_command`.
- Keep `propose_edit` and `write_file` with `propose: true` as diff-only previews.
- Disable shell execution in plan mode because there is no isolated copy to run commands against.
- Delete the snapshot-copy implementation in `crates/workspace/src/view/snapshot.rs` and the preview execution path in `crates/workspace/src/view.rs`.
- Remove the temporary-copy `Sandbox` wrapper from `crates/workspace/src/runner.rs` and route all commands through the direct host runner.
- Replace the temporary-copy Git fallback in `crates/workspace/src/view/git.rs` with read-only Git commands against the live repository, keeping `GIT_OPTIONAL_LOCKS=0` and avoiding index writes.
- Preserve Job Objects, timeouts, output limits, cancellation, and process cleanup; these are reliability mechanisms rather than sandboxing.

### 3. Remove AppContainer/container references

- Delete the AppContainer isolation probe under `apps/cli/src/probes/isolation/`.
- Remove the `optimal isolation` CLI subcommand and related help text.
- Remove any Windows Security Isolation feature entries that are no longer used.
- Update documentation and UI text that mentions isolated copies, temporary-copy sandboxes, or the Windows sandbox.

### 4. Tests and verification

- Replace tests that assert outside paths are denied with tests covering absolute and parent-relative reads, writes, edits, deletes, searches, working directories, Git operations, diffs, and undo.
- Add tests for external-file revision checks and batch operations.
- Remove or update tests for isolated shells, preview isolation, and snapshot copying.
- Add tests that shell commands modify live files directly and that Git inspection does not modify the repository index.
- Update runtime, desktop, and CLI tests for removed tools and updated UI text.
- Update `README.md`, `docs/architecture.md`, `docs/phase-0.md`, `docs/phase-2.md`, and `docs/phase-5.md` where they describe workspace-only file access or isolated copies.

## Decisions

- Target path scope: all local drives is the default; network/removable path support should be confirmed.
- Protected paths and sensitive exclusions: confirm whether `.git`, `.env`, credential files, and configured protected paths should remain blocked.
- Shell environment: confirm whether commands should inherit the full host environment or keep the curated allowlist that strips secret-like variables.
- Approval modes (`allow_write`, `allow_shell`, `full_control`) remain unchanged unless separately requested.

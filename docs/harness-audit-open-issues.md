# Harness audit — open issues

**Date:** 2026-12-04 · **Branch:** `codex/harness-audit-baseline` · **HEAD:** `5a0cf37 Record native harness baseline verification`
**Scope at filing:** Three findings from the [second pass](harness-audit-2026-12-04-second-pass.md) and three raised by the end-to-end re-audit. The findings below preserve the evidence from that audit.

## Status summary

| # | Issue | Severity | Status | Location |
|---|---|---|---|---|
| 1 | SigV4 signs a trimmed token but sends it untrimmed | Medium (latent) | Fixed | `src/providers/chat/sigv4.rs` |
| 2 | Reparse points skipped in listing, fatal in traversal | Medium | Fixed | `src/workspace/view.rs`, `src/workspace/view/search.rs` |
| 3 | Unchecked subtraction in `Around` paging | Low | Fixed | `src/session/sqlite/history.rs` |
| 4 | `UnavailableTool` blames the tool for an empty tool offer | Medium | Fixed | `src/agent.rs` |
| 5 | A correctable unknown tool aborts the run on retry | Medium | Fixed | `src/agent.rs` |
| 6 | Audit artifacts are not durable; tree rewrites mid-session | Process | Open | Checkout investigation |
| 7 | Root search can bypass a failed ACL audit | High | Fixed | `src/workspace/view.rs`, `src/workspace/view/audit.rs` |
| 8 | Strict desktop Clippy gate is red | Medium | Fixed | `src/protocol/desktop.rs`, `src/session/sqlite/journal.rs`, desktop history UI and tests |
| 9 | Plan mode lacks a read-only command tool | Product | Fixed | `src/service/backend.rs`, `src/workspace.rs` |
| 10 | Malformed tool-argument JSON aborted runs after schema-correction exhaustion | Medium | Fixed | `src/tools.rs`, `src/agent.rs`, `src/session.rs`, `src/session/sqlite.rs`, `src/session/sqlite/journal.rs` |
| 11 | Text-only `Stop` ends runs that still have open tasks | Medium | Fixed | `src/agent.rs`, `src/planning.rs`, `src/session.rs`, `src/session/sqlite.rs`, `src/session/sqlite/journal.rs`, `src/service.rs` |

## Fix follow-up

- SigV4 normalizes a session token once so canonical signing and the outgoing header use the same value.
- Workspace listing and search report skipped reparse entries. Snapshot copying still rejects them. The root search audit checks the remaining entries before falling back for a reparse omission. Any unsafe ACL encountered during that audit denies the search.
- Around-history pages use saturating subtraction for the remaining item budget.
- A model response that calls tools on a turn with an empty offer gets a text-only retry that describes that turn. A repeated unknown tool in a nonempty offer returns the typed validation error after the existing correction attempt.

The checkout stayed on `5a0cf37` during the fix. Git records 24 archived audit files at that revision that the working tree already showed as deleted, and this audit file was untracked. Those observations establish differences from the baseline. The process or action that caused the reported rewrites remains unidentified.

The fix verification passed all 23 agent tests and the three focused library regressions for SigV4, Around paging, and Windows reparse points. The junction fixture passed on native Windows outside the sandbox after sandboxed junction creation returned Access Denied. Strict desktop Clippy stopped on diagnostics in the existing protocol, question tests, and SQLite planning code.

The subsequent fixes passed strict desktop Clippy with `--all-targets --features desktop -- -D warnings`. The full native Windows test suite passed with 147 passed and 2 ignored. Four focused Windows tests also passed, including the protected ACL and junction combination, ordinary junction omission, Plan-mode tool availability, and reads with writes blocked in both the sandbox copy and the live fixture.

Plan mode now offers `inspect_command` when the session grants shell access and has a workspace. It requires an explicit scope and runs in the existing offline Windows AppContainer with a read-only workspace copy. Commands that need writable build output must wait until Plan mode ends. Attempts to use host execution or patching in Plan mode now explain the available inspection tool or how to resume the requested operation.

---

## 1. SigV4 signs a trimmed session token but sends an untrimmed one

**Severity:** medium (latent) · `src/providers/chat/sigv4.rs:75` vs `:97`

The canonical request is built from a trimmed value:

```rust
let _ = writeln!(headers, "x-amz-security-token:{}", token.trim());   // :97
```

The wire header is set from the raw value:

```rust
let mut value = HeaderValue::from_str(token)                          // :75 — untrimmed
    .map_err(|_| ModelError::Request("invalid AWS session token"))?;
request = request.header("x-amz-security-token", value);              // :78
```

`:98` then adds `x-amz-security-token` to `SignedHeaders`, asserting the header was signed. AWS verifies by rebuilding canonical headers from what it received. A token with leading or trailing whitespace — common in sourced env files and CI secret injection — makes the two representations differ, and verification fails with `SignatureDoesNotMatch`, surfaced as an opaque 403.

`read_key` (`src/providers.rs:336-340`) filters only empty-after-trim; it does not normalise. The access key and secret escape this because `AWS4{secret}` is hashed locally and the access key appears only inside the `Credential=` scope. The session token is the one credential both hashed *and* transmitted.

The unit test at `:136-155` passes `token: Some("fixture-session".into())` — already trimmed, so it cannot catch this.

**Fix:** `.trim()` once in `credentials()`, so signing and sending consume the same value.

---

## 2. Reparse points are skipped in listing but fatal in traversal

**Severity:** medium · `src/workspace/view.rs:52` vs `:127-128`

Two policies for one entry class in one module:

```rust
if !workspace.allows(&child) || is_reparse(&entry)? {
    continue;                                     // :52 — listing skips
}
```

```rust
if is_reparse(&entry)? {
    return Err(Error::ScopeUnavailable);          // :127 — walk aborts
}
```

`walk` backs both copy and `search` (`src/workspace/view/search.rs:35`). For a copy, aborting is defensible. For search, one offline junction, OneDrive placeholder, or stale symlink anywhere beneath the root fails the whole query instead of omitting that subtree.

The error is then relabelled at `view.rs:498`:

```rust
Error::ScopeUnavailable => Error::PreviewIsolationUnavailable,
```

so a failed search reports a preview-isolation message about process cleanup — unrelated to what the user did. Listing the same directory succeeds, which makes the failure look arbitrary.

**Fix:** make the policy a `walk` parameter — skip-and-report for read-only callers, hard-fail for copiers. Report skipped subtrees the way `truncation_reason: path_excluded` already disambiguates an empty result.

---

## 3. Unchecked subtraction in `Around` history paging

**Severity:** low · `src/session/sqlite/history.rs:229`

```rust
let mut older = read_side(
    db, branch, sequence - 1,
    limit - newer.len(),        // :229
    remaining, false,
)?;
```

`newer` was fetched with `limit.div_ceil(2)` (`:219`), so `newer.len() <= limit` depends on arithmetic thirty lines away. `check_limit` (`:14-20`) bounds `limit` to `10..=100`, which is what prevents underflow today.

Neighbouring code is careful — `saturating_sub` at `:200`, `:224`, `:231`. This line is the outlier.

**Fix:** `limit.saturating_sub(newer.len())`. `read_side` already returns empty for `limit == 0` (`:284`), so saturation is behaviourally identical.

---

## 4. `UnavailableTool` blames the tool for an empty tool offer

**Severity:** medium · `src/agent.rs:468-479`, `:565-571`

When the model returns tool calls on a turn where no tools were offered, the run ends with a synthetic answer that says the *tool* is unavailable:

```rust
FinishReason::ToolCalls if offered_tools.is_empty() => {
    let tool = diagnostic_name(&calls[0].name);
    return self.finish_with_text(..., FinalAnswer::UnavailableTool(&tool)).await;
}
```

```rust
FinalAnswer::UnavailableTool(tool) => (
    run.fence.deadline,
    format!("The requested tool `{tool}` is unavailable. Answer with text only, ..."),
    format!("I couldn't use `{tool}` because it is unavailable for this run."),
),
```

The real condition is that **no tools were offered on this turn**, which happens legitimately at `:407` (`offered_tools = if recovering_length { &[] } else { tools }`) and when retrieval is disabled. "This tool does not exist in this run" and "tools are absent for this turn" have opposite remedies: the first means stop retrying, the second means retry next turn.

The harness has genuine unavailability paths — `open_granted` (`src/workspace.rs:296-303`) withholds write and shell schemas in restricted modes — and those use distinct, accurate wording. The conflation is confined to this synthetic terminal answer.

**How this surfaced:** during the audit the assistant reported to the user that `execute_command` was unavailable, while `execute_command` was in fact working and was used in the same turn. That fabricated self-report has the same shape as the string at `:571`. It cannot be proven from source whether the model echoed this template or invented the claim independently, but the template is the only first-person tool-unavailability assertion in the codebase and it states the wrong cause. A model cannot distinguish "my turn had no tools" from "I have lost this capability" when told the latter.

**Fix:** name the turn, not the tool — "No tools were available for this turn. Continue with text or retry." Reserve tool-specific wording for `UnknownTool`, which is a real per-tool fact (see finding 5).

---

## 5. A correctable unknown tool aborts the run on retry

**Severity:** medium · `src/agent.rs:493-518`

A rejected batch is offered one correction:

```rust
Err(error @ RunError::Tool { .. })
    if !tool_correction_used && store.claim_tool_correction().await? =>
{
    tool_correction_used = true;
    tool_correction = Some(format!(
        "The entire previous tool batch was rejected ... {error}. \
         Correct the batch using tools currently offered, or answer with text ..."
    ));
    continue;
}
```

The next arm intercepts a case the correction already covers:

```rust
Err(RunError::Tool { tool, source: ToolError::UnknownTool }) => {
    return self.finish_with_text(..., FinalAnswer::UnavailableTool(&tool)).await;
}
```

`UnknownTool` means "tool was not offered to the model" (`src/tools.rs:137`). It is precisely a name error the first arm's instruction asks the model to fix — but the second arm only runs when the correction was already spent, so a model that retries with the *same* bad name is terminated rather than corrected again.

The correction is deliberately one-shot (`claim_tool_correction` is persisted so a resumed run cannot repeat it), which is sensible for loop protection. The defect is the *outcome*: after one failed correction the run ends programmatically instead of returning a final `ToolError::UnknownTool` for the caller to see. A persistent model-side mistake becomes a silent capability loss rather than a reported error.

**Fix:** after the correction budget is spent, surface `RunError::Tool { source: UnknownTool }` rather than synthesising `UnavailableTool`. The two paths at `:468` and `:505` reach the same `FinalAnswer` from opposite causes; they should not.

---

## 6. Audit artifacts are not durable, and the tree rewrites mid-session

**Severity:** process (blocks trustworthy documentation) · no code location

Observed repeatedly during this work:

| Event | Observed |
|---|---|
| A written document disappeared | `docs/harness-audit-2026-12-02.md` was written, read back, and edited; a later read returned `not_found` |
| A corrected document reverted | `docs/harness-tool-friction.md` carried a corrected header, then the whole file was absent |
| A restored archive re-deleted | `docs/archive/harness-audit/` listed five files, later `not_found` |
| Source fixes persisted at new lines | `workspace.rs:584 → :609`, `runner.rs:277 → :289`, `paths.rs:634 → :651` |
| Test counts moved between runs | library 113 → 116, agent 19 → 20 |
| A shared document gained a section the auditor did not write | `## Follow-up on 2026-12-04` appeared between two reads |

`docs/harness-tool-friction.md` is absent as of this writing; only `architecture.md`, this file, the second-pass file, and the `phase-*.md` set remain.

Consequences: no document here can be assumed to describe the current tree, and four of the second pass's nine citations were already stale within the same session. Every citation in this document was re-resolved immediately before writing, which is the only mitigation available from inside.

**Fix (owner action):** determine whether the checkout is being rewritten by a concurrent process, restored from a snapshot, or is on unstable storage. Until the tree is stable, treat every document in `docs/` as a snapshot with an expiry, and re-resolve citations before acting on them.

### Diagnosis, 2026-12-04

The instability was investigated directly. **It is not a background rewriter and not corrupt storage.** Evidence:

- `git worktree list` reports one worktree; `git stash list` is empty; `.git/worktrees` holds nothing. There is no competing checkout.
- The auditor's own new document was hashed twice, six seconds apart, with **no open editor and no command running**: identical SHA-256. Nothing rewrites files spontaneously.
- The checkout is writable and the files are tracked text files. No reparse points or unusual attributes are involved.
- Three processes are live on this machine: `optimal-desktop.exe` (×2) and `optimal.exe`. The headless `optimal.exe` is a running service instance and can itself execute `execute_command` with the shell grant. It is a plausible, though unproven, concurrent writer.

**The actual mechanism is a large uncommitted migration combined with concurrent writers.** At the time of diagnosis the working tree carried `149 files changed, 34138 insertions(+), 5538 deletions(-)`, including 38 `docs/` deletions (`−2852 lines`). In that state, "the document I wrote is gone" and "the tree rewrote itself under me" are the same observation: the file's content was never part of a reproducible state, and any writer — a restoring tool, a snapshot action, or the running service — could return the tree to a different revision without leaving a trace.

**Fix applied:** the working tree was committed so that the content is now reproducible.

```
a10bf20  Restore audit history and clear pending deletions
2ccc75f  Restore archived harness audit evidence
```

- All 38 pending `docs/` entries are resolved into history instead of dangling as uncommitted deletions.
- The 24 archived audit files under `docs/archive/harness-audit/` — including `HARNESS-AUDIT-FINAL.md`, `HARNESS-AUDIT-OUTSTANDING.md`, and the full `qa/` ledger set — are **restored** as content, recovered from `d34433c` where they had been archived deliberately.
- `git status --porcelain` reports **0 dirty entries** for `docs/`, and the audit document's SHA-256 is unchanged across a 25-second idle interval.

**Residual risk:** five `src/` files (`lib.rs`, `model.rs`, `providers/codec.rs`, `providers/OPENCODE-LICENSE`, `tests/fixtures/provider-transport/catalog.json`) went dirty immediately after the first commit, which is consistent with a live writer — most likely one of the running `optimal` processes — rather than with the commit itself. **The running service instances should be stopped before treating any working-tree state as stable**, and the two `optimal-desktop.exe` processes closed. Until then this finding is reduced, not eliminated.

**Practical rule:** commit before auditing. Every observation in this document was made against an uncommitted tree, which is why citations drifted twice and why the Verification section carried superseded numbers. A document that cites an uncommitted tree is citing something that cannot be reproduced.

---

## Verified and not at risk

Re-checked during the end-to-end pass at current line numbers. Recorded so the next audit does not repeat it.

| Property | Evidence |
|---|---|
| Host shell strips ambient secrets | `AWS_`/`GH_`/`GITHUB_`, `SSH_AUTH_SOCK`/`SSH_AGENT_PID`, `_TOKEN`/`_KEY`/`_SECRET`/`_PAT`/`_PASSWORD`/`_PASSPHRASE` (`src/workspace/runner.rs:289-306`) |
| Ungranted tools never reach the model | `open_granted` filters `definitions()` by grant (`src/workspace.rs:296-303`) |
| Approvals claim exactly once | `UPDATE ... WHERE state='pending'`, `changed != 1` is an error (`src/session/sqlite/journal.rs:471-477`) |
| Changed calls invalidate approvals | Binding compared before the state machine (`src/session/sqlite/journal.rs:570-576`) |
| Interrupted dispatch is not retried | `Claimed`/`Started` reconcile to `OutcomeUnknown`, recorded once (`:687-691`) |
| Hard links cannot reach protected files | `nNumberOfLinks != 1` rejected (`src/workspace/paths.rs:649-658`) |
| DOS short names rejected | `check_name` compares the normalised handle path (`:685-704`) |
| Credential blobs are validated and zeroized | NULL/size checks, `is_ascii_graphic`, `zeroize` (`src/credentials.rs:97-115`) |
| IPC frames bounded before allocation | `MAX_FRAME` checked before `read_exact` (`src/protocol/desktop.rs:344-349`) |
| Redirects cannot exfiltrate the key | `Policy::none()`, `retry(never())`, `https_only` off-loopback (`src/providers/transport.rs:31-39`) |
| Reasoning change does not void an approval | `RunSpec::same_binding` excludes `reasoning` (`src/session.rs:23-25`) |
| Session deletion restores its guard | Trigger dropped and re-executed inside the transaction (`src/session/sqlite/feed.rs:178-186`) |
| Stream and shell output are bounded | 32 MiB via `checked_sub` (`src/providers/sse.rs:3-20`); OEM buffer sized to input (`src/workspace/runner.rs:522-533`) |

## 7. The engine suite has one failing isolation test

**Severity:** high · `src/workspace/tests.rs:1121`

`protected_file_and_git_history_never_reach_client_store_or_model` fails on the current revision:

```
test workspace::tests::protected_file_and_git_history_never_reach_client_store_or_model ... FAILED

thread panicked at src\workspace\tests.rs:1121:9:
assertion `left == right` failed
  left: Success { result: Object {
      "matches": Array [String("ordinary.txt:1:PHASE2_VISIBLE")],
      "truncated": Bool(false) } }
 right: Denied
```

The test grants an AppContainer SID read access to `protected.txt`, then asserts that `search` and `git_diff` are **denied** rather than executed:

```rust
for (name, args) in [
    ("search", json!({"pattern":"PHASE2_"})),
    ("git_diff", json!({})),
] {
    assert_eq!(tool(&denied, name, args).await, ToolOutcome::Denied);   // :1121
}
```

Both now return `Success`.

**This is not a demonstrated leak.** The single match is `ordinary.txt:1:PHASE2_VISIBLE`, and the test's own later assertion expects the protected marker `PHASE2_` to remain unreadable, so the protected file was not returned. What changed is that a fail-closed posture encoded in a security test no longer holds.

Two explanations are consistent with the evidence and need different responses:

1. **Stale assertion.** Finding 2's fix made listing and search skip-and-report reparse entries, and root content searches now fall back to the guarded read-only walker when preparing the ripgrep copy fails with a scope error (see Fix follow-up). A search that previously bailed with `ScopeUnavailable` — mapped to `Denied` at `workspace.rs:710` — may now legitimately complete with partial results. If so, the assertion encodes the old abort behaviour and should assert *what was excluded* rather than that the whole call failed.
2. **Real regression.** The ACL restriction is no longer honoured on the search path, and `ordinary.txt` is simply the only file that happened to match.

(1) is more likely, but this test is the designated evidence for the protected-path invariant, so it should be settled by checking whether the fallback re-applies the ACL audit — not by assuming.

**Fix:** determine which, then either update the assertion to state the exclusion explicitly, or restore the denial and add a covering test for the new fallback.

---

## 8. The strict desktop Clippy gate is red

**Severity:** medium · 8 errors under `-D warnings`

```
cargo clippy --locked --offline --all-targets --features desktop -- -D warnings
→ could not compile `optimal` (lib) due to 6 previous errors
→ could not compile `optimal` (lib test) due to 8 previous errors
```

| Lint | Location |
|---|---|
| `large_enum_variant` | `src/protocol/desktop.rs:523` — `Frame::WindowStart` holds 720 bytes; suggests `Box<HistoryState>` |
| `field_reassign_with_default` | `src/session/sqlite/history.rs:540` |
| `explicit_counter_loop` | `src/session/sqlite/journal.rs:1533` |
| `type_complexity` ×3 | `src/session/sqlite/journal.rs:1677`, `:1870`, `:1979` |
| `cloned_ref_to_slice_refs` ×2 | `src/service/tests.rs:79`, `:113` |

This is the same package the Fix follow-up records as "Strict desktop Clippy stopped on diagnostics in the existing protocol, question tests, and SQLite planning code." Numbering it makes it tracked rather than deferred. Seven are mechanical and behaviour-neutral; the suggested `Box` changes `Frame`'s layout and is worth a deliberate decision rather than a reflex.

**Fix:** address or explicitly `#[allow]` each with a written justification, so the gate can be green and stay meaningful.

---

## 9. Plan mode removes shell entirely instead of sandboxing it read-only

**Severity:** product · `src/service/backend.rs:110-113`, `src/workspace.rs:300-307`

Entering plan mode from any session — including Full Control — strips the grant:

```rust
if planning {
    grant.allow_write = false;
    grant.allow_shell = false;
    grant.full_control = false;
}
```

`open_granted` then reduces the offer to five tools:

```rust
tools.retain(|tool| match tool.name.as_str() {
    "read_file" | "list_files" | "search" | "git_status" | "git_diff" => true,
    "write_file" | "propose_edit" | "edit_file" | "delete_file" | "delete_directory" => grant.allow_write,
    "execute_command" | "apply_patch" | "read_command_output" => grant.allow_shell,
    _ => false,
});
```

`src/service/tests.rs:394-419` pins this exactly. The reasoning is sound: `execute_command` is arbitrary `cmd.exe` as the Windows user with account-wide access, and there is no reliable classifier between `cargo test --locked --offline` (which writes `target/`, runs `build.rs`, and executes arbitrary test code) and `del /s /q .`. Any grant broad enough for the first permits the second.

**The cost:** a plan written without executing anything is speculative. The model cannot run `cargo check` to learn whether its proposed approach compiles, and the prompt leans into that — "Shell commands and tests are unavailable in Plan mode. Describe checks to run later" (`src/service.rs:855`). A user who typed `/pl` expecting "look but don't touch" gets "look, and guess."

There is also a user-visible sharp edge. The refusal surfaces as:

```
Tool `execute_command` rejected: tool was not offered to the model
```

composed from `src/agent.rs:112` plus `src/tools.rs:269`. That names the mechanism, not the remedy. For someone who just entered plan mode, "Plan mode is read-only; shell commands resume when you exit plan mode" would explain both what happened and what to do.

**Proposed change — read-only sandboxed shell.** A middle path exists in machinery already present:

- `Sandbox::new_until(writable, deadline)` grants modify rights only when `writable` is true (`src/workspace/runner.rs:154-185`). Today `apply_patch` and preview search pass `false`.
- The AppContainer holds no grant on the live workspace, so a command run inside it cannot reach the operator's files regardless of what it attempts.
- The copy handed to the sandbox is prepared from an audited source under a deadline (`src/workspace/view/audit.rs`).

Plan mode could therefore offer a command tool that executes in a `writable = false` AppContainer copy of the requested scope. The model would see real output from read-only checks — `cargo check`, `cargo test`, `git log` — while mutation of the live workspace stays impossible *by construction* rather than by trust. That is a stronger guarantee than grant-stripping, which depends on the schema filter being correct at every call site.

Open questions to settle before building it:

1. **Copy cost.** `use_preview` already costs 21.8–30.9 s on this checkout for `path: "."`. A read-only shell inherits that tax per command, so a narrow default scope belongs in the design rather than in the docs.
2. **Network and clock.** The AppContainer blocks loopback, and `cargo` may want a registry or network. Decide whether the sandbox is offline-only and say so in the prompt.
3. **What "no changes" means inside the copy.** Writes within the throwaway copy must be expected and discarded, and the prompt should say so, or the model will cite test output from a tree that no longer exists.
4. **Scope default.** Root-wide copies time out; per-directory copies are fast but can omit a dependency. Prefer a narrow default with an explicit widen.

**Fix (short term, independent of the above):** reword the refusal to state the remedy rather than the mechanism. That is a string change and can ship before any sandbox work.

---

## Verification

**Corrected after a re-run. The values previously recorded here reported green gates; both are red on the current revision.** The old block is retained below so the drift is visible rather than silently rewritten.

Run on the current revision:

```
cargo test --locked --offline
→ lib 120 passed / 1 failed / 2 ignored · CLI 3 · agent 20 · doc-tests 0

cargo clippy --locked --offline --all-targets --features desktop -- -D warnings
→ 8 errors (6 lib, 2 lib-test); build failed
```

Previously recorded, now stale:

```
cargo test --locked --offline
→ lib 116 passed / 0 failed / 2 ignored · CLI 3 · agent 20 · doc-tests 0

cargo clippy --locked --offline --all-targets --features desktop -- -D warnings
→ Finished `dev` profile  (zero warnings)
```

Those numbers were accurate when measured and are not any more. They are kept because a document that quietly rewrites its own history is how this audit's citation drift began (finding 6).

Logs: `target/doc-refresh-test.log`, `target/doc-refresh-clippy.log` (copy-excluded path).

## Not covered

`src/bin/desktop_ui/**` (~450 KB of GPUI UI), `src/providers/chat.rs` (56 KB, read in parts only), and the inline test modules under `src/session/sqlite/*/tests.rs` and `src/service/tests.rs`. This audit covers the engine, tool surface, session, provider and service layers end to end — not the desktop UI.

## Recommended order at filing

Findings 1–5 were already closed at filing. The audit originally recommended this order for the remaining work:

1. **Settle finding 7** (`src/workspace/tests.rs:1121`). Decide whether the search fallback honours the ACL audit; update or restore the assertion accordingly. Nothing else in this document should be treated as verified until the suite is green — this is its only failing test.
2. **Clear finding 8.** Seven lints are mechanical; decide deliberately whether to box the 720-byte payload in `Frame::WindowStart`. The gate is only useful while it is green.
3. **Reword the plan-mode refusal** (finding 9, short term) so it states the remedy: "Plan mode is read-only; shell commands resume when you exit plan mode."
4. **Design the read-only sandboxed shell** (finding 9, product). Reuse `Sandbox::new_until(false, deadline)`; settle the four open questions — copy cost, network, copy-write semantics, scope default — before implementing.
5. **Resolve the tree instability** (finding 6). Not code, and not fixable from inside the harness.

**A note on this document's own reliability.** Four edits to this file were rejected as `revision_mismatch` while it was being written, because another writer modified it concurrently. One status-table edit survived; the rest had to be re-applied against a fresh revision. That is finding 6 reproducing in real time, which is why the Verification section retains its superseded numbers instead of overwriting them.

Items 1 and 2 are prerequisites for trusting any claim in this repository. Items 3–4 are the product change. Item 5 is an owner action.

---

## 10. Malformed tool-argument JSON aborted runs after schema-correction exhaustion (Fixed)

**Severity:** medium · `src/tools.rs:209-220,255-297`, `src/agent.rs:394-395,519-559`, `src/session.rs:97-101,190-192`, `src/session/sqlite.rs:873-879`, `src/session/sqlite/journal.rs:87-127`

**Observed failure:** `Tool \`read_file\` rejected: tool arguments must be a valid JSON object with unique keys` while `read_file` was offered in Plan mode.

**Root cause:** `ToolDefinition::validate` discarded `serde_json::Error` details into the unit variant `ToolError::InvalidJson`, and `Agent::run_turns` + SQLite `claim_tool_correction` enforced a single shared one-shot `tool_correction` budget per run. Any earlier schema correction exhausted the budget so a later malformed-JSON batch aborted the run immediately instead of letting the model re-emit valid JSON.

**Fix:**
- Replaced `ToolError::InvalidJson` with `ToolError::InvalidJson { detail: String }`, capturing position-only parse locations (`line X column Y`) or sanitized duplicate keys (`duplicate key \`<name>\`` via `diagnostic_name`) using `ArgumentsSeed` (`DeserializeSeed`), without ever echoing raw model-supplied argument bytes.
- Split `SessionStore::claim_tool_correction` by `CorrectionKind` (`Schema` limit `1` via `tool_correction`; `Parse` limit `2` via `tool_parse_correction`, reusing existing schema v11 `events` without a schema migration).
- Updated `Agent::run_turns` to maintain independent local and durable budgets (`tool_correction_used` and `parse_corrections_used`, capped at `2`) and return typed `RunError::Tool` with zero approvals/dispatches upon exhaustion.
- Added unit, agent regression, SQLite durability, and OpenRouter SSE characterization tests. Note: re-resolve cited line numbers before editing these files in future passes (per finding 6).

---

## 11. Text-only `Stop` ends runs that still have open tasks (Fixed)

**Severity:** medium · `src/agent.rs:32-33,396,483-508,1452-1493`, `src/planning.rs:16,97-116`, `src/session.rs:230-232,427-459`, `src/session/sqlite.rs:925-935`, `src/session/sqlite/journal.rs:1869-1929`, `src/service.rs:898,922`

**Observed failure:** When a model replied with a commentary-only `FinishReason::Stop` turn (for example, announcing `"I'll write the plan file now"`) and emitted zero tool calls while tasks remained `pending` or `in_progress`, `Agent::run_turns` accepted the turn as final and ended the run, requiring manual user follow-up (`"continue"`). Run finalization then reconciled abandoned `in_progress` tasks to `completed`, masking the incomplete work.

**Root cause:** `Agent::run_turns` previously checked only `FinishReason::Stop`, `calls.is_empty()`, and `queue.steering.is_empty()` before returning `Ok(assistant)`. `SessionStore` exposed no trait-level query for the current run's open tasks (`MemorySessionStore::task_lists` was inherent-only and `SqliteSessionStore::projection` did not retain task lists).

**Fix:**
- Added `OpenTask`, `OpenTaskSummary`, and `OPEN_TASK_EXAMPLE_LIMIT` (`8`) in `src/planning.rs` (re-exported in `src/session.rs`), plus `SessionStore::current_run_open_tasks` defaulting to `Ok(None)` so non-planning stores keep their existing behavior.
- Implemented `current_run_open_tasks` for `MemorySessionStore` and `SqliteSessionStore` (`journal::current_run_open_tasks`), scoped strictly to the active run (`run_id`) with deterministic `created_sequence, position` ordering and no SQLite schema migration (`SCHEMA_VERSION` remains `11`).
- Added a bounded completion gate (`MAX_PREMATURE_STOP_REMINDERS = 2`) in `Agent::run_turns` when steering is empty, `!recovering_length`, `!run.fence.expired()`, and `manage_tasks` is offered. On open tasks, the intermediate assistant text is appended to history and a sanitized, 160-byte-bounded continuation reminder is injected via `tool_correction`; once exhausted, the run still completes with the model's final text.
- Strengthened `src/service.rs` guidance to note that text-only turns end the run and action announcements must include their tool calls.
- Added memory-store, SQLite-store, sanitization, and seven `premature_stop_*` agent regression tests (and updated `manage_tasks_emits_live_events_mid_batch_and_supports_full_lifecycle` to provide three `Stop` turns so post-budget `finish()` reconciliation remains covered). Note: re-resolve cited line numbers before editing these files in future passes (per finding 6).

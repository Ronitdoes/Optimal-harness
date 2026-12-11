# Fix plan: a text-only "Stop" must not end a run that still has open tasks

**Status:** Proposed. No code changes have been made yet.
**Scope:** Agent completion handling, session-store task-state query, service guidance, tests, and documentation.
**Related:** `malformed-tool-argument-json-fix-plan.md` covers a different failure (malformed arguments after the correction budget was spent). This plan covers the separate failure in which the model emitted commentary but **no tool call at all**, and the run ended anyway.

---

## 1. Bug summary

Observed failure, repeated in one session: the user asked for a Markdown plan file. The assistant replied with a one-sentence status message ("I'll write the plan file now" / "Writing the plan file now"), emitted **no tool call**, and the run terminated. The user had to type "continue" / "again u stopped" to resume the work.

Nothing was broken in the file layer. The turn simply ended without the promised tool call, and the harness accepted that ending as a completed run.

---

## 2. Root cause

### 2.1 Any text-only `Stop` turn is accepted as the final answer

The agent loop in `src/agent.rs:474-484` handles a completed model turn as follows:

```rust
FinishReason::Stop if calls.is_empty() => {
    if queue.steering.is_empty() {
        return Ok(assistant);          // run completes here
    }
    store.append(vec![assistant]).await?;
    // ... otherwise loop continues
}
```

The only conditions checked before completing are:

- the finish reason is `Stop`;
- the turn contained no tool calls;
- no user steering is queued.

The loop does **not** check any of the following:

- whether the current run still has open (`pending` / `in_progress`) tasks;
- whether a task list was created for this run at all;
- whether the just-returned text announced an action that was never issued as a tool call ("I'll write the file now");
- whether the model has completed the user's requested work by any structured signal.

So the harness cannot distinguish an intentional final answer from a premature stop after an intention announcement. Both are byte-for-byte identical at this layer: text + `Stop` + no calls + no steering.

### 2.2 The task state that would disambiguate exists — but the agent cannot reach it

The information needed to make that distinction already exists in structured form:

- `TaskStatus` has `Pending` and `InProgress` as open states and `Completed` / `Failed` / `Skipped` as terminal states (`src/planning.rs:39-45`).
- Task lists are scoped to a run: `task_lists.run_id` (`src/session/sqlite/planning.sql:23`), and `TaskList.run_id` (`src/planning.rs:85`).
- The service guidance already tells the model to close every task before its final answer (`src/service.rs:898` and `:922`).

But `SessionStore` (`src/session.rs:95-210`) exposes **no** way for the agent loop to ask "does the current run have open tasks?":

- The trait offers `history()`, `task_start()`, `is_durable()`, and mutation methods such as `apply_task_command`, but no task-state query.
- `MemorySessionStore` does hold `task_lists: Vec<TaskList>` (`src/session.rs:223`), but only behind an inherent `pub fn task_lists()` on the concrete type (`src/session.rs:228`) — invisible through `&mut dyn SessionStore`, which is all `run_turns` receives.
- `SqliteSessionStore`'s projection (`src/session/sqlite/journal.rs:164-169`) retains only `history`, `checkpoint`, and `task_start`. Task lists live in the database tables but are not loaded into the projection the agent reads.

The completion gate therefore cannot be written today without a trait-level query.

### 2.3 Run finalization then masks the premature stop

When a run ends, both stores reconcile abandoned `in_progress` tasks:

- Memory store: `RunStatus::Completed` rewrites `InProgress → Completed` (`src/session.rs:301-309`, comment at `:306-307`).
- SQLite store: `reconcile_planning_on_end` does the same for `Completed` (`src/session/sqlite/journal.rs:1995-1998`).

That reconciliation exists so a finished run's declared steps render as done rather than rewound to "not started" (see `task-list-complete-tick-fix-plan.md`). But in the premature-stop case it has a masking side effect: the step the model never performed is stamped `completed`, so the UI shows a finished run with a finished checklist even though the promised work never happened. Note the asymmetry: only `in_progress` tasks are reconciled; `pending` tasks are left untouched, which makes some premature stops visible and others invisible.

### 2.4 The only existing guard is prose guidance to the model

`src/service.rs:898` instructs the model to move every task to a terminal status before its final answer, and `:922` repeats this for approved-plan execution. The incident occurred despite that guidance being present and being followed in earlier turns of the same session. Prompt text is a useful hint but is not an enforcement mechanism: when the model nevertheless emits a text-only turn, nothing downstream catches it.

---

## 3. Goal and non-goals

### Goal

Before accepting a text-only `Stop` turn as the run's final answer, check whether the **current run** still has open tasks. If it does, append the premature text to history as an intermediate message, remind the model — with a bounded, structured list of the open tasks — to continue with tool calls, and loop. Only when no tasks are open (or the reminder budget is exhausted, or the store cannot report task state) may the run complete on that text.

### Non-goals

- **No prose intent detection.** Do not heuristically parse assistant text for phrases like "I'll do X next" to decide whether a stop was premature. That is brittle, false-positive prone, and unnecessary: structured task state is a reliable signal.
- **No prompt-only fix.** Strengthening the guidance in `src/service.rs` is welcome defense-in-depth (Step 5) but is not the fix; the guidance already existed when the failure occurred.
- **No hard failure on open tasks.** An unconditional refusal to complete would trap runs whose pending tasks are legitimately deferred to a later turn and would discard the model's final text. The gate is a bounded nudge, not a lock.
- **No change to finalization reconciliation in this plan.** The `InProgress → Completed` rewrite on `Completed` runs was a deliberate earlier fix (`task-list-complete-tick-fix-plan.md`). This plan ensures the model gets explicit continuation turns *before* that reconciliation runs. Revisiting the reconciliation semantics themselves is a separate decision, noted in §8.
- **No provider/codec change unless characterization proves one is needed** (Step 6). The visible evidence is a clean text-only `Stop` turn; the defect is in how the agent interprets it.

---

## 4. Implementation steps

### Step 1: Add failing regression tests first

In `tests/agent.rs`, using the existing `Provider`, `Turn`, `PlanningTools`, and `planning_agent` fixtures (see `manage_tasks_emits_live_events_mid_batch_and_supports_full_lifecycle`, `tests/agent.rs:1290`):

1. **Premature stop with an open task continues.**
   - Turn 1: `manage_tasks` create with one `in_progress` task and one `pending` task.
   - Turn 2: text-only `Stop` ("I'll write the file next.").
   - Turn 3: `manage_tasks` update moving both tasks to terminal statuses.
   - Turn 4: text-only `Stop` (final answer).
   - *Today:* the run completes at turn 2 and finalization stamps the `in_progress` task `completed` without the work occurring.
   - *Expected after the fix:* the run continues past turn 2, the update at turn 3 is dispatched, and completion happens at turn 4. Assert the premature text is present in history as an intermediate assistant message, and that the turn-3 request contains the open-task reminder (task descriptions/counts) but the run was not failed.

2. **Pending-only tasks also gate.** Same shape, but the open task is `pending` (never started). Today `pending` is not reconciled away, so the checklist visibly retains it — but the run still ends. After the fix it must gate identically.

3. **All-terminal tasks do not gate.** Create a list, mark every task terminal, then a text-only `Stop` completes immediately with no extra provider request. (Guards against over-gating.)

4. **No task list: behavior unchanged.** A text-only `Stop` with no `manage_tasks` list in the run completes in one turn, exactly as today. The existing agent tests are the regression net here.

5. **Repeated premature stops are bounded.** Create an open task, then have the provider return text-only `Stop` repeatedly. After the agreed reminder budget (Step 4: 2 reminders) is exhausted, the run must terminate with the model's text rather than loop forever. Assert a finite provider-request count and `RunState::Completed`.

6. **Steering still supersedes.** Queue steering while the premature text streams in; the existing supersede behavior (append text, continue, no duplicate append, no double reminder) must be preserved.

7. **No-tools turns are not gated.** During length recovery (`recovering_length` is true, `offered_tools` is empty), a text `Stop` follows the existing path. The model has no `manage_tasks` available in that turn, so gating there could deadlock the recovery flow.

### Step 2: Add a current-run open-task query to `SessionStore`

In `src/session.rs`, next to `TaskList`'s existing types in `src/planning.rs`, add a small summary type, for example:

```rust
pub struct OpenTask {
    pub status: TaskStatus,       // Pending or InProgress only
    pub description: String,      // already bounded by task-creation validation
}

pub struct OpenTaskSummary {
    pub pending: usize,
    pub in_progress: usize,
    pub examples: Vec<OpenTask>,  // capped, deterministic order
}

impl OpenTaskSummary {
    pub fn total(&self) -> usize { self.pending + self.in_progress }
}
```

Add a trait method with a default that preserves today's behavior for stores without planning support:

```rust
fn current_run_open_tasks(
    &mut self,
) -> BoxFuture<'_, StoreResult<Option<OpenTaskSummary>>> {
    Box::pin(async { Ok(None) })
}
```

`None` means "unknown / not applicable — do not gate." This keeps the CLI demo store, probe fixtures, and any non-planning store behaving exactly as they do now.

### Step 3: Implement the query for both stores

**Memory store** (`src/session.rs`, `MemorySessionStore`):

- Filter `self.task_lists` to `list.run_id == self.run_id` (the current run only).
- Count tasks in `Pending` and `InProgress`; collect up to 8 examples in list/task order.
- Tasks belonging to earlier runs must never be counted (see Risks).

**SQLite store** (`src/session/sqlite.rs` wrapper + a new journal query in `src/session/sqlite/journal.rs`):

- If there is no current run (`self.run` is `None`), return `Ok(None)` rather than erroring — the gate runs inside an active run, but the query should stay total.
- Counts: `SELECT ti.status, COUNT(*) FROM task_lists tl JOIN task_items ti ON ti.branch_id = tl.branch_id AND ti.list_id = tl.id WHERE tl.branch_id = ?1 AND tl.run_id = ?2 AND ti.status IN ('pending','in_progress') GROUP BY ti.status`.
- Examples: same join, `ORDER BY tl.created_sequence ASC, ti.position ASC LIMIT 8`.
- No schema change: `task_lists` / `task_items` already exist (`src/session/sqlite/planning.sql:19-47`) and `SCHEMA_VERSION` stays 10.

Add store-level tests beside the existing ones (`src/session/sqlite/journal/tests.rs`, and the memory-store tests in `src/session.rs`):

- counts reflect `pending` vs `in_progress` separately;
- terminal tasks (`completed`/`failed`/`skipped`) are excluded;
- a list created by a previous run is ignored by the next run;
- examples are capped and stably ordered;
- after `manage_tasks` updates a task to a terminal status, the count drops accordingly.

### Step 4: Add the completion gate to `run_turns`

In `src/agent.rs`, restructure the `FinishReason::Stop if calls.is_empty()` arm (`:475-484`) so that, when the steering queue is empty, the run first asks the store for open tasks of the current run:

- **No summary (`None`), zero open tasks, tools not offered this turn, or `recovering_length`:** return `Ok(assistant)` exactly as today.
- **Open tasks remain and reminder budget remains:** append the premature `assistant` message to the store (mirroring the existing steering branch, so history stays coherent and the model can see what it said), set a one-turn continuation instruction, increment the local reminder counter, and `continue`.
- **Open tasks remain but budget is exhausted:** return `Ok(assistant)` (the model's final text is preserved; see Non-goals on hard failure).

Details:

- Add a local `premature_stop_reminders_used: usize` beside the existing `tool_correction_used` / `length_recovery_used` locals (`src/agent.rs:386-389`), capped at **2** per `run_turns` invocation. The cap is what makes the repeated-stop test (Step 1.5) terminate.
- Plumb the continuation instruction through the same one-turn mechanism as `tool_correction` (`src/agent.rs:431-438`), with parse/schema corrections keeping their existing precedence. Suggested wording (no raw task payloads beyond the bounded examples from Step 3):

  > Your previous response ended with text only and no tool calls, so the run has not finished. The current run still has {total} open task(s) ({pending} pending, {in_progress} in progress): {examples}. Continue now: if your next step is an action, emit it as a tool call in your next response instead of only announcing it. When a task is done, move it to a terminal status (`completed`, `failed`, or `skipped`); if a task is blocked, mark it `failed`/`skipped` with a reason or use `ask_user`. Only then give your final answer.

- Sanitize example descriptions before embedding them (replace control characters; truncate each to a small char-boundary-safe prefix such as 160 bytes). Task creation already bounds descriptions (`MAX_TASK_DESCRIPTION_BYTES`, `src/planning.rs:13`), but the prompt builder should not rely on every store having enforced it.
- Keep the gate after the steering check in program order: if steering is queued, the existing append-and-continue path already runs a new turn, and the gate simply applies on that next turn if needed. This avoids double-appending the assistant message.

### Step 5: Strengthen service guidance (defense in depth, not the fix)

In `src/service.rs` (the guidance strings around `:898` and `:922`), add one explicit sentence so the model's operating rules match the enforced behavior:

> A text-only response ends the run. If you announce a next action, include the corresponding tool call in the same response; never send an announcement-only message as a substitute for the tool call.

This is cheap and aligns expectations, but the plan's acceptance does not depend on it — Step 6's tests must pass against a fixture model that ignores prose guidance entirely.

### Step 6: Characterize the provider boundary

Before/while implementing, pin down with existing transport fixtures (`src/providers/transport_tests.rs`, `with_arguments` / `Reply::sse`) that a clean text-only `Stop` stream is delivered as `FinishReason::Stop` with zero tool calls, and that the agent — not the codec — owns the decision made from it. The goal is to confirm there is no dropped `ToolCallStarted`/`ToolArgumentsDelta` fragment in `src/providers/codec.rs` or `src/providers/chat.rs` that would make this an accumulation bug instead.

- If characterization shows clean delivery, make **no** provider change; the agent gate is the fix.
- If it ever shows lost/duplicated fragments on a clean EOF, fix accumulation there as a separate change rather than widening retries in the agent.

No raw-argument or raw-text logging should be added for triage beyond what already exists in `model_attempt` records.

### Step 7: Documentation

- `docs/architecture.md:22` states the engine limits turns/tool calls/output/time/context. Add the completion gate to that list (e.g. "a text-only final answer is deferred while the current run has open tasks, up to a bounded number of reminders").
- `docs/phase-1.md`: note the premature-stop reminder behavior next to the existing correction-attempt paragraph.
- Append a finding to `docs/harness-audit-open-issues.md` recording the symptom (announcement-only turn ends the run; user must say "continue"), the root cause (Step 2.1–2.3 above), the fix, and verification results — re-resolving cited line numbers at implementation time, per that file's finding 6 guidance.

---

## 5. Files to change

| File | Change |
|---|---|
| `src/session.rs` | `OpenTask` / `OpenTaskSummary` types; `SessionStore::current_run_open_tasks` default `None`; memory-store implementation + tests |
| `src/planning.rs` | Host the summary types (or re-export from `session.rs`); no behavior change |
| `src/session/sqlite.rs` | Forward the query to the journal layer |
| `src/session/sqlite/journal.rs` (+ tests) | Current-run open-task count/examples query; store-level coverage |
| `src/agent.rs` | Completion gate in the `Stop` arm; reminder counter (cap 2); continuation instruction plumbing |
| `src/service.rs` | One guidance sentence: text-only ends the run; announcements must carry their tool call |
| `tests/agent.rs` | Seven scenarios from Step 1 (continue, pending-only, all-terminal, no-list, bounded repeats, steering, no-tools recovery) |
| `src/providers/transport_tests.rs` | Characterization test only if Step 6 finds it missing; otherwise no change |
| `docs/architecture.md`, `docs/phase-1.md`, `docs/harness-audit-open-issues.md` | Document the gate; record the finding |

No changes to `Cargo.toml`, schema SQL, or `SCHEMA_VERSION` (stays 10). The trait default keeps every non-planning store source-compatible.

---

## 6. Verification

Focused tests first:

```powershell
cargo test --locked --offline --test agent premature_stop
cargo test --locked --offline --test agent manage_tasks_emits_live_events_mid_batch_and_supports_full_lifecycle
cargo test --locked --offline --lib current_run_open_tasks
cargo test --locked --offline --lib tools::
```

Then the full native gates (warm the build, run service and desktop suites separately, as in `docs/phases.md`):

```powershell
cargo test --locked --offline --features desktop --all-targets --no-run
cargo test --locked --offline --features service --all-targets -- --test-threads=1
cargo test --locked --offline --features desktop --all-targets -- --test-threads=1
cargo clippy --locked --offline --all-targets --features desktop -- -D warnings
cargo fmt --all -- --check
cargo run --locked --offline --no-default-features -- demo
```

Manual smoke (deterministic demo provider cannot reproduce the incident, so acceptance rests on the fixture tests): in the desktop build, run a multi-step task with a task list, confirm the checklist updates live, and confirm a normal final answer still completes the run without extra turns.

Do not use a live model as the acceptance test: whether it emits an announcement-only turn is nondeterministic.

---

## 7. Acceptance criteria

- The incident scenario recovers without user intervention: a text-only turn that leaves current-run tasks open is followed by a reminder turn in which the model can issue the promised tool call.
- The reminder fires for both `pending` and `in_progress` tasks, and only for tasks belonging to the current run.
- Runs with no task list, all-terminal task lists, unavailable tools, or length recovery behave exactly as today.
- A model that keeps stopping still terminates: at most 2 reminders, then its text is accepted as the final answer.
- The premature text remains in history as an intermediate assistant message; no duplicate append occurs when steering is also queued.
- Existing behavior is preserved: steering supersede (`tests/agent.rs:719`), length recovery, tool-correction limits, cancellation reconciliation (cancelled runs still mark abandoned `in_progress` tasks `failed`), and the `manage_tasks` lifecycle test.
- No schema migration; older journals remain replayable.

---

## 8. Risks and mitigations

- **Intentional stops with deferred tasks.** A user may legitimately want to end a turn with tasks pending for later. The gate costs at most 2 extra model turns, and the reminder explicitly permits marking tasks `skipped`/`failed` or asking the user — but it cannot be dismissed silently. This is the intended trade: the incident showed silent acceptance is worse.
- **Tasks from earlier runs.** Filtering by current `run_id` (Step 3) is essential; without it, a leftover pending task from a previous turn would trap every later run. Store tests must cover this.
- **Stores that return `None`.** Behavior is unchanged there by design. The desktop/SQLite path — the one that exhibited the bug — implements the query.
- **Reminder counter resets on resume.** The counter is local to one `run_turns` invocation. A run cancelled during a reminder turn and later resumed gets a fresh budget. Acceptable for this fix (cancellation is user-controlled); if it ever matters, the same durable-claim pattern as `claim_tool_correction` can persist the count without a schema change.
- **Masking reconciliation remains.** After the reminder budget is exhausted, finalization still stamps `in_progress → completed` on a `Completed` run. This plan deliberately does not reopen that earlier decision; it ensures the model was explicitly told, twice, that work remained before that stamp can occur.
- **Extra query cost.** One indexed count query per text-only turn — negligible against a model round-trip, and only on turns the gate examines.

---

## 9. Alternatives considered

- **Prompt-only hardening** (Step 5 alone): rejected as the sole fix. The guidance already existed and the failure occurred anyway; prose is not enforcement.
- **Hard-fail the run when tasks remain open:** rejected. It would discard the model's final text, punish legitimate deferrals, and convert a recoverable slip into a failed run — the same class of overreaction as the malformed-JSON bug in the sibling plan.
- **UI warning only** ("run ended with open tasks"): surfaces the problem but does not recover the run; the user still has to intervene, which is the reported pain.
- **Prose intent detection** ("I'll … next" ⇒ not finished): rejected as brittle and unnecessary given structured task state.

# Investigation: assistant stops mid-work with a text-only turn

**Date:** 2026-12-11 (session date as reported by the user)
**Severity:** Medium — user must repeatedly type “continue”; work appears to stall
**Status:** Root-cause hypothesis identified in code; regression of / incomplete fix for
issue #11 in `docs/harness-audit-open-issues.md` (“Text-only `Stop` ends runs that still
have open tasks”, marked Fixed) and `premature-stop-before-tool-call-fix-plan.md`
**Related original request:** the full harness audit this session was in the middle of
when the stops occurred (scope: full engine, re-verify prior findings #1–11, full native
verification, report to a repo `.md` file). That audit is deferred until this is filed.

---

## 1. What the user observes

Across one long audit session the assistant repeatedly ended its turn after a single
sentence announcing the next step, with no tool call, no question, and no delivered
result. Four occurrences in the visible transcript:

| # | Point in session | Last assistant output before stopping | What was still unfinished |
|---|---|---|---|
| 1 | After the initial inventory + searches (agent/workspace structure, ~250 tests located, prior audit doc read) | “Found a prior audit doc — now cross-checking it against the current architecture and code.” | Everything: no audit plan submitted, no report written |
| 2 | After `ask_user` was answered and a few more reads/searches ran | “Test surface is extensive inline — now checking whether “harness” means just the CLI layer or the full engine…” | Audit plan itself |
| 3 | After a shell inspection command was denied in plan mode | “Shell checks are unavailable in plan mode — switching to targeted code searches…” | Audit plan itself |
| 4 | After “continue” / “why did u stop” / “again u stopped” prompts, each followed by one tool batch | A one-line “now checking …” sentence, then silence | Audit plan, then this file |

Each time, work resumed only because the user typed a follow-up prompt. This is the
exact failure signature described in `premature-stop-before-tool-call-fix-plan.md` §1:
“the assistant replied with a one-sentence status message … emitted **no tool call**,
and the run terminated. The user had to type ‘continue’ to resume the work.”

---

## 2. Code path that ends a run like this

`src/agent.rs`, `run_turns`, the `FinishReason::Stop` arm (lines 482–507):

```rust
FinishReason::Stop if calls.is_empty() => {
    if !queue.steering.is_empty() { /* append, continue */ }
    if !recovering_length
        && !run.fence.expired()
        && offered_tools.iter().any(|tool| tool.name == MANAGE_TASKS_TOOL)
        && premature_stop_reminders_used < MAX_PREMATURE_STOP_REMINDERS   // = 2, line 32
        && let Some(summary) = store.current_run_open_tasks().await?
        && summary.total() > 0
    {
        premature_stop_reminders_used += 1;
        store.append(vec![assistant]).await?;
        tool_correction = Some(premature_stop_instruction(&summary));
        continue;                       // <-- the rescue path
    }
    return Ok(assistant);               // <-- line 506: run ends, text delivered as final answer
}
```

A text-only `Stop` turn is accepted as the run’s final answer unless **every**
condition in that `&&` chain holds. The chain has six conjuncts; failure of any one
silently falls through to `return Ok(assistant)`:

1. `!recovering_length` — previous turn did not hit the output limit;
2. `!run.fence.expired()` — wall-clock deadline not reached;
3. `manage_tasks` was among the tools offered on that turn;
4. Reminder budget not exhausted (`MAX_PREMATURE_STOP_REMINDERS = 2`, line 32;
   counter initialised per run at line 396);
5. `store.current_run_open_tasks()` returns `Some(..)` (default trait impl returns
   `None` — `src/session.rs:230-232`);
6. That summary’s `total() > 0` (pending + in-progress, `src/planning.rs:113-115`).

No condition is logged. When the gate does not rescue the run there is no journal
event, metric, or diagnostic saying *which* conjunct failed — which is why this
regression is hard to confirm from outside the session database (see §5).

---

## 3. Most likely cause in this session: the gate only sees the *current* run’s tasks

Both store implementations scope the open-task query strictly to the active run:

- SQLite (`src/session/sqlite/journal.rs:1869-1928`): returns `None` unless the run’s
  status is `"active"` (lines 1875–1878), then counts only rows with
  `tl.run_id = ?2` for the current run (lines 1886, 1908).
- Memory store (`src/session.rs:427-456`): same shape — `if !self.active_run { None }`
  (line 429) and `.filter(|list| list.run_id == self.run_id)` (line 436).

Task lists, however, are **not** current-run-scoped anywhere else in the product:

- `resolve_target_list_id` (`src/session/sqlite/journal.rs:1930-1957`) explicitly
  allows modifying an earlier run’s list once that run is no longer active
  (lines 1939–1941), with the comment “An earlier turn’s list is a historical record
  the model may still need to correct.”
- The task-list-complete-tick fix (`task-list-complete-tick-fix-plan.md` §2.4) made the
  same cross-run decision deliberately.

So the normal long-session shape defeats the gate:

1. Run 1: model creates a task list (`manage_tasks`, run-scoped) and works.
2. Model emits a text-only `Stop` — first time, the gate may rescue it (budget 2).
3. User types “continue” / “why did u stop” → new run, new `run_id`. The still-open
   list belongs to run 1.
4. Model emits another text-only `Stop`. `current_run_open_tasks()` now returns
   `Some(summary)` with `total() == 0` — or `None` if queried between runs — because
   run 1’s open tasks are invisible to it.
5. Conjunct 6 fails → line 506 → run ends. Repeat indefinitely.

That matches this transcript precisely: stops #1–#4 happened *across separate user
prompts*, i.e. across separate runs, with the session’s task list created in the
first run. It also matches the original incident in
`premature-stop-before-tool-call-fix-plan.md`, where “again u stopped” was the user’s
retry prompt — again a new run whose gate cannot see the prior run’s tasks.

**Confidence:** high that this scoping is a real bypass (provable from code alone);
medium-high that it is the bypass that fired here (see §5 for what could not be
checked).

### Secondary bypasses worth fixing at the same time

- **Budget exhaustion is silent and by-design ends the run.** After 2 reminders in
  one run (line 497), the third premature stop is accepted with no warning to the
  user that tasks remain open. In a long single run (one big audit prompt), stops
  #1–#3 can all occur inside run 1 and exhaust the budget directly.
- **`manage_tasks` offer check (conjunct 3).** The service always injects
  `manage_tasks` (`src/service/backend.rs:287-308`, `with_harness_tools`), so desktop
  runs normally pass. The CLI harness paths (`src/harness.rs` chat/workspace-chat)
  build their own tool sets; any path that does not offer `manage_tasks` disables
  the gate entirely, with the same silent fall-through.
- **Unsupported-store default (conjunct 5).** Any `SessionStore` that does not
  override `current_run_open_tasks` gets `Ok(None)` (`src/session.rs:230-232`) and
  the gate never fires. A `None` result currently conflates “no planning state”,
  “no active run”, and “store can’t answer” — the gate treats all three as “safe to
  stop”.
- **Masking on run end.** `MemorySessionStore::finish` (`src/session.rs:325-328`) and
  the SQLite reconciler map a leftover `in_progress` task on a `Completed` run to
  `Completed`. For a premature stop this stamps never-done work as ticked if it was
  `in_progress` (while `pending` tasks stay visibly open) — the asymmetry already
  noted in `premature-stop-before-tool-call-fix-plan.md` §2.3. It makes some
  occurrences invisible in the UI.

---

## 4. Why the previous “fix” (issue #11) did not hold

Issue #11 is recorded as Fixed in `docs/harness-audit-open-issues.md`, and the fix
plan’s core mechanism is present in code (`premature_stop_instruction`,
`src/agent.rs:1465-1493`; `OpenTaskSummary`, `src/planning.rs:104-116`; both store
implementations; budget constants at `src/agent.rs:31-33`). The gap is in the plan’s
own framing, reproduced in the implementation: §3 of
`premature-stop-before-tool-call-fix-plan.md` defines the trigger as “the **current
run** still has open tasks”. A task list is same-run only in the single-prompt case;
in multi-turn sessions — the common case, and the case in both recorded incidents —
open tasks live on earlier runs by design. Test coverage reflects the same framing:
there are unit tests for the instruction formatter (`src/agent.rs:1573`) and for the
two `current_run_open_tasks` implementations counting/filtering within a run
(`src/session.rs:535`, `src/session/sqlite/journal/tests.rs:1254`), but nothing
exercises a text-only `Stop` in a run whose open tasks belong to a *previous* run.

Note on scope of this investigation: the task tracker used to run *this* session is
the host’s `manage_tasks` tool, not the product’s internal `manage_tasks` tool; the
product-side analysis above therefore rests on the transcript shape plus code
inspection, not on reading this session’s SQLite state (which was not available to
inspect). The code-level bypass in §3 stands regardless.

---

## 5. What could not be verified from here

- The session database / journal for this conversation was not readable in this
  environment, so it cannot be confirmed which conjunct failed on each stop
  (§3 is the best-supported explanation; budget exhaustion within run 1 is the
  main alternative for the earliest stops).
- There is no structured log of gate evaluations, so even with the DB, the failed
  conjunct would have to be inferred. Adding that logging is part of the fix (§6).
- `git_status` was denied in this environment, so no claim is made about which
  commit this session ran.

---

## 6. Recommended fix

In priority order:

1. **Widen the open-task query beyond the current run.** The gate should ask “does
   this branch/session have open tasks the user is still waiting on?”, e.g. open
   tasks on the branch’s latest task list(s) regardless of owning run, while still
   ignoring lists from terminal runs that were explicitly closed out. Keep the
   reminder instruction bounded/sanitised as today (`src/agent.rs:1455-1493`).
   Both stores must stay in parity (memory + SQLite), as §4 of
   `task-list-complete-tick-fix-plan.md` already warns for sibling logic.
2. **Make gate failure observable.** Record a journal event (or startup-log entry)
   when a text-only `Stop` is accepted *despite* the rescue conditions being
   evaluated — including which condition(s) failed and the open-task total seen.
   `None` from the store should be distinguished from “zero open tasks”.
3. **Don’t silently accept the final premature stop.** When the reminder budget is
   exhausted with tasks still open, either raise the budget, or complete the run
   with a status/message that visibly says work remains open (instead of a plain
   `Ok(assistant)`), so the UI does not present a stall as a finished answer.
4. **Stop masking.** On `Completed`, only reconcile `in_progress → completed` when
   the run actually finished its declared work; a run ended by an accepted
   premature stop should leave tasks open (or mark them failed with a
   premature-stop reason) rather than ticking them.

### Regression tests to add

- Agent-level (in `tests/agent.rs`, using existing fixtures): run 1 creates tasks
  and stops prematurely; run 2 (same store/branch) emits text-only `Stop` with
  run-1 tasks still open → expect a reminder turn and `continue`, not `Ok`.
- Same, with the open list owned by a previous *user turn* in the SQLite store
  (covers `journal.rs:1869` scoping directly).
- Budget-exhaustion case: reminder budget spent + tasks open → run ends with the
  new visible “work remains” outcome, zero dispatches from the rejected turns.
- Store returning `None` (unsupported/default) → behaviour is explicit and tested,
  not an accidental pass-through.

### Acceptance criteria

- Replaying this session’s shape (create tasks → text-only stop → user “continue”
  → text-only stop) does not end the run while tasks remain open, up to the
  reminder budget, and any budget-exhausted ending tells the user tasks remain.
- `cargo test --locked --offline --features service --all-targets` and the desktop
  suite pass (per `docs/phases.md` native verification), including the new
  cross-run tests above.
- Gate evaluations are visible in the journal/logs for the next occurrence.

---

## 7. Relation to the pending full harness audit

The deep audit the user requested (full engine scope, re-verify issues #1–11, full
native verification, repo-file report) had reached evidence-gathering when this
bug interrupted it four times. Issue #11 should be **reopened** with this file as
evidence, and the cross-run scoping finding (§3) added to its scope before the
audit resumes — the audit’s own execution is currently the best reproduction.

# Fix plan: completed runs must not un-tick `in_progress` tasks

**For:** an external coding agent working in this repo (`D:\projects\OPTIMAL`)  
**Status at hand-off:** core code changes are already applied in the working tree and the focused tests pass. Your job is to (a) verify nothing else broke, (b) finish the remaining checks, and (c) confirm the behaviour end-to-end. If you are starting from a clean checkout instead, apply the changes in §3 exactly as written.

> ⚠️ The working tree contains **many unrelated uncommitted changes** (35 files). Do **not** `git add -A` / commit blindly. Only the files listed in §3 belong to this fix. Everything else is pre-existing work by someone else.

---

## 1. The bug

In the desktop UI, a task list created with `manage_tasks` showed its last item as an **unticked hollow circle** even though the run had finished successfully. Two independent defects cause this:

### Defect A — a completed run rewinds its own work to `pending`

When a run ends, any task still marked `in_progress` is "reconciled":

| Location | Original code |
|---|---|
| `src/session/sqlite/journal.rs` — `reconcile_planning_on_end` | `RunStatus::Completed => (TaskStatus::Pending, None)` |
| `src/session.rs` — `MemorySessionStore::finish` | `RunStatus::Completed => task.status = TaskStatus::Pending` |

`Pending` renders as a hollow circle (`src/bin/desktop_ui/planning.rs`: `TaskStatus::Pending => icon(CIRCLE, …)`), while `Completed` renders as `CIRCLE_CHECK` (the tick). So a **successful** run silently downgraded work the model had declared underway back to "not started". Every other terminal run status maps to `Failed` with a reason; `Completed` was the only one regressing to a non-terminal status.

### Defect B — a finished list cannot be corrected afterwards

Both task-list resolvers rejected any list whose `run_id` differed from the active run:

| Location | Original guard |
|---|---|
| `src/session/sqlite/journal.rs` — `resolve_target_list_id` | `Some(_) => Err("task list belongs to another turn and cannot be modified")` |
| `src/planning.rs` — `target_list_mut` | `if list.run_id != run_id { Err("…belongs to an earlier turn…") }` |

So after the run ended, the model could not fix the stale status — the update failed with *"task list belongs to another turn and cannot be modified"*. This was reproduced live in the harness itself (its own task tracker hit the same error across a turn boundary).

### Contributing factor — guidance never told the model to close out

`src/service.rs` guidance told the model to update statuses *"as you work"* but never to move every task to a terminal status before the final answer, so lists routinely ended with an orphaned `in_progress` item for Defect A to rewind.

---

## 2. Decisions already taken (do not re-litigate)

1. **Fix both defects.**
2. **Completed-run semantics:** a leftover `in_progress` task on a *successful* run becomes `completed` (not a new terminal status — no schema migration needed; `completed` is already in the `CHECK` constraint in `src/session/sqlite/planning.sql`).
3. **Add pre-finish close-out guidance** to `src/service.rs` (both the general and approved-plan branches).
4. **Ownership stays protected only while the owning run is active.** A finished/failed run's list is a historical record that must remain correctable. The error strings for the still-forbidden case are preserved verbatim.

Trade-off accepted: marking `in_progress → completed` at successful run end is an inference (the final answer implies the declared steps finished). A step the model forgot to mark `failed` will be ticked. The guidance change (item 3) reduces how often this inference is needed.

---

## 3. Changes

### 3.1 SQLite reconcile — `src/session/sqlite/journal.rs`

In `reconcile_planning_on_end`, change:

```rust
RunStatus::Completed => (TaskStatus::Pending, None),
```

to:

```rust
// A run that reached a final answer closes out its own declared steps
// instead of rewinding them to `pending`, which renders as "not started".
RunStatus::Completed => (TaskStatus::Completed, None),
```

All other arms (`Cancelled`, `Interrupted`, `Failed`, `Truncated`, `LimitReached`) stay `Failed` with their existing reasons. The surrounding `UPDATE task_items … WHERE status = 'in_progress'`, the `last_sequence` bump, and the `task_list_updated` journal event already fire, so the desktop UI picks the change up via the existing `Frame::Durable { kind == "task_list_updated" }` handling in `src/bin/desktop_ui/history.rs`. **No UI/renderer change is needed.**

### 3.2 Memory store reconcile — `src/session.rs`

In `MemorySessionStore::finish`, the identical mapping:

```rust
RunStatus::Completed => {
    // Close out the run's own declared steps rather than
    // rewinding them to `pending` ("not started").
    task.status = crate::planning::TaskStatus::Completed;
}
```

(was `TaskStatus::Pending`). Keep the two stores in parity — divergence here fails silently.

### 3.3 Narrowed cross-turn ownership — SQLite

`src/session/sqlite/journal.rs`, in `resolve_target_list_id`, add an arm **before** the blanket rejection:

```rust
Some(owner_run) if owner_run == run.id => Ok(id.to_owned()),
// An earlier turn's list is a historical record the model may still need to
// correct. It stays protected only while its own run is still the active one.
Some(owner_run) if !owning_run_is_active(db, owner_run)? => Ok(id.to_owned()),
Some(_) => Err(error("task list belongs to another turn and cannot be modified")),
None => Err(error("task list was not found")),
```

Add the helper immediately after `resolve_target_list_id`:

```rust
fn owning_run_is_active(db: &Connection, run_id: i64) -> Result<bool> {
    let status: Option<String> = db
        .query_row("SELECT status FROM runs WHERE id = ?1", [run_id], |row| {
            row.get(0)
        })
        .optional()?;
    Ok(status.as_deref() == Some("active"))
}
```

Notes:
- `runs.status` is inserted as `'active'` in `begin` (`journal.rs`) and rewritten by `end()`, so this reads the right column.
- The `None` (implicit "latest list in this run") branch is unchanged.
- Keep the error string **exactly** `"task list belongs to another turn and cannot be modified"` for the still-active-owner case.

### 3.4 Narrowed cross-turn ownership — memory path

`src/planning.rs`, `target_list_mut`. The memory store serves one run at a time and records no run statuses, so "owning run ended" is equivalent to "smaller `run_id`":

```rust
// An earlier turn's list is a historical record the model may still need to
// correct. The memory store serves one run at a time, so a smaller `run_id`
// always means that run has ended; only a later turn's list is out of reach.
if list.run_id > run_id {
    return Err(format!(
        "task list `{id}` belongs to a later turn and cannot be modified"
    ));
}
```

(was `list.run_id != run_id` with "belongs to an earlier turn").

Update the existing unit test in `src/planning.rs` (the "Stale turn isolation" block, ~line 850) to assert the narrowed rule:
- a **later** turn (run 9) mutating run 10's list still errors;
- run 11 **correcting** run 10's finished list succeeds (`TaskCommand::Update` → `completed`).

### 3.5 Guidance — `src/service.rs`

Two string edits (both inside `concat!`/`format!` literals — append to the existing sentence, don't add new string fragments):

1. General guidance (~line 889), after *"…as you work."*:
   > `Before writing your final answer, move every remaining task to a terminal status (completed, failed, or skipped) instead of leaving it in_progress.`

2. Approved-plan instruction (~line 913), after *"…updated in real time."*:
   > `Before writing your final answer, close every remaining task with a terminal status: completed, failed, or skipped.`

⚠️ Editing tip: these lines contain escaped quotes/backslashes that make whole-line matching brittle. Anchor your edit on a quote-free substring (e.g. `` skipped`) as you work. `` / `updated in real time.`) and extend that sentence in place.

### 3.6 Tests

Add/keep these four:

1. **SQLite completed-run reconcile** — `src/session/sqlite/journal/tests.rs`:
   `completed_run_closes_its_own_in_progress_tasks`
   Creates `[completed, in_progress, pending]`, finishes with `RunStatus::Completed` + `answer()`, asserts via `db.history(...)` that the middle task is `Completed` with `failure_reason.is_none()`, the pending one stays `Pending`.
   (Helper `answer()` and `spec()` already exist in that file; the test is `#[cfg(feature = "service")]`.)

2. **SQLite cross-turn correction** — same file:
   `a_later_run_can_correct_a_finished_runs_task_list`
   Run 1 creates + completes a list; run 2 (`begin` again on the same branch) updates it by explicit `list_id` and expects success.

3. **Memory-store parity** — `src/session.rs` (new `#[cfg(test)] mod tests` at end of file):
   `completed_run_closes_its_own_in_progress_tasks_in_memory`
   `MemorySessionStore::default()` → `begin(spec, false)` → `apply_task_command(Create{…})` → `finish(Completed, Some(assistant msg))` → assert middle task `Completed`, no failure reason, pending unchanged.

4. **Existing tests that must keep passing unchanged:**
   - `interrupted_and_cancelled_runs_reconcile_active_tasks_and_draft_plans` (cancelled path still `Failed`; **crash-recovery assertion** — `tasks[0].status == Failed` after `Interrupted` recovery — must not be "fixed" to completed).
   - The `src/planning.rs` task-command test, updated per §3.4.

---

## 4. Verification checklist

Run in order; report any failure verbatim rather than paraphrasing:

```powershell
# 1. Compiles (all targets, service feature)
cargo check --locked --offline --features service --all-targets

# 2. Focused journal + planning tests
cargo test --locked --offline --features service --lib journal::tests
cargo test --locked --offline --features service --lib completed_run_closes

# 3. Full lib suite for the service feature
cargo test --locked --offline --features service --lib

# 4. Offline baseline (no features)
cargo test --locked --offline --no-default-features

# 5. Desktop compile + strict clippy (the repo's gate)
cargo test --locked --offline --features desktop --all-targets -- --test-threads=1
cargo clippy --locked --offline --all-targets --features desktop -- -D warnings
```

Expected results:
- Step 2: both new tests pass (`completed_run_closes_its_own_in_progress_tasks`, `a_later_run_can_correct_a_finished_runs_task_list`), plus the memory parity test in step 3.
- The crash-recovery test still ends with `Failed` (recovery uses `RunStatus::Interrupted`, untouched by this change).
- No `CHECK` constraint violation anywhere (proving no schema migration was needed).

### Manual UI check (required — this is a UI-visible behaviour)

```powershell
cargo build --locked --features desktop --bins
.\target\debug\optimal-desktop.exe
```

1. Give the agent a multi-step task that uses `manage_tasks`; let it reach a final answer with one item still `in_progress`. → The card must show a **tick**, not a hollow circle.
2. In a follow-up turn, ask it to correct a status on that same list. → The update must be **accepted**, not rejected with "belongs to another turn".

---

## 5. Current state at hand-off (what's already done)

Already applied and confirmed passing:
- §3.1, §3.2, §3.3, §3.4 (code + `planning.rs` test update), §3.5 (both guidance strings).
- Tests in §3.6 items 1–3 written.
- `cargo check --features service --all-targets` — clean.
- `cargo test --features service --lib journal::tests` — **12 passed**, including both new SQLite tests and the unchanged recovery test.
- `cargo test --features service --lib completed_run_closes` — **2 passed** (SQLite + memory parity).

Still outstanding (your §4 checklist):
- Full `--features service` lib suite, `--no-default-features` baseline, desktop tests, strict clippy.
- The manual desktop UI check.

Files touched by this fix (scope your review/commit to these):

```
src/planning.rs
src/session.rs
src/session/sqlite/journal.rs
src/session/sqlite/journal/tests.rs
src/service.rs        (only the two guidance lines — see §3.5; this file also has unrelated changes)
```

> Note: `src/service.rs` and `src/session/sqlite/journal.rs` also contain unrelated in-progress changes in the working tree (planning-mode plumbing, `latest_run_spec`, etc.). Review those hunks separately; only the hunks described in §3.3/§3.5 are part of this fix.

---

## 6. Out of scope

- No new `TaskStatus` variant and no `planning.sql` migration.
- No renderer changes in `src/bin/desktop_ui/planning.rs` (`Completed` already renders the tick).
- No changes to planner/plan-mode flows, approvals, or provider code.
- The harness's own cross-turn task-list freezing (the tracker rejecting updates after a turn boundary) is the *same class* of bug; §3.3/§3.4 fix it for task lists owned by finished runs. If your agent's tracker has an equivalent rule, apply the same narrowing there.

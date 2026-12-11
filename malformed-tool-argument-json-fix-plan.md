# Fix plan: malformed tool-argument JSON must not abort a run after the correction budget is spent

**Status:** Proposed. No code changes have been made yet.
**Scope:** Agent tool-call validation, correction budgeting, durable session journal, tests, and two documentation files.

---

## 1. Bug summary

Observed failure:

```text
Tool `read_file` rejected: tool arguments must be a valid JSON object with unique keys
```

`read_file` was legitimately offered in Plan mode, so this was not a tool-availability problem. The model emitted a tool call whose `arguments` string was not a parseable JSON object. Instead of asking the model to correct that batch and continue, the harness failed the entire run and dispatched nothing from the rejected batch.

---

## 2. Root cause

### 2.1 Validation collapses every parse failure into one bare error

`ToolDefinition::validate` in `src/tools.rs:206-215` parses the streamed argument string and validates the resulting closed object. Parse failures, non-object top-level values, trailing data, and duplicate keys are all converted to the unit variant `ToolError::InvalidJson` at `src/tools.rs:273`.

The underlying `serde_json::Error` is discarded at `src/tools.rs:208` using `map_err(|_| ...)`. The resulting message therefore provides no line, column, duplicate-key name, or other actionable detail.

### 2.2 The agent permits only one schema correction per run

In `run_turns`, a `RunError::Tool` returned by `bind_calls` enters the correction path only when both conditions hold at `src/agent.rs:506-507`:

```rust
!tool_correction_used && store.claim_tool_correction().await?
```

If either condition is false, execution reaches `Err(error) => return Err(error)` at `src/agent.rs:518`. The run then fails, the banner is produced from `RunError::Tool` at `src/agent.rs:112`, and the service copies that text into the run status at `src/service.rs:758`.

### 2.3 The durable correction budget is one-shot

The SQLite implementation in `src/session/sqlite/journal.rs:91-106` inserts a `tool_correction` event the first time a correction is claimed and returns `false` for every later claim in the same run. Suspension and reopening do not restore the budget.

Consequently:

1. An earlier invalid batch can consume the sole schema-correction opportunity.
2. A later batch with malformed JSON is rejected.
3. Because the single correction budget is already spent, that later parse error is fatal even though the model could readily correct it on the next turn.

The in-memory store default in `src/session.rs:177-179` always reports an available correction, but the agent-local `tool_correction_used` flag still enforces a one-shot rule for in-memory runs.

---

## 3. Goal and non-goals

### Goal

A malformed-JSON tool batch should receive a small, durable, per-run correction allowance independent of the schema-correction allowance. If that allowance is exhausted, the run should fail with a typed error that:

- attributes the problem to this turn's arguments rather than implying that the named tool is unavailable or defective;
- includes a safe parse diagnostic such as line/column or a sanitized duplicate-key name;
- never echoes raw model-supplied argument bytes into context, history, logs, or errors;
- guarantees that no call from the rejected batch is approved or dispatched.

### Non-goals

- Do not retry a cleanly terminated provider stream merely because its arguments were malformed. The stream has ended; correction should happen through the model's next turn.
- Do not accept truncated JSON, trailing garbage, non-object arguments, or duplicate keys as a leniency feature. Arguments can drive edits and shell commands, so strict validation must remain.
- Do not introduce a SQLite schema migration. The `events.kind` column in `src/session/sqlite/schema.sql:21-32` has no enumerated `CHECK`, so a new event kind is compatible with schema version 10.
- Do not echo raw arguments for debugging. They may contain sensitive file contents, credentials, or other private values.

---

## 4. Implementation steps

### Step 1: Add failing regression tests first

Add tests to `tests/agent.rs` using the existing `Provider`, `Turn::calls_named`, and `Tools` fixtures.

#### Screenshot scenario

Arrange these turns:

1. `read_file` with an unknown field. This consumes the existing schema-correction budget.
2. `read_file` with truncated arguments, such as `"{"`.
3. Valid `read_file` arguments.
4. A normal stop.

Expected after the fix:

- The run completes.
- Only the valid corrected call is dispatched.
- The correction request contains the safe parse diagnostic.
- No private sentinel value from any rejected argument string appears in the correction request, later requests, or `store.history()`.
- Today, before the fix, the run fails at turn 2.

#### Order independence

Arrange truncated JSON first, then an unknown-field error, then a valid call, then stop. Both independent budgets must remain available regardless of which kind of error occurs first.

#### Parse-budget exhaustion

Arrange three consecutive calls with truncated JSON arguments. Expected result:

- `RunState::Failed`;
- zero approvals and zero dispatches;
- exactly three provider requests;
- `store.history().len() == 1`;
- error is `RunError::Tool` with `ToolError::InvalidJson { .. }`;
- error text includes position detail but no raw argument content.

#### Update the existing invalid-batch matrix

In `tests/agent.rs:476-535`, the duplicate-key and truncated-JSON rows currently expect two attempts before failure. After introducing two parse corrections, those rows should expect three attempts. Non-parse rows—wrong type, unknown field, missing field, and duplicate call ID—should retain their existing attempt counts.

### Step 2: Make `InvalidJson` structured and safely diagnostic

Modify `src/tools.rs`:

1. Replace the unit variant with a structured variant carrying a bounded diagnostic string, for example:

   ```rust
   InvalidJson { detail: String }
   ```

2. Change its display wording to attribute the failure to this turn's arguments. For example:

   ```text
   tool arguments in this turn were not a valid JSON object with unique keys ({detail})
   ```

3. At `src/tools.rs:208`, retain the `serde_json::Error` long enough to construct a position-only detail:

   ```rust
   format!("line {} column {}", error.line(), error.column())
   ```

   Never include the input text or an error message that embeds input text.

4. Detect the duplicate-key case from the custom `Arguments` visitor at `src/tools.rs:243-265` and produce a detail such as `duplicate key \`path\``. Pass the key through the existing `diagnostic_name` sanitizer before using it. Keys outside its safe grammar or length must render as the existing invalid-name placeholder.

5. Add focused unit tests for:
   - truncated JSON;
   - duplicate keys;
   - non-object top-level values such as arrays and `null`;
   - oversized or control-character-bearing keys;
   - absence of a private sentinel string from every diagnostic.

Search confirms that `InvalidJson` is currently constructed and matched only within `src/tools.rs`, so changing its shape should remain contained.

### Step 3: Split durable correction budgets by error kind

Introduce a small classification enum in `src/session.rs`, for example:

```rust
pub enum CorrectionKind {
    Schema,
    Parse,
}
```

Change `SessionStore::claim_tool_correction` to accept the kind. Keep the default in-memory behavior permissive; the agent-local counters remain the enforcement mechanism for in-memory stores.

In `src/session/sqlite/journal.rs:91-106`, make the claim kind-aware while retaining the existing immediate-transaction pattern for race safety:

| Kind | Journal event kind | Per-run limit |
|---|---|---:|
| Schema | `tool_correction` | 1 |
| Parse | `tool_parse_correction` | 2 |

Preserving `tool_correction` for schema corrections avoids changing the meaning of journals written by older builds. Count only events belonging to the current session and run. Insert a small payload such as `{ "kind": "parse" }` only when claiming a new slot.

Update the wrapper in `src/session/sqlite.rs` to pass the classification into the journal function. Do not bump `SCHEMA_VERSION` and do not add schema SQL.

Extend `tool_correction_is_claimed_once_across_suspension_and_reopen` in `src/session/sqlite/journal/tests.rs` to prove that:

- schema correction succeeds once and then fails;
- parse correction succeeds twice and then fails;
- dropping and reopening the database does not restore either budget after `begin(spec, true)`.

### Step 4: Classify failures and retry parse errors separately

Modify the `bind_calls` match in `src/agent.rs:504-519`.

Classification:

- `ToolError::InvalidJson { .. }` uses the parse-correction path.
- Every other `ToolError`—including unknown tool, unknown field, wrong type, invalid value, missing field, invalid arguments, and Plan-mode shell restriction—uses the existing schema path.

Maintain separate local state:

- existing `tool_correction_used: bool` for schema corrections;
- new `parse_corrections_used: usize`, capped at 2.

Call `store.claim_tool_correction(kind)` only when the corresponding local budget remains, because claiming consumes the durable slot. On a successful claim:

1. increment the appropriate local counter;
2. set the one-turn `tool_correction` instruction;
3. continue the loop without proposing, storing, approving, or dispatching the rejected batch.

For parse failures, the instruction should state that:

- the entire previous tool batch was rejected before approval or execution;
- one call's arguments were not a valid JSON object;
- the safe detail is the reported line/column or sanitized duplicate key;
- the model must re-emit the complete batch as valid JSON using only currently offered tools and fields, or answer with text explaining what could not be verified;
- it should continue from completed tool results and avoid repeating completed actions;
- earlier completed actions must not be repeated.

Do not include raw arguments, field values, or a partial argument excerpt in this instruction.

When either budget is exhausted, return the original typed `RunError::Tool`. Do not synthesize a final assistant answer for this condition. This preserves the behavior required by finding 5 in `docs/harness-audit-open-issues.md`: repeated correctable validation failures must surface as errors rather than being silently converted into a fabricated capability-loss message.

### Step 5: Preserve clear terminal attribution

Keep the outer `Tool \`{tool}\` rejected:` prefix so existing schema-error assertions remain stable. The structured `InvalidJson` wording from Step 2 supplies the missing attribution and detail.

A terminal parse failure should therefore read approximately as:

```text
Tool `read_file` rejected: tool arguments in this turn were not a valid JSON object with unique keys (line 1 column 38)
```

That wording makes three facts clear:

- nothing from the rejected batch executed;
- the problem was this call's argument encoding;
- the operator has a concrete parse location without exposing the arguments.

No desktop UI change should be required because the service already surfaces `RunError` display text through run status.

### Step 6: Characterize the provider boundary without making speculative codec changes

Add one loopback characterization test in `src/providers/transport_tests.rs` using the existing `with_arguments` and `Reply::sse` helpers.

The test should represent a cleanly terminated `tool_calls` stream whose accumulated argument string is truncated. At the provider layer it should finish as `FinishReason::ToolCalls`; dispatch remains the agent's decision, and validation must reject it as `InvalidJson`.

This distinguishes two cases:

- **Unclean or unsupported stream termination:** provider returns an error and the agent dispatches zero calls. This is already covered by `complete_arguments_do_not_dispatch_on_unclean_or_unsupported_finishes`.
- **Clean termination with malformed arguments:** provider finishes normally, the agent rejects the batch, and the new parse-correction path asks the model to re-emit it.

Also verify the existing retry safeguards by inspection and, if inexpensive, by test:

- `Chat::stream` buffers only start, usage, and empty text events before the first substantive reply event (`src/providers/chat.rs:616-672`).
- Retry is disabled after substantive reply events have started.
- Therefore argument deltas should not be replayed into the same accumulation buffer on retry.

If this characterization finds no codec defect, do not change `src/providers/codec.rs` or `src/providers/chat.rs` as part of this fix. If a future defect is found, fix fragment accumulation there separately rather than widening agent retries.

Do not add raw-argument logging for triage. If operational diagnosis is ever needed, log only provider/format identifiers, argument byte length, and parse line/column.

### Step 7: Update documentation

Update `docs/phase-1.md:44`, which currently says an invalid batch gets one correction attempt per run. Replace that statement with the split policy:

- one schema correction per run;
- up to two JSON-parse corrections per run;
- both allowances are durable across suspension and reopening for SQLite-backed runs;
- repeated failures return the typed validation error with zero dispatches from the rejected batch.

Append a concise finding to `docs/harness-audit-open-issues.md` recording:

- the observed screenshot failure;
- the one-shot budget root cause;
- the split-budget fix;
- verification commands and results;
- instruction to re-resolve cited line numbers at implementation time, consistent with that document's finding 6.

---

## 5. Files to change

| File | Change |
|---|---|
| `src/tools.rs` | Structured `InvalidJson { detail }`; position-only parse details; sanitized duplicate-key details; unit tests |
| `src/agent.rs` | Separate schema and parse correction paths; local bounded counters; parse-specific correction instruction |
| `src/session.rs` | Add `CorrectionKind`; pass it through `claim_tool_correction` |
| `src/session/sqlite.rs` | Forward the correction kind to the journal implementation |
| `src/session/sqlite/journal.rs` | Kind-aware claims: schema limit 1, parse limit 2; add `tool_parse_correction` events |
| `src/session/sqlite/journal/tests.rs` | Prove both budgets are durable across suspension and reopening |
| `tests/agent.rs` | Screenshot scenario, order-independence, parse exhaustion, and updated invalid-batch attempt counts |
| `src/providers/transport_tests.rs` | Characterization test for clean finish with truncated accumulated arguments |
| `docs/phase-1.md` | Document the split correction budgets |
| `docs/harness-audit-open-issues.md` | Record the finding, evidence, fix, and verification |

No changes are planned for:

- `Cargo.toml`;
- SQLite schema SQL;
- `SCHEMA_VERSION`, which remains 10;
- provider argument accumulation, unless Step 6 discovers a concrete defect.

Before editing, search for every implementation of `claim_tool_correction`. The expected implementations are the trait default, the SQLite store, and tests.

---

## 6. Verification

Run the focused tests first:

```powershell
cargo test --locked --offline --test agent malformed_json_arguments_are_corrected_after_schema_budget_is_spent
cargo test --locked --offline --test agent repeated_malformed_json_arguments_fail_without_dispatching
cargo test --locked --offline --test agent corrects_an_invalid_batch_without_repeating_a_completed_write
cargo test --locked --offline --lib tool_correction_is_claimed_once_across_suspension_and_reopen
cargo test --locked --offline --lib tools::
```

Then run the repository's full native gates. Warm the build first and run service and desktop suites separately, as documented in `docs/phases.md`:

```powershell
cargo test --locked --offline --features desktop --all-targets --no-run
cargo test --locked --offline --features service --all-targets -- --test-threads=1
cargo test --locked --offline --features desktop --all-targets -- --test-threads=1
cargo clippy --locked --offline --all-targets --features desktop -- -D warnings
cargo fmt --all -- --check
cargo run --locked --offline --no-default-features -- demo
```

For a manual smoke test, run one normal Plan-mode `read_file` investigation and one normal edit task in the desktop build and confirm that there is no new rejection banner or workflow regression.

Do not use a live free-tier model as the acceptance test. Its malformed-output trigger is nondeterministic; the deterministic fixture tests are the acceptance evidence.

---

## 7. Acceptance criteria

- The screenshot scenario recovers: after the schema budget has been spent, truncated JSON receives a parse correction, a valid re-emission dispatches normally, and the run completes.
- Parse and schema errors can occur in either order without one consuming the other's allowance.
- Parse corrections stop after two attempts per run; schema corrections stop after one.
- Both limits survive suspension, process restart/reopen, and resumed runs backed by SQLite.
- Exhausted parse failures return a typed `RunError::Tool` carrying `InvalidJson`, with zero approvals and zero dispatches from the rejected batch.
- Terminal parse errors contain only safe diagnostics: line/column or a sanitized duplicate-key name.
- Raw rejected arguments and private sentinel values appear in no correction prompt, later provider request, persisted history, error banner, or log added by this change.
- Existing behavior remains intact for unknown fields, wrong types, missing fields, duplicate call IDs, unknown tools, Plan-mode restrictions, and the service status banner for schema errors.
- Existing tests `corrects_an_invalid_batch_without_repeating_a_completed_write` and `repeated_unknown_tool_returns_validation_error_without_dispatching` continue to pass.

---

## 8. Risks and mitigations

### Mixed parse and schema errors in one batch

Validation reports one error and rejects the entire unexecuted batch. Classify by the reported first error. A mixed batch may consume the parse allowance before a schema error is seen, but both allowances are bounded and no call executes until the whole batch validates.

### Steering or cancellation resetting the retry

Keep both counters in `run_turns` local state for the full invocation. Steering messages must not reset them. Existing fence and cancellation checks remain authoritative.

### In-memory versus durable stores

The in-memory default claim always succeeds, so local counters provide the bound there. Tests should exercise the agent behavior against `MemorySessionStore`, while journal tests exercise durability against SQLite.

### Older binaries reading newer journals

An older binary may encounter `tool_parse_correction` events in a database written by a newer build. Because no schema structure changes, those events remain opaque journal records during replay. No downgrade migration is introduced by this plan.

### Provider corruption appearing as a model error

Step 6 pins the boundary between an unclean provider stream and a clean finish with malformed accumulated arguments. If future evidence shows lost or duplicated argument fragments in `codec.rs` or `chat.rs`, address that accumulation defect directly instead of increasing retry counts.

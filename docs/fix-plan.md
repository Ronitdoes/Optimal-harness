# Fix plan: model loop, limits, and commentary

## Goals

1. Remove hardcoded model-turn and tool-call limits.
2. Keep only content-token, output-token, and wall-time limits.
3. Fix the units bug that clamps a large-context model to ~32 KB.
4. Make the final wall-time turn safe and explicit.
5. Surface the short intermediate commentary the model already produces.
6. Add tests and verify both the core and desktop builds.

## A. Remove hardcoded model-turn and tool-call limits

### Agent changes (`src/agent.rs`)

- Remove from `RunLimits`:
  - `max_model_turns`
  - `max_tool_calls`
  - `max_output_bytes`
- Keep in `RunLimits`:
  - `max_context_tokens`
  - `max_output_tokens`
  - `wall_time`

- Remove from `Run`:
  - `calls_remaining: usize`
  - `output_remaining: usize`

- In `Agent::run`:
  - Stop initializing `calls_remaining`.
  - Stop initializing `output_remaining`.

- In `Agent::run_turns`:
  - Remove `max_tool_calls` bookkeeping.
  - Remove `max_output_bytes` bookkeeping.
  - Replace `for turn in 0..self.limits.max_model_turns` with `loop`.
  - Remove the `turn + 1 == max_model_turns` truncation check.
  - Remove `tool_limit_reached` as a budget flag. Keep only `wall_time_reached`.
  - Remove the `calls.len() > calls_remaining` branch.
  - Remove the `FinishReason::ToolCalls if tool_limit_reached` branch.
  - Remove `RunError::Limit("tool calls")`.

- In `Run::validate_calls`:
  - Remove `calls_remaining` subtraction and the `RunError::Limit("tool calls")` return.
  - Keep duplicate-ID, unknown-tool, and argument validation.

- In `Run::execute_batch`:
  - Remove the `charge(&mut self.output_remaining, ...)` block.
  - Remove `context_omitted` from budget charging.
  - Keep `context_omitted` only for outcomes that were not actually recorded.

- In `src/agent/response.rs`:
  - Remove `charge(...)` calls.
  - Remove the `charge` helper.
  - Remove `remaining: &mut usize` from `Response::apply`.

### Provider changes (`src/model.rs`)

- Remove `ModelError::Limit`.
- Update `From<ModelError> for RunError` accordingly.

### Harness changes (`src/harness.rs`)

- Remove `max_output_bytes`, `max_model_turns`, and `max_tool_calls` references.
- Keep only context-token, output-token, and wall-time limits.

### Test changes

- `tests/agent.rs`
  - Remove the “tool call limit” cases.
  - Remove `max_tool_calls` and `max_model_turns` assertions.
  - Add a test that proves 40+ tool calls are allowed when only context/output/wall-time are set.
- `src/openrouter/tests.rs`
  - Remove the `max_model_turns` limit test unless it is only about truncation. Keep truncation coverage through `FinishReason::Length`.
- `src/session/sqlite/journal/tests.rs`
  - Remove `max_context_tokens` budget tests that rely on byte-as-token units. Replace with the corrected token estimate.
- `src/workspace/tests.rs`
  - No limit-specific changes expected.

## B. Fix context-token units

### `src/agent/context.rs`

- Add a single token estimator, for example `estimate_tokens(bytes) = ceil(bytes / 4)`.
- Use it for:
  - Fixed instruction cost.
  - Tool-schema cost.
  - Message cost.
  - Summary budget.
  - Headroom check.
- Rename the comparison so `max_context_tokens` means estimated tokens, not serialized bytes.
- Keep the existing compaction logic, but size it against the corrected token budget.

### Defaults (`src/agent.rs`)

- Set `RunLimits::default()` to only:
  - `max_context_tokens: 200_000`
  - `max_output_tokens: 32_768`
  - `wall_time: Duration::from_secs(600)`

These are initial values only, not per-turn or per-tool hard limits.

## C. Final wall-time turn

### Protocol changes (`src/model.rs`, `src/openrouter/codec.rs`)

- Add `tool_choice: Option<ToolChoice>` to `ModelRequest`.
- Add a `ToolChoice` enum or a string field that encodes `"none"`.

### Agent changes (`src/agent.rs`)

- Track `wall_time_reached` from `RunFence::check`.
- When `wall_time_reached`:
  - Keep tool definitions in the request.
  - Set `tool_choice = none`.
  - Inject a strong system/user instruction:
    - Tools are disabled.
    - Answer with text only.
    - Summarize findings and unfinished work.
- If the provider returns `FinishReason::ToolCalls` on that turn:
  - If text is present, commit the text and drop the calls.
  - If only calls are present, make one final request without tools and without tool choice.
  - Only then finish with a controlled warning.

### Controlled stop

- Remove the raw `RunError::Limit("tool calls")` path.
- When the run stops because wall time was reached and the final turn cannot produce text, finish with a warning string, not an error.

## D. Commentary and UI

### Prompt changes (`src/service.rs`)

- Replace the workspace-only nudge with a base instruction set:
  - One short sentence before each tool batch.
  - One short finding sentence after results.
  - Prefer parallel independent tool calls.
  - Use `search` with `mode: 'filename'` for broad surveys.
  - Avoid listing one directory per call.
  - Do not narrate routine reads; only state discoveries, blockers, or next steps.

### UI rendering (`src/bin/desktop_ui/`)

- Render `Content::Reasoning` as a muted/collapsible “Thinking” block.
- Count reasoning as visible content in `append_conversation_rows`.
- If reasoning-only assistant messages should remain hidden after commit, at minimum render them in the activity detail view.

### Optional live reasoning

- Add `RunEvent::ReasoningDelta`.
- Add a `reasoning` field to `Preview`.
- Stream reasoning while the model is working.
- Keep it visually distinct from the final answer.

## E. Verification

- `cargo test --locked --all-targets`
- `cargo test --locked --features desktop --all-targets`
- Rebuild `optimal.exe` and `optimal-desktop.exe`.
- Restart the service or use a fresh `--instance`.
- Re-run the ERNIE prompt and confirm:
  - No “Tool-call limit reached” notice.
  - More than 16 calls are allowed.
  - Visible short updates appear.
  - Final answer is produced when wall time is reached.

## Files to change

- `src/agent.rs`
- `src/agent/response.rs`
- `src/agent/context.rs`
- `src/model.rs`
- `src/openrouter/codec.rs`
- `src/service.rs`
- `src/harness.rs`
- `src/bin/desktop_ui/mod.rs`
- `src/bin/desktop_ui/view.rs`
- `tests/agent.rs`
- `src/openrouter/tests.rs`
- `src/session/sqlite/journal/tests.rs`
# Phase 1 · Agent loop and providers

[Engineering guides](phases.md) · [Architecture](architecture.md)

## Offline demo

Open **Models and providers → Automation → Run offline demo**. The embedded service uses a deterministic provider without credentials. For a repeatable check, run `cargo run --locked -p optimal-desktop -- --parity-smoke` in a native desktop environment.

## Connect a model provider

Use `/connect` to choose a provider and `/models` to select a model. GitHub Copilot uses device sign-in. Use the credential controls in the desktop for API keys. The bundled catalog is available offline. A successful catalog lookup alone does not verify credentials or endpoint access.

[Providers](../crates/providers/src/) merges the bundled catalog with saved overrides and any configured environment override. Removing a custom provider deletes its override. Removing a bundled provider hides it. OpenRouter is protected. The removal summary counts models in the merged provider before removal.

## Streaming and tool execution

The desktop submits a run to the [embedded service](../crates/runtime/src/service/). The [agent loop](../crates/core/src/agent/) consumes normalized provider events, validates the complete batch and passes authorized calls to the workspace. The service journals results and feeds updates to the desktop.

The runtime limits model turns, tool calls, response bytes, and estimated context size. Runs have no overall time limit by default. Individual tools can have their own timeouts. A caller can resume a session by invoking `Agent::run` with the same store and no new prompt. Steering queued while a tool proposal streams can supersede that proposal before approval. Steering received later applies at the next model request.

If a caller explicitly sets a run deadline and it expires during context preparation, the engine uses its final-answer window with tools disabled. Invalid run-state transitions return a typed error with the source and destination states.

Streaming providers accept up to 32 MiB of response body per request, including frame metadata and comments. Exceeding that limit fails the response before the agent can dispatch any proposed tools.

For each invalid tool call the agent returns a numbered validation error to the model on the next turn. The loop stops after five consecutive rejected batches and stops earlier for repeated protected-file rejections. All calls in a batch must validate before approval or execution. The model can correct and resubmit the batch or change approach within the usual run limits. Rejected arguments are excluded from history and correction events store only the call position and error category.

Malformed tool headers, duplicate call IDs, arguments arriving before a call starts and inconsistent tool finish signals discard the proposed batch before approval. The next model request describes the problem and asks for a fresh proposal. A repeated request for an operation whose outcome is uncertain remains blocked and the model can inspect its effects or report the uncertainty. These corrections do not consume the reminders for premature final answers. Cancellation, deadlines, broken transport, and durable approval or storage inconsistencies retain their separate handling.

When a run has open (`pending` or `in_progress`) tasks and `manage_tasks` is offered, a text-only `Stop` turn without queued steering is not immediately accepted as the final answer. Instead, up to two times per `Agent::run` invocation, the engine appends the intermediate text to history, sends a one-turn continuation reminder listing the open task counts and sanitized examples, and lets the model continue with tool calls or close its tasks. During length recovery or when `manage_tasks` is unavailable, text-only `Stop` completes normally.

## Verification

```powershell
cargo test -p optimal-core --locked
cargo test -p optimal-providers --locked
```

| Check | Expected result |
|---|---|
| Clean `tool_calls` and clean HTTP body termination | The valid call reaches authorization and dispatches once. Its result and reasoning continuation are sent in the next model request. |
| Complete arguments followed by provider error, premature EOF, cancellation or a response over 32 MiB | Zero authorization requests and zero dispatches. |
| Filtered or unknown finish | Zero dispatches. The runtime reports the terminal reason. |
| Truncated or inconsistent tool finish | Zero dispatches from the rejected response. The model receives feedback and can send a smaller or corrected batch. |
| Clean `stop` | Text is committed and the run completes when no continuation is required. |
| Invalid, duplicate or denied calls | Zero dispatches. |
| Authorization, access and quota | The loopback fixtures inspect bearer authentication, capability gating, HTTP error classification and rate-limit retry handling. |

Provider tests use a loopback HTTP server with a dummy API key. Each transport validates the terminal event for its protocol before permitting tool dispatch. OpenRouter uses an SSE `[DONE]` marker and clean HTTP body termination. [OpenRouter streaming contract](https://openrouter.ai/docs/api/reference/streaming)

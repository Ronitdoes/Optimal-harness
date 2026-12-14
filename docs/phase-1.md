# Phase 1 · Headless agent harness

[All phases](phases.md) · [Architecture](architecture.md)

## Offline demo

Run the CLI with the deterministic provider and in-memory session.

```powershell
cargo run -p optimal-cli --locked --no-default-features -- demo
```

The provider requests multiplication and then addition. It uses both tool results to answer `There are 27 pencils.` The build excludes Reqwest, SQLite and GPUI.

## Connect a model provider

In the desktop app, open **Models and providers** to select a provider and save its key in Windows Credential Manager. In PowerShell, use `optimal providers` to find the provider ID and credential environment variable, then set that variable before running the following commands. Replace the bracketed placeholders with your provider and model IDs.

```powershell
optimal credentials import --provider '<provider-id>'
optimal models --provider '<provider-id>'
optimal chat --provider '<provider-id>' '<model-id>' 'Reply with OK.'
```

The bundled model catalog works offline, while `optimal chat` tests the actual connection. If both the desktop and CLI fail, check the provider endpoint and network settings. Restart the desktop and its service after changing the service environment. [Bundled catalog](../crates/providers/assets/catalog.json) · [Service restart](phase-5.md#upgrade-and-recover)

## OpenRouter CLI

Set `OPENROUTER_API_KEY` in the CLI environment, then choose a model ID from the catalog.

```powershell
cargo run -p optimal-cli --locked --no-default-features --features openrouter -- models
cargo run -p optimal-cli --locked --no-default-features --features openrouter -- chat '<model-id>' 'What is 6 times 4 plus 3?' 'Explain the calculation.'
```

The CLI streams text to standard output. After a successful run, the next quoted prompt starts a follow-up run with the same in-memory history. Ctrl+C cancels the current chat run. Models whose catalog entries advertise `tools` receive the `add` and `multiply` tools. Their schemas use closed objects with scalar fields. [OpenRouter model catalog](https://openrouter.ai/docs/api/api-reference/models/list-all-models-and-their-properties)

The runtime limits model turns, tool calls, response bytes, and estimated context size. Runs have no overall time limit by default. Individual tools can have their own timeouts. A caller can resume a session by invoking `Agent::run` with the same store and no new prompt. Steering queued while a tool proposal streams can supersede that proposal before approval. Steering received later applies at the next model request.

If a caller explicitly sets a run deadline and it expires during context preparation, the engine uses its final-answer window with tools disabled. Invalid run-state transitions return a typed error with the source and destination states.

Streaming providers accept up to 32 MiB of response body per request, including frame metadata and comments. Exceeding that limit fails the response before the agent can dispatch any proposed tools.

A clean tool-call response with invalid arguments uses split per-run correction budgets: one schema correction (unknown tool, unknown field, wrong type, invalid value, missing field, invalid arguments, or Plan-mode shell restriction) and up to two JSON-parse corrections (malformed, truncated, non-object, or duplicate-key arguments). Both allowances are durable across suspension and reopening for SQLite-backed runs. On rejection, the model receives the tool error (with line/column or sanitized duplicate-key detail for parse errors, never raw argument values) together with the same schema and earlier completed results. Every call in the new batch must validate before approval or execution. Repeated failures past either allowance return the typed validation error with zero dispatches from the rejected batch and appear in the run notice.

When a run has open (`pending` or `in_progress`) tasks and `manage_tasks` is offered, a text-only `Stop` turn without queued steering is not immediately accepted as the final answer. Instead, up to two times per `Agent::run` invocation, the engine appends the intermediate text to history, sends a one-turn continuation reminder listing the open task counts and sanitized examples, and lets the model continue with tool calls or close its tasks. During length recovery or when `manage_tasks` is unavailable, text-only `Stop` completes normally.

## Verification

```powershell
cargo test -p optimal-core --locked
cargo test -p optimal-providers --locked --no-default-features
```

| Check | Expected result |
|---|---|
| Clean `tool_calls` and clean HTTP body termination | The valid call reaches authorization and dispatches once. Its result and reasoning continuation are sent in the next model request. |
| Complete arguments followed by provider error, premature EOF, cancellation or a response over 32 MiB | Zero authorization requests and zero dispatches. |
| Filtered, truncated, unknown or inconsistent finish | Zero dispatches. The runtime reports the terminal reason or protocol error. |
| Clean `stop` | Text is committed and the run completes. |
| Invalid, duplicate or denied calls | Zero dispatches. |
| Authorization, access and quota | The loopback fixtures inspect bearer authentication, capability gating, HTTP error classification and rate-limit retry handling. |

Provider tests use a loopback HTTP server with a dummy API key. Each transport validates the terminal event for its protocol before permitting tool dispatch. OpenRouter uses an SSE `[DONE]` marker and clean HTTP body termination. [OpenRouter streaming contract](https://openrouter.ai/docs/api/reference/streaming)

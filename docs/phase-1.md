# Phase 1 · Headless agent harness

[All phases](phases.md) · [Architecture](architecture.md)

## Offline demo

Run the CLI with the deterministic provider and in-memory session.

```powershell
cargo run --locked --no-default-features -- demo
```

The provider requests multiplication and then addition. It uses both tool results to answer `There are 27 pencils.` The build excludes Reqwest, SQLite and GPUI.

## Connect a model provider

In the desktop app, open **Models and providers** to select a provider and save its key in Windows Credential Manager. In PowerShell, use `optimal providers` to find the provider ID and credential environment variable, then set that variable before running the following commands. Replace the bracketed placeholders with your provider and model IDs.

```powershell
optimal credentials import --provider '<provider-id>'
optimal models --provider '<provider-id>'
optimal chat --provider '<provider-id>' '<model-id>' 'Reply with OK.'
```

The bundled model catalog works offline, while `optimal chat` tests the actual connection. If both the desktop and CLI fail, check the provider endpoint and network settings. Restart the desktop and its service after changing the service environment. [Bundled catalog](../src/providers/catalog.json) · [Service restart](phase-5.md#upgrade-and-recover)

## OpenRouter CLI

Set `OPENROUTER_API_KEY` in the CLI environment, then choose a model ID from the catalog.

```powershell
cargo run --locked --no-default-features --features openrouter -- models
cargo run --locked --no-default-features --features openrouter -- chat '<model-id>' 'What is 6 times 4 plus 3?' 'Explain the calculation.'
```

The CLI streams text to standard output. After a successful run, the next quoted prompt starts a follow-up run with the same in-memory history. Ctrl+C cancels the current chat run. Models whose catalog entries advertise `tools` receive the `add` and `multiply` tools. Their schemas use closed objects with scalar fields. [OpenRouter model catalog](https://openrouter.ai/docs/api/api-reference/models/list-all-models-and-their-properties)

The runtime limits model turns, tool calls, response bytes, elapsed time and estimated context size. A caller can resume a session by invoking `Agent::run` with the same store and no new prompt. Steering queued while a tool proposal streams can supersede that proposal before approval. Steering received later applies at the next model request.

If the run deadline expires during context preparation, the engine uses its final-answer window with tools disabled. Invalid run-state transitions return a typed error with the source and destination states.

Streaming providers accept up to 32 MiB of response body per request, including frame metadata and comments. Exceeding that limit fails the response before the agent can dispatch any proposed tools.

A clean tool-call response with invalid arguments gets one correction attempt per run. The model receives the tool and field error together with the same schema and earlier completed results. Every call in the new batch must validate before approval or execution. Repeated validation failures appear in the run notice.

## Verification

```powershell
cargo test --locked --no-default-features
cargo test --locked --no-default-features --features openrouter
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

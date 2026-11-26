# Phase 1 headless harness

## Offline demo

Run the CLI with the deterministic provider and in-memory session.

```powershell
cargo run --locked --no-default-features -- demo
```

The provider requests multiplication and then addition. It uses both tool results to answer `There are 27 pencils.` The build excludes Reqwest, SQLite and GPUI.

## OpenRouter CLI

Set `OPENROUTER_API_KEY` in the CLI environment, then choose a model ID from the catalog.

```powershell
cargo run --locked --no-default-features --features openrouter -- models
cargo run --locked --no-default-features --features openrouter -- chat '<model-id>' 'What is 6 times 4 plus 3?' 'Explain the calculation.'
```

The CLI streams text to standard output. After a successful run, the next quoted prompt starts a follow-up run with the same in-memory history. Ctrl+C cancels the current chat run. Models whose catalog entries advertise `tools` receive the `add` and `multiply` tools. Their schemas use closed objects with scalar fields. [OpenRouter model catalog](https://openrouter.ai/docs/api/api-reference/models/list-all-models-and-their-properties)

The runtime limits model turns, tool calls, response bytes, elapsed time and estimated context size. A caller can resume a session by invoking `Agent::run` with the same store and no new prompt. Steering queued while a tool proposal streams can supersede that proposal before approval. Steering received later applies at the next model request.

## Verification

```powershell
cargo test --locked --no-default-features
cargo test --locked --no-default-features --features openrouter
```

| Check | Expected result |
|---|---|
| Clean `tool_calls` and clean HTTP body termination | The valid call reaches authorization and dispatches once. Its result and reasoning continuation are sent in the next model request. |
| Complete arguments followed by provider error, EOF or cancellation | Zero authorization requests and zero dispatches. |
| Filtered, truncated, unknown or inconsistent finish | Zero dispatches. The runtime reports the terminal reason or protocol error. |
| Clean `stop` | Text is committed and the run completes. |
| Invalid, duplicate or denied calls | Zero dispatches. |
| Authorization, access and quota | The loopback fixtures inspect bearer authentication, capability gating, HTTP error classification and rate-limit retry handling. |

Provider tests use a loopback HTTP server with a dummy API key. The production client uses HTTPS with TLS verification. The stream must contain a finish reason and an SSE `[DONE]` marker, followed by a clean end of the HTTP body. [OpenRouter streaming contract](https://openrouter.ai/docs/api/reference/streaming)

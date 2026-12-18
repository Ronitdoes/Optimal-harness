# Phase 3 · Durable sessions

> Historical command examples refer to the retired CLI. See [desktop automation](automation.md) for the current interface.

[All phases](phases.md) · [Architecture](architecture.md)

Use a local SQLite file to keep a workspace session across CLI invocations. Windows builds can load the OpenRouter key from Credential Manager. Run `optimal credentials import` with `OPENROUTER_API_KEY` set in the current process to save it. Run `optimal credentials clear` to remove the saved entry. An environment key is also available for a session when the keychain entry is absent.

## Run and approve

~~~powershell
cargo run -p optimal-cli --locked -- workspace-chat --db .\session.sqlite --session coding --allow-write --allow-shell . '<model-id>' 'Diagnose the failing test.'
~~~

Phase 2 workspace grants still apply. A write or command in a durable session also requires a decision for the exact proposed operation. The CLI prints its approval ID and arguments to standard error. From a second terminal, inspect the pending operation and allow or deny it.

~~~powershell
cargo run -p optimal-cli --locked -- session .\session.sqlite pending
cargo run -p optimal-cli --locked -- session .\session.sqlite approve <approval-id>
cargo run -p optimal-cli --locked -- session .\session.sqlite deny <approval-id>
~~~

Run one decision command for the shown ID. Concurrent replies receive the recorded decision once it commits. Cancellation or a changed binding invalidates stale approvals. The session file and its sidecars are protected workspace paths when the file is inside the selected workspace.

## Recover, resume and replay

~~~powershell
cargo run -p optimal-cli --locked -- session .\session.sqlite recover
cargo run -p optimal-cli --locked -- session .\session.sqlite replay coding
cargo run -p optimal-cli --locked -- workspace-chat --db .\session.sqlite --session coding --resume --allow-write --allow-shell . '<model-id>'
cargo run -p optimal-cli --locked -- session .\session.sqlite fork coding main alternative
~~~

Opening a durable workspace session also reconciles interrupted runs. A suspended approval resumes with the original model, workspace and grant. A new prompt on that branch supersedes the suspended operation. If a crash leaves a durable claim without a receipt, replay shows `outcome_unknown`. Treat that entry as requiring inspection of the workspace before deciding on further changes.

Each database has one execution owner. Approval and replay clients can connect while the owner is running. Replay emits JSON lines in per-session sequence order across branches. Pass the last applied sequence as the optional final argument to receive later events. The final assistant message and run completion share a SQLite transaction. The durable CLI prints final text after that transaction commits.

Branches share the recorded prefix at the time of the fork. Select one with `--branch`. When the context budget is tight, the model receives a compact excerpt and recent complete messages. The current task’s original prompt and steering messages keep their original text and order across compaction and resume. A new prompt starts a new task. If the required context cannot fit, the run reports a context limit. Replay includes compaction events and the original messages. Large tool results can be read by reference, and retrieval returns the original call ID.

Replay records model attempts with duration in milliseconds, provider HTTP request and retry counts, terminal category, and provider-reported usage when available. Tool-dispatch events record duration, the call’s zero-based position in its batch, and the outcome category. A model turn using the offline provider has zero HTTP requests. These diagnostic events omit prompts, tool arguments, tool output, and credentials.

## Offline verification

~~~powershell
cargo run -p optimal-cli --locked --no-default-features --features persistence -- demo --db .\demo.sqlite
cargo run -p optimal-cli --locked --no-default-features --features persistence -- session .\demo.sqlite replay demo
cargo test -p optimal-runtime --locked --no-default-features --features persistence
cargo test --workspace --locked --all-targets
~~~

On Windows x64, the restart fixtures terminated separate processes before and after the final commit, while an approval was pending, after approval, after dispatch claim, after execution and after recording the result. They verified a single completed answer, restoration of pending approvals, and recovery of recorded and unknown outcomes. The suite also raced approval replies, rejected cancelled and changed bindings, preserved the original branch through compaction and fork, and exercised the native keychain with a temporary test credential.

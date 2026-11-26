# Phase 3 durable sessions

Use a local SQLite file to keep a workspace session across CLI invocations. Windows builds can load the OpenRouter key from Credential Manager. Run `optimal credentials import` with `OPENROUTER_API_KEY` set in the current process to save it. Run `optimal credentials clear` to remove the saved entry. An environment key is also available for a session when the keychain entry is absent.

## Run and approve

~~~powershell
cargo run --locked -- workspace-chat --db .\session.sqlite --session coding --allow-write --allow-shell . '<model-id>' 'Diagnose the failing test.'
~~~

Phase 2 workspace grants still apply. A write or command in a durable session also requires a decision for the exact proposed operation. The CLI prints its approval ID and arguments to standard error. From a second terminal, inspect the pending operation and allow or deny it.

~~~powershell
cargo run --locked -- session .\session.sqlite pending
cargo run --locked -- session .\session.sqlite approve <approval-id>
cargo run --locked -- session .\session.sqlite deny <approval-id>
~~~

Run one decision command for the shown ID. Concurrent replies receive the recorded decision once it commits. Cancellation or a changed binding invalidates stale approvals. The session file and its sidecars are protected workspace paths when the file is inside the selected workspace.

## Recover, resume and replay

~~~powershell
cargo run --locked -- session .\session.sqlite recover
cargo run --locked -- session .\session.sqlite replay coding
cargo run --locked -- workspace-chat --db .\session.sqlite --session coding --resume --allow-write --allow-shell . '<model-id>'
cargo run --locked -- session .\session.sqlite fork coding main alternative
~~~

Opening a durable workspace session also reconciles interrupted runs. A suspended approval resumes with the original model, workspace and grant. A new prompt on that branch supersedes the suspended operation. If a crash leaves a durable claim without a receipt, replay shows `outcome_unknown`. Treat that entry as requiring inspection of the workspace before deciding on further changes.

Each database has one execution owner. Approval and replay clients can connect while the owner is running. Replay emits JSON lines in per-session sequence order across branches. Pass the last applied sequence as the optional final argument to receive later events. The final assistant message and run completion share a SQLite transaction. The durable CLI prints final text after that transaction commits.

Branches share the recorded prefix at the time of the fork. Select one with `--branch`. When the context budget is tight, the model receives a compact excerpt and recent complete messages, including the current user prompt. Replay includes compaction events and the original messages. Tool receipts include content-addressed diff or large-output references when available. Provider-reported tokens and cost are recorded for committed assistant messages when available.

## Offline verification

~~~powershell
cargo run --locked --no-default-features --features persistence -- demo --db .\demo.sqlite
cargo run --locked --no-default-features --features persistence -- session .\demo.sqlite replay demo
cargo test --locked --no-default-features --features persistence
cargo test --locked --all-targets
~~~

On Windows x64, the restart fixtures terminated separate processes before and after the final commit, while an approval was pending, after approval, after dispatch claim, after execution and after recording the result. They verified a single completed answer, restoration of pending approvals, and recovery of recorded and unknown outcomes. The suite also raced approval replies, rejected cancelled and changed bindings, preserved the original branch through compaction and fork, and exercised the native keychain with a temporary test credential.

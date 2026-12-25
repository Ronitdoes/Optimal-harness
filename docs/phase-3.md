# Phase 3 · Durable sessions

[Engineering guides](phases.md) · [Architecture](architecture.md)

The desktop owns the embedded runtime and opens `sessions.sqlite` in the [selected profile](automation.md). The [SQLite store](../crates/runtime/src/storage/sqlite.rs) currently uses schema version 14. It maintains a journal, branch heads, history indexes, execution claims, approvals and recovery checkpoints.

## Run and approve

Start a conversation in the desktop. The permission mode controls which operations need a decision. Review the arguments before approving. Each decision applies to a specific operation and only one execution can claim it. Automation clients can use `wait_run` and `resolve` as described in [local scripts](automation.md#local-scripts).

SQLite applies each decision, claim and receipt batch in one transaction. An error rolls back the batch. A mismatched approval binding rolls back the other changes before invalidating only the affected pending or approved call. Resolving an inherited plan on a fresh fork saves the inherited run specification for Retry and Continue.

## Recover, resume and replay

Opening a durable workspace session also reconciles interrupted runs. A suspended approval resumes with the original model, workspace and grant. A new prompt on that branch supersedes the suspended operation. If a crash leaves a durable claim without a receipt, replay shows `outcome_unknown`. Treat that entry as requiring inspection of the workspace before deciding on further changes.

Each profile has one execution owner. The desktop receives an indexed snapshot followed by live events from the same cursor. Automation clients can request saved events with `replay` and an `after` sequence. The final message and run completion commit together.

Branches share the recorded prefix at the time of the fork. Forking preserves the original branch and does not restore project files. Reverting a user message rewinds the current branch head in place (setting `branches.rewound = 1`) and removes rewound rows from branch projection tables while leaving `events`, `usage`, `suggestion_usage`, and the event immutability triggers intact. Read paths (`load_branch`, `context_snapshot`, `feed_page`, and compaction checkpoints) use the contiguous single-branch fast path only when `rewound = 0`, walking branch ancestry whenever `rewound = 1` so rewound events never reappear after newer turns are appended. When the context budget is tight, the model receives a compact excerpt and recent complete messages. The current task’s original prompt and steering messages keep their original text and order across compaction and resume. A new prompt starts a new task. If the required context cannot fit, the run reports a context limit. Replay includes compaction events and the original messages. Large tool results can be read by reference. If the latest completed batch still cannot fit after shrinking result previews, the agent can substitute references for large arguments in the model request. The original call, approval and result remain unchanged in storage. Retrieval returns the original call ID.

Replay records model attempts with duration in milliseconds, provider HTTP request and retry counts, terminal category, and provider-reported usage when available. Tool-dispatch events record duration, the call’s zero-based position in its batch, and the outcome category. A model turn using the offline provider has zero HTTP requests. These diagnostic events omit prompts, tool arguments, tool output, and credentials.

## Backup and restore

Use [the backup commands](../README.md#back-up-and-restore-conversations) to create a consistent snapshot and restore it into a fresh profile. Keep the original until the restored conversations have been verified. Project files and provider credentials are separate.

## Offline verification

```sh
cargo test --locked -p optimal-runtime --features desktop --all-targets -- --test-threads=1
cargo test --locked -p optimal-integration --test persistence -- --test-threads=1
```

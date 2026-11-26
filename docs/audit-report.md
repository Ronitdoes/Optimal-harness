# OPTIMAL Deep Architecture Audit & Multi-Repo Comparison Report

**Date:** 2026-11-25  
**Target Repository:** `d:\projects\OPTIMAL`  
**Reference Repositories Audited (cloned `--depth 1` under `references/`):**
- **OpenCode** ([`references/opencode`](../references/opencode), `https://github.com/anomalyco/opencode.git`) — Effect v4 event-sourced v2 rewrite, Rust CLI/TUI/ACP workspace (`packages/cli-rs`), Rust PTY/pipe process daemon (`packages/process-daemon`), Electron + SolidJS desktop app (`packages/desktop`, `packages/app`).
- **Pi** ([`references/pi`](../references/pi), `https://github.com/badlogic/pi-mono.git`) — Clean minimal TypeScript agent engine (`packages/agent`), multi-provider AI layer (`packages/ai`), coding agent (`packages/coding-agent`), TUI (`packages/tui`), and QuickJS codemode/MCP/durable packages.
- **Oh-My-Pi (OMP)** ([`references/omp`](../references/omp), `https://github.com/can1357/oh-my-pi.git`) — Fork of Pi extended with 12 native Rust workspace crates (`crates/iso`, `crates/edit`, `crates/xfs`, `crates/ast`, `crates/diff`, `crates/shell`, `crates/vcs`, `crates/vfs`, etc.) and advanced compaction, LSP, subagent, and edit-safety pipelines.

---

## Executive Summary

OPTIMAL already demonstrates **unusually disciplined systems and security engineering** compared to `opencode`, `pi`, and `omp`:
1. **Strict OS-level workspace confinement**: Windows NTFS ancestor-handle pinning (`Root`), rejection of reparse points, 8.3 short names, and hardlinks, plus ACL auditing ([`src/workspace/paths.rs`](../src/workspace/paths.rs), [`src/workspace/files.rs`](../src/workspace/files.rs)).
2. **True local process sandboxing**: Capability-free Windows AppContainer (`CreateAppContainerProfile`) + Job Object resource and lifetime containment ([`src/workspace/runner.rs`](../src/workspace/runner.rs)). Neither `pi` nor `opencode` sandboxes local shell tool calls at the OS level, and `omp` defaults to unprompted (`yolo`) execution unless tightened.
3. **Crash-recoverable event-sourced SQLite journal**: Dedicated DB actor thread, `WAL` + `synchronous = FULL`, single-owner `.runner.lock`, immutable `events` and `branches`, atomic `tool_calls` approval/claim/start/record state transitions (`OutcomeUnknown` crash reconciliation), and offset-validated IPC replay handoff ([`schema.sql`](../src/session/sqlite/schema.sql), [`journal.rs`](../src/session/sqlite/journal.rs), [`protocol/desktop.rs`](../src/protocol/desktop.rs)).

At the same time, OPTIMAL currently has **critical daily-driver bottlenecks and missing capabilities** relative to `opencode`, `pi`, and `omp`:
- **Per-call workspace copies & non-applying edits**: Every `search`, `git_status`/`git_diff`, and `execute_command` copies the entire workspace and invokes `icacls.exe`, hitting a `MAX_ENTRIES = 8192` wall (made worse by missing `.gitignore` pruning and counting excluded entries before filtering). Meanwhile `edit_file` always returns unapplied patches, holds only one staged proposal slot globally per session workspace, and lacks fuzzy matching or an Apply button in UI.
- **Service & IPC serialization**: A single global active-run lock blocks running multiple sessions, `Service::run` downloads OpenRouter's full model catalog before every prompt, and both `Service::feed` (55 ms) and `wait_for_decision` (100 ms) poll SQLite instead of subscribing to push notifications.
- **Agent loop & context fragility**: Sequential-only tool execution, flat scalar-only tool schemas, trailing `Role::System` prompt injections, hardcoded `200k` cap except a single `ernie` special-case, naive `bytes / 4` token estimation over raw serialized JSON ignoring provider `TokenUsage`, 180-character heuristic compaction without overflow recovery, and missing Desktop controls.

The recommendations in **Part C** adopt the highest-leverage algorithms and Rust crate designs from `opencode`, `pi`, and `omp` while staying strictly within OPTIMAL's **pure-Rust, zero-LLM-SDK, local-sandbox boundaries** ([`docs/adr.md`](adr.md)).

---

## Part A: Deep Audit of OPTIMAL

### 1. Build, Toolchain, Clippy & Test Verification

Verification was executed against the current working tree (note: uncommitted WIP changes already exist in [`Cargo.toml`](../Cargo.toml), [`Cargo.lock`](../Cargo.lock), [`docs/implementation-steps.md`](implementation-steps.md), [`src/lib.rs`](../src/lib.rs), [`src/main.rs`](../src/main.rs), [`src/protocol.rs`](../src/protocol.rs), [`src/bin/desktop.rs`](../src/bin/desktop.rs), plus untracked [`src/bin/desktop_ui/motion.rs`](../src/bin/desktop_ui/motion.rs) and `src/bin/desktop_ui/glass.webp` adding `gpui-ce-motion` and feature gating).

| Check | Outcome | Observed Details |
|---|---|---|
| Default `rustup` invocation | **Fails** | [`rust-toolchain.toml`](../rust-toolchain.toml#L1-L4) sets `channel = "1.100.0-x86_64-pc-windows-gnu"`, rejected by `rustup 1.29.3 (edbc831ce 2026-11-02)` with `error: target tuple in channel name '1.100.0-x86_64-pc-windows-gnu'`. Overriding `RUSTUP_TOOLCHAIN=stable-x86_64-pc-windows-gnu` (`cargo 1.100.0`) resolves the error. |
| `cargo clippy --locked --offline --features desktop --lib -- -D warnings` | **Passed** | Exit `0`. |
| `cargo clippy --locked --offline --features desktop --lib --tests -- -D warnings` | **Failed** | Exit `101`: `clippy::items-after-test-module` at [`src/bin/desktop_ui/mod.rs`](../src/bin/desktop_ui/mod.rs#L136) (`mod permission_tests` precedes `struct Desktop`, `impl Desktop`, `listen`, `open_window`, and `run`). |
| `cargo test --locked --offline --features desktop --bin optimal-desktop` | **6 passed, 0 failed** | `desktop_ui::motion::tests::*` (4), `desktop_ui::connection::tests::*` (1), and `desktop_ui::permission_tests::*` (1) passed in `0.06s`. |
| `cargo test --locked --offline --features desktop --lib` | **45 passed, 3 failed** | Library tests ran (`7.90s`). Three workspace Git tests failed with `Failed { message: "Git could not inspect the scoped repository view." }`: `git_view_honors_local_line_endings_and_ignore_rules`, `an_unapplied_edit_can_fix_a_test_in_isolation_and_preserve_user_changes`, and `protected_file_and_git_history_never_reach_client_store_or_model` ([`src/workspace/tests.rs`](../src/workspace/tests.rs#L175), [`L373`](../src/workspace/tests.rs#L373)). |
| `cargo test --locked --offline --features desktop --test agent` | **Blocked** | Build failed trying to replace `target\debug\optimal.exe` (`Access is denied. (os error 5)`) because live process `optimal.exe` (PID `12404`) holds an executable lock. |
| Repo hygiene | **Warning** | [`.gitignore`](../.gitignore#L1) only ignores `/target/`, leaving cloned `references/{opencode,pi,omp}` untracked in the repo root. |

---

### 2. Core Architectural Strengths to Preserve

- **Clean Engine Separation ([`ADR-001`](adr.md#L22-L24))**: [`src/agent.rs`](../src/agent.rs) operates purely on [`ModelProvider`](../src/model.rs) and `SessionStore` traits without coupling to GPUI, SQLite, or Reqwest.
- **Windows Path & ACL Hardening**: [`src/workspace/paths.rs`](../src/workspace/paths.rs) pins every traversed directory handle via `Root`, blocks reparse points, junctions, alternate data streams, 8.3 short names, and hardlinks, and runs ACL checks before exposing files.
- **Durable Approval & Claim Semantics ([`ADR-005`](adr.md#L44-L46))**: [`src/session/sqlite/journal.rs`](../src/session/sqlite/journal.rs) binds approvals to exact call IDs and arguments, claims approved calls atomically before execution, and distinguishes uncommitted/interrupted crashes (`OutcomeUnknown`) so tools never double-execute after crashes.
- **Offset-Validated Stream Replay ([`ADR-003`](adr.md#L32-L36))**: [`src/protocol/desktop.rs`](../src/protocol/desktop.rs) enforces monotonic byte offsets and clean handoff between durable SQLite events and live preview deltas (`MAX_FRAME = 8 MiB`, `MAX_DETAIL_BYTES = 2 MiB`).

---

### 3. Detailed Subsystem Findings

#### 3.1 Service, Transport & Catalog Management
| Severity | Location | Finding |
|---|---|---|
| **Critical** | [`src/service.rs`](../src/service.rs#L226) | `Service::start` enforces `ensure!(live.controls.is_none(), "another session has an active run")`—serializing **all** sessions globally across the entire daemon, contradicting ADR-007 (which only scopes mutation locks per workspace). |
| **Critical** | [`src/service.rs`](../src/service.rs#L288), [`src/openrouter.rs`](../src/openrouter.rs#L57-L114) | Every prompt run invokes `backend::provider()` -> `OpenRouter::connect_configured()` -> `OpenRouter::load()`, fetching `GET /models` (up to `MAX_CATALOG_BYTES = 16 MiB`) before every single turn. |
| **High** | [`src/service.rs`](../src/service.rs#L418-L425), [`src/agent.rs`](../src/agent.rs#L920-L932) | `Service::feed()` polls SQLite every `55 ms` per client connection, and `wait_for_decision()` polls every `100 ms` while awaiting user approval. |
| **Medium** | [`src/service/backend.rs`](../src/service/backend.rs#L152-L157) | `Frame::Settings { load_models: true }` returns `.take(2048)` model IDs only—discarding context length, max output tokens, pricing, and capability metadata. |

#### 3.2 Workspace Sandbox, File Operations & Shell Runner
| Severity | Location | Finding |
|---|---|---|
| **Critical** | [`src/workspace/view.rs`](../src/workspace/view.rs#L118-L322) | `search`, `git_status`, `git_diff`, and `execute_command` each call `audited_sandbox()` + `walk(..., audit = true)` + `snapshot()`. Even a read-only search recursively deep-copies the workspace (up to `MAX_ENTRIES = 8192`, `MAX_COPY = 128 MiB`, `MAX_COPY_FILE = 32 MiB`), spawns `icacls.exe`, and provisions an AppContainer profile. |
| **Critical** | [`src/workspace/view.rs`](../src/workspace/view.rs#L92-L100) | `walk()` increments entry counts **before** checking `!workspace.allows(&child)` and does not respect `.gitignore`. On medium repos (`target/`, `node_modules/`, `references/`), read tools immediately fail with `Error::Limit`. |
| **Critical** | [`src/workspace/files.rs`](../src/workspace/files.rs#L202-L232), [`src/workspace.rs`](../src/workspace.rs#L491) | `edit_file` and `write_file` (with `revision`) **never write to workspace files on disk**—always returning `"edit": "unapplied"`. `Mutation::proposal` holds only **one** `Option<Arc<Proposal>>`, overwriting prior edits so multi-file edits cannot even be previewed/tested together via `use_preview = true`. Desktop UI ([`view.rs`](../src/bin/desktop_ui/view.rs#L1129-L1144)) has no Apply button. |
| **High** | [`src/workspace/files.rs`](../src/workspace/files.rs#L166-L184) | `edit_file` relies strictly on exact matching after uniform LF/CRLF normalization. No fuzzy matching, smart-quote/whitespace normalization, multi-edit batches, or near-match diagnostics. |
| **High** | [`src/workspace/files.rs`](../src/workspace/files.rs#L62-L68) | `read_file` checks `size > READ_OUTPUT` (`8192`) **before** adding the first line—so any single line >8 KiB (e.g., minified JS/JSON) returns **0 lines** and `next_line = None`. |
| **High** | [`src/workspace/view.rs`](../src/workspace/view.rs#L538) | `git_metadata()` hard-fails on linked worktrees/submodules (where `.git` is a file), SHA-256 repos, or `.git` directories exceeding `128 MiB`. |
| **Medium** | [`src/workspace/view.rs`](../src/workspace/view.rs#L48), [`L312`](../src/workspace/view.rs#L312), [`runner.rs`](../src/workspace/runner.rs#L308) | `list_files` is single-directory only (`16 KiB` cap). `execute_command` hardcodes `cmd.exe /D /S /C`, fixed `45 s` timeout, and `OUTPUT_LIMIT = 48 KiB` without disk spill, tail preservation, streaming output, or backgrounding. |

#### 3.3 Agent Loop, Tool Schemas, Context & Provider Codec
| Severity | Location | Finding |
|---|---|---|
| **High** | [`src/agent.rs`](../src/agent.rs#L826-L875) | `execute_batch()` executes all tools strictly sequentially—blocking parallel execution of read-only tools (`read_file`, `list_files`, `search`, `git_*`), delaying start until after full stream end, and never checking `steering` mid-batch. |
| **High** | [`src/tools.rs`](../src/tools.rs#L8-L67) | `ToolDefinition` only supports flat object schemas over scalar `FieldType::{String, Integer, Number, Boolean}` with `additionalProperties: false`—no per-field descriptions, enums, arrays, or nested objects. |
| **High** | [`src/agent.rs`](../src/agent.rs#L128-L138) | `RunLimits::for_model` defaults to `200_000` context / `32_768` output and clamps via `.min()`, overriding larger catalog models unless hardcoded (`"baidu/ernie-5.5-flash-preview:free"` -> `1_024_000` / `921_600`). |
| **High** | [`src/agent.rs`](../src/agent.rs#L335-L355), [`L463`](../src/agent.rs#L463) | Recovery/repetition/deadline nudges push trailing `Role::System` messages at the end of `instructions`, which non-OpenAI upstreams behind OpenRouter frequently reject or penalize on cache hits. |
| **High** | [`src/agent.rs`](../src/agent.rs#L356-L373), [`L433-L446`](../src/agent.rs#L433-L446) | Context token overflow returns `RunError::Limit("context tokens")` without shrinkage/compaction retry or provider-error classification. `FinishReason::Length` discards calls/reasoning/continuation and fails permanently (`RunError::Truncated`) after a single recovery attempt. |
| **High** | [`src/agent/context.rs`](../src/agent/context.rs#L143-L226) | Token estimation computes `serde_json::to_string(msg).len().div_ceil(4)` on **all** messages—ignoring provider-reported `TokenUsage` and inflating token estimates enormously if base64 images exist. Compaction `summarize()` performs purely heuristic 180-char excerpt slicing with no structured handoff, file tracking, or prompt-cache awareness. |
| **High** | [`src/openrouter.rs`](../src/openrouter.rs#L173), [`src/model.rs`](../src/model.rs) | Only HTTP `429 | 503` are retried (missing `500/502/504`, transport drops/`ModelError::Interrupted`). `ToolChoice` only models `None`. Requests emit no prompt cache hints (`cache_control`) or thinking/effort selector. |

#### 3.4 Persistence & GPUI Desktop UI
| Severity | Location | Finding |
|---|---|---|
| **Medium** | [`src/session/sqlite/schema.sql`](../src/session/sqlite/schema.sql#L66-L69), [`feed.rs`](../src/session/sqlite/feed.rs#L78-L85), [`journal.rs`](../src/session/sqlite/journal.rs#L112-L142) | `usage` numbers stored as `TEXT`. `navigation()` only sets titles for `chat-auto-%`, caps at 500 sorted by `s.id DESC`, and lacks FTS5 search, rename, or delete. No artifact retention/GC. `load_branch` uses an uncached recursive CTE on every attach/finish. |
| **High** | [`src/bin/desktop_ui/mod.rs`](../src/bin/desktop_ui/mod.rs), [`view.rs`](../src/bin/desktop_ui/view.rs), [`input.rs`](../src/bin/desktop_ui/input.rs) | Despite solid responsive docks & animation work in [`motion.rs`](../src/bin/desktop_ui/motion.rs), the UI is missing documented [`phase-4.md`](phase-4.md) and [`architecture.md`](architecture.md) features: workspace directory picker (`current_dir()` only), protected-paths editor, Retry/Continue buttons (`Ctrl+R` / `Ctrl+Shift+R`), New Window, Fork/Branch UI, Apply Patch controls, live streaming tool progress (shows only post-batch), token/context/cost footer, selectable/copyable assistant text, Markdown tables/links/blockquotes + syntax highlighting, `@path` / `/` autocomplete, and multiline Up/Down + Undo/Redo in `Input`. |

---

## Part B: Cross-Repo Architectural Comparison

| Dimension | **OPTIMAL** | **opencode** (v2 Effect + `cli-rs`) | **pi** (`pi-mono`) | **omp** (`oh-my-pi` v19.1.1) |
|---|---|---|---|---|
| **Core Stack** | Pure Rust engine + Reqwest + `rusqlite` + GPUI desktop | TS Effect v4 server + Electron/SolidJS GUI + 17-crate Rust CLI/TUI (`cli-rs`) + Rust PTY daemon | Pure TypeScript (`agent`, `ai`, `coding-agent`, `tui`, `durable`, `codemode`) | TypeScript orchestration + **12 native Rust N-API crates** (`iso`, `edit`, `xfs`, `ast`, `diff`, `shell`, `vcs`, `vfs`, etc.) |
| **OS Sandbox & File Safety** | Windows AppContainer + Job Object + NTFS handle-pinning (`Root`), reparse/hardlink/ACL checks | **No local shell sandbox**; AST shell scanner + external-dir checks + worktrees/remote workspaces | **No local shell sandbox**; canonical `realpath` `FileMutationQueue` only | Approval tiers (`yolo` default) + Rust [`crates/iso`](../references/omp/crates/iso/src/lib.rs) CoW (`WindowsBlockClone`, `Projfs`, `Overlayfs`) |
| **Workspace Reads & Search** | Full recursive copy (`8192` cap) + `icacls` per search/git call; no `.gitignore`; empty >8 KB line bug | `ripgrep` (`--no-config`), 2k char/line clamp; `read` negative offset & `2000` lines / `50 KiB` | `rg` + `fd` subprocesses; streaming chunked `read` + head/tail truncation (`50 KiB` / `2000` lines) | Pure-Rust [`crates/xfs`](../references/omp/crates/xfs/src/fs/native/windows.rs) (`NtCreateFile` relative to parent handle + `NtQueryDirectoryFile` + `.gitignore` + `grep-searcher`/PCRE2) + [`crates/ast`](../references/omp/crates/ast/src/lib.rs) summaries |
| **Editing Engine** | Unapplied-only single-slot diff (`edit_file`); exact match only; no Apply UI | 3-tier match (exact -> trimmed -> normalized), `missHint`, LCS line endings, BOM, multi-file `patch`, `KeyedMutex` | Disjoint `edits[]` batch, NFKC/smart-quote fuzzy match, line widening, BOM/CRLF, `file-mutation-queue` | 5 modes (`Replace`, `Patch`, `ApplyPatch`, `Hashline`, `Sloppy`), Myers/Hyyrö fuzzy match, `EditStore` seen-line provenance, streaming JSON previews, tree-sitter regression check + `smol` auto-repair |
| **Agent Loop & Concurrency** | Explicit `RunState`; sequential batch only; `100 ms` approval poll; global 1-run lock | Per-session [`run-coordinator.ts`](../references/opencode/packages/core/src/session/run-coordinator.ts) + [`inbox.ts`](../references/opencode/packages/core/src/session/inbox.ts) (`steer` vs `queue`); concurrent streaming tool fibers; 2 length continuations | [`agent-loop.ts`](../references/pi/packages/agent/src/agent-loop.ts): steering + follow-up queues; **2-phase sequential preflight -> concurrent run -> ordered commit**; trunc-tool-call guard | `shared` readers vs `exclusive` barrier + **speculative mid-stream execution** ([`speculative-execution.ts`](../references/omp/packages/agent/src/speculative-execution.ts)) + live steering |
| **Tokens & Compaction** | `bytes / 4` over JSON (`serde_json`); 180-char heuristic excerpts | Measured + `chars/4 * 1.15` output fit; bg precompute (`60s` lead); `[0.85..0.35]` shrink + detail degradation + native compaction | Hybrid (`last usage.totalTokens` + tail `chars/4`); 27-pattern + silent overflow recovery; branch summaries | 5-tier cascade (`remote -> snapcompact -> handoff -> shake -> soft`) + cache-lookback-aware `pruning` + supersede pruning |
| **Providers & Prompt Cache** | OpenRouter only; 429/503 retries; no `cache_control`; trailing `Role::System` nudges | `@opencode/ai` + WS transport; gateway `cache-policy` (`anthropic/`, `qwen/`); 10 retries + 1h unreachable budget | 10 APIs / 42 providers; [`transform-messages.ts`](../references/pi/packages/ai/src/api/transform-messages.ts) cross-provider orphan/sig repair; [`transcript.ts`](../references/pi/packages/ai/src/utils/transcript.ts) `SystemMessage` diff; `cache-warming` economics | KDL v2 model taxonomy rules, `auth` credential rotation, role fallback chains, Fireworks/Codex/Claude reset recovery |
| **Persistence & Undo** | Event-sourced SQLite + `branches` + atomic `tool_calls`; IPC `55 ms` poll | SQLite Drizzle (`WAL`, `bus` seq projection) + SSE `Queue.dropping(4096)` + **isolated Git shadow `Snapshot` & `/undo`** | Append-only JSONL v3 tree + branch-local `context_edit` (`/tree`, `/fork`) | Pluggable storage (`SQLite` WAL, `Pg/MySQL`, `Redis`), FTS5 `transcripts.db`, `agent.db` perf TPS/TTFT, selective line commit journal |
| **Tools, MCP & Extensions** | 8 fixed scalar workspace tools; no MCP, skills, web, or subagents | `shell` auto-background, `subagent` outbox, `webfetch`/`websearch`, `todowrite`, Skills, MCP (+ Resources/Events), Luau/TS plugins, Code Mode | `bash`/`ps`, QuickJS WASM `codemode`, BM25 `tool_search`, lazy non-blocking MCP + OAuth, `SKILL.md`, extensions | In-process forkless Rust [`crates/shell`](../references/omp/crates/shell/src/shell.rs) VM + ~90 builtins, `ast_grep`/`ast_edit`, built-in LSP diagnostics, DAP `debug`, `web_search` (15 providers), IRC swarm + WorkPool |

---

## Part C: Prioritized Changes to Pick from `opencode`, `pi`, and `omp`

Every adoption below preserves OPTIMAL's pure-Rust stack, OS-level Windows confinement, and [`docs/adr.md`](adr.md) scope guardrails.

### Phase 0: Immediate Baseline Fixes
1. Fix [`rust-toolchain.toml`](../rust-toolchain.toml#L2) (`channel = "1.100.0"`) so `cargo` / `clippy` run cleanly without overriding `RUSTUP_TOOLCHAIN`.
2. Move `mod permission_tests` to the end of [`src/bin/desktop_ui/mod.rs`](../src/bin/desktop_ui/mod.rs#L136) to clear `-D clippy::items-after-test-module`.
3. Diagnose and fix the 3 failing scoped Git view tests in [`src/workspace/tests.rs`](../src/workspace/tests.rs#L175) (`"Git could not inspect the scoped repository view."`).
4. Add `/references/` to [`.gitignore`](../.gitignore).

---

### Phase 1: Remove Service, Agent Loop & OpenRouter Bottlenecks (`pi` + `opencode`)

1. **Per-Session Coordination, Cached Model Catalog & Reactive Event Push**  
   *Pick from `opencode`:* [`run-coordinator.ts`](../references/opencode/packages/core/src/session/run-coordinator.ts), [`bus.ts`](../references/opencode/packages/core/src/bus.ts), [`event-feed.ts`](../references/opencode/packages/server/src/event-feed.ts), [`models-dev.ts`](../references/opencode/packages/core/src/models-dev.ts), [`cli-rs/crates/api/src/events.rs`](../references/opencode/packages/cli-rs/crates/api/src/events.rs), [`cli-rs/crates/store/src/changes.rs`](../references/opencode/packages/cli-rs/crates/store/src/changes.rs).
   - Replace `Service::live` global run lock ([`src/service.rs`](../src/service.rs#L226)) with a `HashMap<SessionKey, Execution>` coordinator; only mutating operations acquire the canonical workspace lock (`ADR-007`).
   - Cache OpenRouter `/models` metadata in SQLite/KV with a 5-15 minute TTL (and bundled fallback), exposing `context_tokens`, `max_output_tokens`, pricing, and supported features to both `Agent` and `Desktop`.
   - Replace `55 ms` SQLite `feed()` polling and `100 ms` `wait_for_decision()` polling with a `tokio::sync::broadcast` / `Notify` wakeup channel triggered when journal writes commit, using OpenCode's Rust `events::Event::merge` delta-folding and `Dirty`/`Touched` bitmask invalidation.

2. **Full JSON Schema Tools + Pi's 2-Phase Parallel Tool Runner**  
   *Pick from `pi`:* [`agent-loop.ts`](../references/pi/packages/agent/src/agent-loop.ts), [`file-mutation-queue.ts`](../references/pi/packages/coding-agent/src/core/tools/file-mutation-queue.ts).
   - Replace flat `FieldType` maps in [`src/tools.rs`](../src/tools.rs#L8-L67) with nested JSON Schema definitions (arrays, nested objects, enums, field descriptions).
   - Tag each tool `ExecutionMode::SharedRead` vs `ExclusiveWrite` (plus per-canonical-path mutex serialization so parallel writes to distinct files succeed safely while same-file writes never race).
   - Execute batches in 3 phases: (1) sequential arg validation + approval prompt resolution; (2) concurrent execution of `SharedRead` calls (`FuturesUnordered`/`JoinSet`, checking cancellation/steering between completions); (3) deterministic transcript/SQLite commit in call order.

3. **Dynamic Model Limits, Truncated Tool-Call Safety & Prompt-Cache Hints**  
   *Pick from `pi` + `opencode`:* [`agent-loop.ts`](../references/pi/packages/agent/src/agent-loop.ts), [`transcript.ts`](../references/pi/packages/ai/src/utils/transcript.ts), [`retry.ts`](../references/pi/packages/ai/src/utils/retry.ts), [`cache-policy.ts`](../references/opencode/packages/ai/src/cache-policy.ts), [`model-request.ts`](../references/opencode/packages/core/src/session/model-request.ts), [`model-retry.ts`](../references/opencode/packages/core/src/model-retry.ts).
   - Remove hardcoded `"baidu/ernie-5.5-flash-preview:free"` special-casing in [`src/agent.rs`](../src/agent.rs#L128-L138); size `max_context_tokens` dynamically from catalog metadata and dynamically fit `max_output_tokens` via OpenCode's `outputLimit` headroom formula.
   - Replace trailing `Role::System` recovery/deadline messages ([`src/agent.rs`](../src/agent.rs#L335-L355), [`L463`](../src/agent.rs#L463)) with folded system context or structured `User` notices (`pi` `collapseSystemMessages`) to stay compliant with OpenRouter upstream providers and protect KV caches.
   - On `FinishReason::Length`, never execute partial tool calls (`failToolCallsFromTruncatedMessage`), synthesize retryable error tool results, and allow multiple text continuations (2+).
   - Broaden [`src/openrouter.rs`](../src/openrouter.rs#L173) retry classification using `model-retry.ts` + `pi`'s `retry.ts`: retry `429/500/502/503/504/520/524/525`, transport resets (`ModelError::Interrupted`), and unreachable network errors while excluding non-retryable billing/quota 429s.
   - Add OpenRouter gateway-aware `cache_control: ephemeral` breakpoints (`anthropic/` and `qwen/` upstreams, tools + system + message tail) and `prompt_cache_key` in [`src/openrouter/codec.rs`](../src/openrouter/codec.rs).

---

### Phase 2: Copy-Free Read Tools, Windows CoW Sandboxes & Production Editing (`omp` + `opencode` + `pi`)

1. **Zero-Copy Windows Search/Listing & CoW AppContainer Isolation**  
   *Pick from `omp` Rust crates:* [`crates/xfs/src/fs/native/windows.rs`](../references/omp/crates/xfs/src/fs/native/windows.rs), [`crates/xfs/src/grep/engine.rs`](../references/omp/crates/xfs/src/grep/engine.rs), [`crates/iso/src/lib.rs`](../references/omp/crates/iso/src/lib.rs), [`windows_block_clone.rs`](../references/omp/crates/iso/src/windows_block_clone.rs), [`projfs.rs`](../references/omp/crates/iso/src/projfs.rs), [`crates/vcs/src/lib.rs`](../references/omp/crates/vcs/src/lib.rs).
   - **Read tools (`search`, `list_files`, `git_status`, `git_diff`)**: Eliminate workspace cloning, `snapshot()`, and `icacls.exe` entirely for read-only inspection. Walk via OPTIMAL's pinned NTFS `HANDLE`s (`NtCreateFile` / `NtQueryDirectoryFile` style from `omp/crates/xfs`), prune `.gitignore` + excluded directories **before** counting entries, run in-process `grep-searcher`, and query Git via `gix` (`omp/crates/vcs`) so worktrees, `.git` files, and large repos work cleanly.
   - **Write sandbox (`execute_command`)**: Keep AppContainer + Job Object containment, and replace full-tree byte copies with `omp/crates/iso`'s tiered Windows Copy-on-Write strategy (`WindowsBlockClone` ReFS `FSCTL_DUPLICATE_EXTENTS_TO_FILE` -> `Projfs` -> hardlink/filtered fallback).

2. **Real Conditional Edits, Fuzzy Matching & AST Guardrails**  
   *Pick from `omp` + `opencode` + `pi`:* [`crates/edit`](../references/omp/crates/edit/src/lib.rs), [`crates/edit/src/fuzzy.rs`](../references/omp/crates/edit/src/fuzzy.rs), [`crates/edit/src/modes/hashline/syntax.rs`](../references/omp/crates/edit/src/modes/hashline/syntax.rs), [`opencode/tool/plugin/edit.ts`](../references/opencode/packages/core/src/tool/plugin/edit.ts), [`read-filesystem.ts`](../references/opencode/packages/core/src/tool/read-filesystem.ts), [`file-mutation.ts`](../references/opencode/packages/core/src/file-mutation.ts), [`pi/core/tools/edit-diff.ts`](../references/pi/packages/coding-agent/src/core/tools/edit-diff.ts).
   - Enable actual atomic workspace writes for `edit_file` / `write_file` when `allow_write` & approval succeed (replacing `"edit": "unapplied"` dead-end, or storing multi-file `BTreeMap<PathBuf, Proposal>` proposals in `Mutation` alongside Desktop Apply/Reject actions).
   - Add batch `edits: [{ old_text, new_text }]`, multi-tier matching (exact -> Unicode/whitespace normalized `normalizeForFuzzyMatch` -> Hyyrö bit-parallel Levenshtein), LCS per-line CRLF/LF preservation, UTF-8 validity & BOM preservation (`InvalidUtf8Error`), and near-match `missHint` diagnostics.
   - Optionally add `omp`'s fast tree-sitter `parses_cleanly` regression warning after edits.
   - Fix `read_file` ([`src/workspace/files.rs`](../src/workspace/files.rs#L62-L68)) to clamp single long lines (`MAX_LINE_LENGTH = 2_000`) instead of returning 0 lines past `8 KiB`, and support negative tail offsets (`offset = -100`) and recursive glob `list_files`.

3. **Shell Streaming, Configurable Timeouts & Disk Artifact Spill**  
   *Pick from `opencode` + `pi` + `omp`:* [`tool/plugin/shell.ts`](../references/opencode/packages/core/src/tool/plugin/shell.ts), [`tool-output.ts`](../references/opencode/packages/core/src/tool-output.ts), [`output-accumulator.ts`](../references/pi/packages/coding-agent/src/core/tools/output-accumulator.ts), [`streaming-output.ts`](../references/omp/packages/coding-agent/src/tools/streaming-output.ts).
   - Support configurable `timeout` + `background` mode + shell selector (`pwsh`/`powershell`/`cmd`) in `execute_command`, stream output deltas to the UI while running, and spill oversized outputs (`> 50 KiB` / `2000` lines) to retention-managed artifacts returning a grapheme-safe **head+tail** preview + artifact ID so compiler errors at the tail are never clipped.

---

### Phase 3: Hybrid Token Tracking, Tiered Compaction, Shadow Snapshots & Policy Lattice

1. **Provider-Anchored Tokens, Cache-Safe Pruning & Overflow Recovery**  
   *Pick from `pi` + `omp` + `opencode`:* [`pi/compaction.ts`](../references/pi/packages/coding-agent/src/core/compaction/compaction.ts), [`pi/overflow.ts`](../references/pi/packages/ai/src/utils/overflow.ts), [`omp/pruning.ts`](../references/omp/packages/agent/src/compaction/pruning.ts), [`omp/shake.ts`](../references/omp/packages/agent/src/compaction/shake.ts), [`opencode/compaction.ts`](../references/opencode/packages/core/src/session/compaction.ts).
   - Compute context usage as **last valid assistant `usage.prompt_tokens + output` + `bytes.div_ceil(4)` over trailing messages only** (with constant image token budgets rather than base64 JSON length).
   - Before paying for an LLM summary, prune superseded `read_file` outputs (`isCompleteReadResult`) and offload old tool results/large fenced blocks (`shake`) **only beyond `cacheWarmSuffixTokens`** so warm prompt caches are preserved.
   - Replace 180-char heuristic `summarize()` with `opencode`'s structured LLM handoff template (`Objective`, `Requirements`, `Decisions`, `Work State`, `Next Move`, `Relevant Files`) + `pi`'s `<read-files>` / `<modified-files>` tracking, plus `opencode`-style `[0.85, 0.7, 0.5, 0.35]` progressive overflow recovery.

2. **Isolated Git Shadow Snapshots & Non-Destructive `/undo`**  
   *Pick from `opencode`:* [`snapshot.ts`](../references/opencode/packages/core/src/snapshot.ts), [`session/revert.ts`](../references/opencode/packages/core/src/session/revert.ts).
   - Follows [`docs/adr.md`](adr.md#L72) ("use Git worktrees or explicit snapshots when necessary"): maintain an isolated bare Git snapshot store under OPTIMAL's app data dir capturing pre-turn trees concurrently with LLM streaming start, unlocking clean per-step diff inspection and true file + transcript `/undo` (`stage`/`clear`/`commit`) without polluting the user's Git history.

3. **Persistent Wildcard Permission Rules + Tree-Sitter Shell Preflight**  
   *Pick from `opencode`:* [`permission/policy.ts`](../references/opencode/packages/core/src/permission/policy.ts), [`permission/saved.ts`](../references/opencode/packages/core/src/permission/saved.ts), [`permission.ts`](../references/opencode/packages/core/src/permission.ts), [`shell/parse.ts`](../references/opencode/packages/core/src/shell/parse.ts).
   - Keep AppContainer execution, and layer a `deny > ask > allow` rule lattice (case-insensitive paths on Windows) with SQLite `"Allow always"` prefix rules (`"cargo test *"`, `"git status *"`), reject-with-feedback steering (`CorrectedError`), and tree-sitter command scanning (`UnverifiableError` fail-closed when opaque commands encounter deny rules).

---

### Phase 4: GPUI Desktop Polish & Staged Extensibility (`ADR-010`)

1. **Complete GPUI Workbench Controls & UX**  
   *Pick from `pi`, `opencode`, `omp`:* [`pi/modes/interactive/diff.ts`](../references/pi/packages/coding-agent/src/modes/interactive/components/diff.ts), [`pi/tui/editor.ts`](../references/pi/packages/tui/src/components/editor.ts), [`omp/crates/edit/src/stream_json.rs`](../references/omp/crates/edit/src/stream_json.rs), [`opencode/ui/markdown.rs`](../references/opencode/packages/cli-rs/crates/ui/src/markdown.rs), [`opencode/ui/diff.rs`](../references/opencode/packages/cli-rs/crates/ui/src/diff.rs).
   - Deliver missing features promised in [`docs/phase-4.md`](phase-4.md) and [`docs/architecture.md`](architecture.md): workspace folder picker, protected-paths UI, Retry/Continue (`Ctrl+R`/`Ctrl+Shift+R`), New Window, Fork & Branch switcher, session search (`SQLite FTS5`) / rename / delete, and Apply/Reject patch controls.
   - Surface live streaming tool execution + incremental JSON diff previews (`ArgStream`), intra-line word diffs (`renderIntraLineDiff` separating common indent), token/cache%/cost footer, thinking/reasoning-effort selector (`Shift+Tab`), copyable/selectable responses, rich Markdown (tables, links, blockquotes, syntax highlighting), `@file` / `/` composer autocomplete, `Enter` steer vs `Ctrl+Q` follow-up vs `Alt+Q` dequeue, and large paste collapsing (`[paste #N +L lines]`).

2. **Extensibility Per `ADR-010` (Skills -> Lazy Rust MCP)**  
   *Pick from `pi` + `opencode`:* [`pi/skills.ts`](../references/pi/packages/coding-agent/src/core/skills.ts), [`opencode/skill.ts`](../references/opencode/packages/core/src/skill.ts), [`instruction-discovery.ts`](../references/opencode/packages/core/src/instruction-discovery.ts), [`pi/extensions/mcp`](../references/pi/packages/coding-agent/src/extensions/mcp/index.ts), [`pi/extensions/tool-search`](../references/pi/packages/coding-agent/src/extensions/tool-search/tool.ts).
   - **Stage 1**: Walk workspace hierarchy + global config for `AGENTS.md` / `CLAUDE.md` and `SKILL.md` skills (honoring `.gitignore`, advertised via XML `<available_skills>` and loaded on demand).
   - **Stage 2**: Add pure-Rust MCP (stdio + Streamable HTTP) with **lazy non-blocking startup** and **BM25 `tool_search` deferred loading** so external MCP servers neither delay prompt startup nor exhaust context windows.

---

### Guardrails: What **Not** to Pick

Per the non-negotiable scope boundaries in [`docs/adr.md`](adr.md#L68-L74):
- **Do not introduce Node/Bun/TypeScript or Electron/WebViews**: Port the algorithms, schemas, and Rust crate patterns directly into OPTIMAL's native Rust engine + GPUI client.
- **Do not weaken local OS sandboxing**: Keep NTFS handle-pinning and AppContainer + Job Object enforcement (`opencode` and `pi` skip local OS sandboxing; OPTIMAL should accelerate isolation via CoW clones, never remove it).
- **Defer heavyweight agent-swarm, `eval` JS/Python VMs, and `snapcompact` PNG archiving** until OPTIMAL's core loop, CoW sandbox, writable `edit_file`, push event bus, and Desktop UI reach full daily-driver reliability.

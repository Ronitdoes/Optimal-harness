# Optimal agent capabilities — design notes

See [managed browsing](../phase-2.md#managed-browser) for embedded tabs and manual handoff, and [computer use](../phase-2.md#computer-use) for the built-in skill and bundled Cua driver. This document describes the broader design. A managed browser download fallback, persistent screenshot artifacts and in-process native desktop drivers remain proposals.

Scope of these notes:

1. **Computer use** — the first pillar we drilled into, with an agreed browser-first slice.
2. **Skills and MCP** — [current support](../phase-2.md#skills) and proposed extensions.
3. **Orchestrator** — brainstorm.
4. **Cost in the context window** — brainstorm.
5. **Additional features, sequencing, and constraints** from `AGENTS.md`.

---

## Where Optimal stands today

Grounding for all four pillars:

- One GPUI desktop process hosts the Tokio service; SQLite is the durable store; one writer per profile.
- A single-session agent loop in `crates/core/src/agent/` with typed tool definitions, validation, grants, approvals, stop conditions, plan mode, compaction and durable journal claims/receipts.
- `crates/workspace` owns paths, Git, processes, undo, revision checks and native platform mechanics for Windows and Unix.
- Sessions have branches and forks. Automation (saved workflows, schedules, authenticated local API) submits work to the same runtime.
- `TokenUsage` already records prompt/completion/cached/cache-creation tokens per model attempt, including hidden compaction calls, and stores an optional provider-reported `cost`. The `usage` table exists. The context viewer shows tokens, breakdown and cache metrics.
- The embedded service supports [skills](../phase-2.md#skills), [MCP tools](../phase-2.md#mcp-servers) and [named subagents](../phase-2.md#subagents). A pricing catalog remains a proposal.
- Tools return JSON text (`ToolOutcome`). Browser screenshots use a temporary user-role image after the tool result for compatible models.

---

## Unifying idea: capabilities

Every way the agent reaches outside its current sandbox — built-in tools, MCP tools, skill scripts, computer-use actions, delegated child sessions — should go through the same pipeline:

**describe → grant → dispatch-time check → approval → structured result → durable receipt.**

The four features are new capability families on that pipeline. Do not build a grand framework: a small capability descriptor and registry (what it is, what it can touch, grant class, how calls are shown, how cost is attributed) is enough. This is what keeps plan mode, automation caps, protected files and orchestrator children from each re-implementing permission logic.

---

## 1. Computer use

### 1.1 Agreed first slice (browser-first)

Decisions already made for the first usable version:

| Decision | Choice |
|---|---|
| First driver | Browser via Chrome DevTools Protocol (CDP), on a shared computer-control layer |
| Native desktop driver | Windows next on the same layer, then macOS, then Linux X11 |
| Grant style | Instance-scoped grant; ordinary actions auto-run once interaction is granted |
| Containment | Live desktop, Optimal-managed browser with its own ephemeral profile |
| Browser binary | Detected Chromium-family browser (Edge, Chrome, Brave), with opt-in managed Chromium fallback |
| Origin policy | Approve each new origin once per session; workspace localhost origins may be pre-allowed at consent; redirects and popups included |
| Profile lifetime | Ephemeral per run — cookies and logins vanish when the grant ends |

**Observable result:** with a browser grant active, the agent can open a visible, Optimal-managed browser, observe a compact page snapshot with optional screenshot, and click/type/navigate within granted origins — with every step shown in the timeline, a live stop/revoke control, and the user able to take over at any time.

**Behavior that stays unchanged:** without a grant, no browser tools appear in the prompt or run. Full Control does not imply browser control. Plan mode stays read-only. Scheduled automation cannot start browser control in v1.

### 1.2 Shared computer-control layer

Owned primarily by runtime + core, independent of the browser driver:

- **Controller lease** — one controller per machine at a time. A second session/child gets a typed busy result instead of racing for control.
- **Ephemeral grants** — `ComputerGrant { apps/instance, allow_actions, origin policy, expires }`. A separate permission dimension, not part of Full Control and not workspace-path-scoped (it is machine-level).
- **Consent protocol** — the desktop asks the user before any control; grants die with the run, lock screen, or service restart.
- **Observation handles** — in-memory, scoped to the active controller and run; expire or are invalidated on scope/state change. Never durable across restart.
- **Dispatch-time verification** — before anything is injected: grant active, lease owned, snapshot current, target in scope, human not in control, target not blocked.
- **Action claims and receipts** — journal a claim before dispatch and a receipt after, reusing the existing durable journal rules.
- **Artifacts** — screenshots and captured observations stored by reference with byte caps and retention; excluded from diagnostics, benchmarks and shared fixtures.
- **Pause / stop / handoff / revoke** — authorization and cancellation owned by the runtime, not the driver.
- **Budgets** — max actions, screenshots, elapsed time, consecutive failures, all as core stop conditions.
- **Observation windowing** — only the newest one or two observations keep images in the active model context; older ones are rewritten to one-line text summaries by request assembly/compaction.

Model-facing tools are tailored per driver; browser and native share the controller, grant, observation, approval, artifact and journal layer.

### 1.3 Managed browser

- **Instance:** launched by Optimal as a visible, headed window with a clear agent label. Its own browser instance, never a tab in the user's normal browser.
- **Profile:** temporary `--user-data-dir`; deleted when the grant ends. If the user logs in during a handoff, that session lasts until stop/revoke, and the consent dialog says so.
- **Debug transport:** `--remote-debugging-pipe`. No listening debugging port.
- **Process ownership:** spawned and reaped by the existing process-supervision path; crash, cancel, stop, release, app quit and restart all close the browser and clean up the temporary profile.
- **Binary:** detect an installed Chromium-family browser (Edge, Chrome, Brave); if none is found, offer a managed Chromium download as an explicit fallback, with checksum and opt-in.
- **Not in v1:** attaching to the user's running browser (Chrome blocks remote debugging on the default profile), persistent profiles, headless mode, Firefox/WebKit.

### 1.4 Tool contract

Two model-facing tools, injected only while a browser grant is active.

**`browser_observe`** — default page or a specific tab. Returns:

- URL, title, viewport, scroll position, focused element.
- A compact element snapshot with numbered refs: role, accessible name, state, value. Password values are never included. Frames and shadow DOM are in scope from day one.
- Landmarks and headings for orientation.
- Diagnostics since the last step: console errors, page errors, failed requests.
- Optional downscaled viewport screenshot with ref overlays (only when the model accepts images).
- Long pages are capped and report truncation plus how to request more.

**`browser_act`** — one action per call against an `observation_id` + element ref:

- Actions: `click`, `type`, `press_key`, `select_option`, `scroll`, `hover`, `navigate`, `back`/`forward`, tab actions (`new_tab`, `switch_tab`, `close_tab`), and `wait_for` (element/text/URL/load state/network idle; timeout; cancellation-aware).
- Input uses trusted CDP input events (`Input.dispatchMouseEvent`, `Input.insertText`, key events), not JS value mutation, so real apps behave normally.
- Returns a receipt **and a fresh observation**, so verification happens in the same step by default.

**Ref verification at dispatch** (same rules native will reuse): observation belongs to the active controller/run; frame and document identity still current; node still connected; same role/name; visible and enabled; target origin still allowed; human has not taken over. Otherwise typed failure (`stale_observation`, `out_of_scope`, `user_has_control`, …) and nothing is dispatched.

**Image observations:** tool results are JSON text today and adapters encode images only on user-role messages. The first slice includes the core/provider extension: a bounded image observation attachment (synthetic user step or native tool-result images where supported), gated on model vision capability. Text-only models get snapshot-only observations.

### 1.5 Permissions and safety

**Grant:** ephemeral, for the managed browser instance, per run. Includes `allow_actions` and an origin policy. Not implied by Full Control. Unavailable in plan mode. Not startable by scheduled automation in v1.

**Actions inside allowed origins auto-run** under the control strip and stop controls: navigate, click, type, scroll, hover, keys, tabs, waits.

**Fresh approval bound to exact observation + element + origin:**

- File uploads (shows local path and destination site).
- Downloads (saved only to a task artifact folder, never auto-opened; every download approved).
- Clipboard paste (clipboard is never auto-read).
- Leaving HTTP(S): custom protocols, `mailto:`, external app launches, genuinely external windows.
- Any action after a user handoff.
- Optional per-grant toggle: confirm form submissions (detected via submit events). Not sold as a security boundary, since any click can submit via JavaScript.

**Hard blocks and denied-by-policy (model cannot override):**

- Typing into password fields — blocked; the model must use `ask_user` handoff.
- Camera, microphone, geolocation, notifications, clipboard-read permission prompts — auto-denied via CDP permission overrides.
- JavaScript dialogs (`alert`/`confirm`/`prompt`) — reported and auto-dismissed, never answered with model text.
- Downloaded executables remain inert files and are never run.

**Origin policy:**

- First navigation to a new origin asks the user once per session, including redirects and popups.
- Workspace localhost origins may be pre-allowed in the consent dialog.
- Enforcement happens at the network layer for top-level navigations (Fetch interception), not merely as a check on the model's requested navigation.
- Denial produces a typed outcome.

**Untrusted content:** page text, DOM, console output and network responses never grant permissions or widen origins. `ask_user` answers, skills and MCP cannot widen scope either.

**Human priority:**

- Handoff via `ask_user`: the user logs in, solves 2FA/CAPTCHA, clicks continue; the agent resumes with a fresh observation.
- Any physical input in the browser window pauses the agent where the input monitor is available (Windows native first); Pause/Stop/Revoke are always available.
- Every pending action re-checks the lease and human-controlled state before dispatch.

### 1.6 Failure, recovery and durability

- Clicks, typing, navigation and form submissions are not auto-retried.
- Claim is journaled before dispatch; receipt after.
- If an action was sent but the follow-up observation failed: return an "applied, unverified" outcome and require the model to observe current state.
- Crash between claim and receipt → `outcome_unknown`; on restart the grant is gone, the browser is closed, and the user inspects before re-consenting.
- Lock screen, UAC secure desktop, session switch, display change, browser crash or window closure → typed paused/denied outcome; no blind retry loop.
- Cancel releases waits, held inputs, the lease, and reaps the browser process and temporary profile.

### 1.7 Context and cost

- Observations count as input tokens (including image tokens); the step timeline can show per-observation cost once pricing exists.
- Only the newest one or two screenshots keep images in the active prompt; older observations are text summaries.
- Skip re-sending an identical frame.
- One screenshot per observation, downscaled with a long-edge cap.
- Capture and encoding run off the GPUI render/input path.
- Budgets: max actions per run, max screenshots, max elapsed time, max consecutive failures. Repeated stale observations stop the run and ask the user instead of looping.

### 1.8 Testing and verification for the slice

- **Fake driver tests** (deterministic, no browser): grant filtering, plan-mode exclusion, stale observation, origin denial, hard blocks, approval binding and invalidation, human override, cancellation during waits, crash between claim and receipt, restart clears grant.
- **Scripted CDP tests against a loopback fixture site**: form, modal, iframe, shadow DOM, SPA route, delayed element, upload/download, JS dialog, password field, redirect, cross-origin link.
- **Provider contract tests** for the image observation path and capability gating.
- **Persistence checks:** fresh profile and older fixture; verify saved events, artifacts and decisions appear once.
- **Performance:** screenshot capture/encode off the render path; bounded snapshot payloads.
- **CI:** browser binary provisioned explicitly; where unavailable, tests report the facility unavailable distinctly from product failures.

### 1.9 Rollout after the first slice

1. **Windows native driver** on the same shared layer: UI Automation (trees and invoke/toggle/value patterns preferred over clicks), window client-area capture, `SendInput` fallback, foreground/window identity, DPI. Platform mechanics live in `crates/workspace`.
2. **macOS native**: AX API, `CGEventPost`, ScreenCaptureKit; Accessibility + Screen Recording TCC onboarding; secure input mode denies typing.
3. **Linux X11**: AT-SPI, XTest, XComposite capture. **Wayland documented unsupported** for global capture/input (possibly portal-based per-window later).
4. **Contained VM backend** for unattended QA — the only real security boundary; disposable machine with the app under test.
5. **Orchestrator QA/verifier worker** producing screenshot + console + network evidence.

Native design notes already agreed:

- App-scoped grant (application identity from executable path/package or bundle id, not window title).
- Observe vs act split; observation is cheap and can run while acting is denied.
- Semantic element actions preferred over pixel coordinates.
- Human control: stop hotkey, visible indicator, physical input pauses, handoff, one controller at a time.
- Hard blocks: password/secure fields, credential managers, UAC/OS security prompts, lock/login screens, user-blocked apps; those regions are blacked out in screenshots.
- Wait actions are condition-based, not blind sleeps.
- No automatic retries of non-idempotent actions.

### 1.10 Open items for the implementation plan

- Element-ref format and exact snapshot caps (elements, text bytes, items).
- How the new-origin prompt is represented (grant-scoped decision vs ordinary approval card) and its behavior when a navigation redirects.
- Per-protocol shape of image observations (synthetic user turn vs native tool-result images) and the provider capability matrix.
- Final tool definitions, new `ToolFailureCode` variants, event kinds, and whether any SQLite migration is needed beyond reusing `events`, `permissions` and `artifacts`.
- Whether physical-input pause works for the browser window on day one (Windows) or pause/stop only initially.
- Managed Chromium fallback download details (size, checksum, opt-in flow).
- Whether the optional "confirm form submissions" toggle is in slice 1 or deferred.

### 1.11 Ownership for computer use

| Layer | Responsibility |
|---|---|
| core | Tool contract + image observation attachment, approval classification and hard-block predicates, stop conditions, observation windowing in context assembly. No platform code. |
| workspace | Shared platform mechanics: browser driver (CDP, profile, process lifecycle), later UIA/AX/AT-SPI, capture, injection, fake driver. |
| runtime | Controller lease, grants/consent state, dispatch-time verification coordination, claims/receipts/events, artifact retention, pause/resume/cancel, protocol to desktop. |
| providers | Image attachment normalization per protocol; vision capability gating. |
| desktop | Consent dialog, origin prompts, control strip, pause/stop/revoke/handoff UI, step timeline with screenshots. No duplicated permission logic. |

---

## 2. Skills and MCP

The [workspace guide](../phase-2.md#skills) describes the shipped tool contracts. The following design goals include future work such as persistent connections, OAuth, project server trust and binary artifacts.

### Skills

- Procedural memory: a folder with `SKILL.md` (name, description, body) plus optional scripts, references and assets.
- Only name + description sit in the prompt; the body loads on demand via a load-skill tool. Progressive disclosure is the point: context and cost stay small.
- Follow the existing `SKILL.md` convention so skills can move between tools.
- Discovery roots: user-level skills directory plus project-level skills directory. Cached index keyed by hash/mtime; no first-frame scan.
- Skills are untrusted repo/user text: they shape behavior, never authority. Skill scripts run through the ordinary command tool with normal approvals. Plan mode stays read-only. Protected-file rules still apply.
- Active skill is visible in the UI; compaction keeps the active skill pointer; content hash detects edits; deterministic ordering preserves the cached prompt prefix.
- Skill invocation: explicit user command/mention or a model tool call. UI shows which skill is active.

### MCP

- Client owned by runtime (lifecycle, health, restart/backoff, idle shutdown, stderr capture).
- Transports: stdio first, then Streamable HTTP with OAuth tokens stored in the OS credential store.
- Started lazily on first use, never at startup. Never inherit the full environment: explicit env allowlist, secrets injected explicitly.
- Tools appear in the core registry namespaced `mcp__server__tool`, schema-validated, with output size caps. Images/audio/resources become artifact handles, not raw blobs.
- Handle tool-list changes at turn boundaries; deterministic ordering; cap totals.
- **Project MCP config is repo-controlled.** Opening a repo must never auto-launch a server or expose env. Require explicit user trust showing the exact command/URL. Server annotations like `readOnlyHint` are self-attested, not grants; plan mode allows only tools the user explicitly marked read-only.
- Cancellation sends the protocol cancel and reaps owned processes. Crash mid-call: read-like calls can be retried; mutating calls are `outcome_unknown` unless the server advertises idempotency.
- **Token pressure:** many MCP tools means huge tool schemas that pollute context and break cache. Deferred tool schemas + tool search/list on demand (the provider codec already has `defer_tools`) is effectively mandatory before broad MCP support.
- Synergy: a skill can say "to test the app, use the browser MCP and follow this checklist."

---

## 3. Orchestrator (brainstorm)

- **Shape:** a durable **Task** with a manager session and child sessions. You state a goal; it inspects the project, writes acceptance criteria and a plan, asks you to approve (at least the first time or over a spend threshold), spawns children, and verifies.
- Children are ordinary sessions — visible, reopenable, inspectable. The manager receives structured reports and artifact references, not raw transcripts, so its context stays small while children work in parallel fresh contexts.
- **Check the project first:** repo instructions (`AGENTS.md`), trust state, git state, toolchain, relevant skills. Existing `manage_tasks` planning is the prior art; orchestrator tasks and task-list items should share one notion of task/subtask/acceptance criteria.
- **Concurrency is the hard part.** Two child sessions writing the same checkout collide with workspace leases and revision checks. Options: read-only discovery/review workers in parallel with one writer; or each writer gets its own git worktree/branch and an integration step owned by the manager, with conflicts surfaced to the user. Start with the first.
- **Permissions:** child access = intersection of parent grant and task cap, never wider. The manager can deny or stop, never approve on the user's behalf. Approvals go to the user tagged with child + task context (safe ones batched). Automation-started tasks inherit the session cap and cannot expand it.
- **Verification is the product.** "Done" from a worker is a claim. A separate verifier (fresh context, ideally different prompt/model) checks each acceptance criterion against evidence: diff, test output, git status, screenshots. Bounded loop: worker → verify → fix, max N rounds, then escalate. Ambiguous criteria go to `ask_user` early.
- **Bounds:** v1 only the root can spawn; max depth 1–2; max concurrent/total children; wall-clock and token/dollar budget per child and task. Stop task = cancel subtree + reap owned processes. Durable tasks/links/budgets/statuses in SQLite; in-flight non-idempotent work stays `outcome_unknown` after crash.
- **Communication:** typed messages only — brief down, structured report up. No free-form agent chatter.
- **Roles:** strong manager/reviewer, cheaper workers; model roles per task.

---

## 4. Cost in the context window (brainstorm)

- **Pricing data:** dated per-model price records in the provider catalog: input, output, cache read, cache write, per million tokens; optional image/audio rates; optional user overrides. Prices change and resellers differ.
- **Three states:** reported (provider returned cost), estimated (tokens × pinned price snapshot), unknown/free/plan (show "included in plan" or "unpriced", never `$0.00` or a guess).
- **Pin the price snapshot/version** to each usage row so later price changes do not rewrite history. Old sessions show "unpriced" rather than backfilled guesses. Use integer micro-dollars, no float accumulation.
- **Count every billed call:** compaction summaries, retries, orchestrator children, extra MCP-driven turns, computer-use screenshots. Deduplicate across reconnect/replay. Record partial usage on cancellation when reported. Never infer usage from silence.
- **UI distinguishes two numbers people conflate:**
  - Current context: tokens/percent and "if sent now ≈ $X in".
  - Session spend: cumulative spend split by model and call kind (main / compaction / subagents), with cache savings and per-turn cost in the run summary.
- Do not split cost by context category (categories share the same input price). Split by model and call kind instead.
- Streaming shows pending until usage arrives.
- **Guardrails:** per-session and per-task spend caps with warn/pause; a reached cap prevents new calls from starting. This is what makes handing a goal to the orchestrator safe.
- **Performance:** aggregate in SQLite/service, bounded snapshot, update changed totals only; context view is a hot render path.
- **Privacy:** cost records store counts, model and price version — no prompt content.

---

## 5. Additional features worth considering

1. **Capability and permissions center** — one screen for built-in tools, MCP servers, skills, computer-use targets and subagent roles: enabled, grant scope, recent denials, spend.
2. **Deferred tool loading + tool search** — keeps context, cost and prompt cache intact as tools multiply.
3. **Contained profile / VM** — disposable environment for risky runs; automation and orchestrator default to contained where possible.
4. **Secrets broker + observation redaction** — per-server/tool secret injection; automatic masking in screenshots, clipboard, logs, MCP output; extend protected-file thinking to captured content.
5. **Artifact/evidence store with retention** — screenshots, reports, blobs by reference; small transcripts, auditable verification.
6. **Notifications and handoff** — finished task / child needs approval / computer use needs the user; tray notifications and takeover.
7. **Task replay and audit ledger** — one exportable, redacted timeline of actions, observations, approvals, evidence and cost.
8. **Model roles and escalation** — cheap workers, strong reviewer, escalate after repeated failures; later feed the cost meter back into routing.
9. **Deterministic test fixtures** — mock MCP server (stdio + HTTP; crash, cancel, oversize), synthetic GUI fixture app + fake driver, scripted multi-session orchestrator tests with temporary stores.
10. **Shared task/plan model** — orchestrator tasks and `manage_tasks` share task/subtask/acceptance criteria; an approved plan can seed an orchestrated task.
11. **Per-tool cost and latency accounting** — see which MCP server or skill is consuming context or money, and cap or disable it.

---

## 6. Suggested sequencing across pillars

- **Foundation:** capability descriptor + cost/price model + skill index. Cheap, and skills, MCP, subagents and the meter all build on it.
- **Cost meter + caps:** standalone, low risk, immediately visible. Needed for per-step computer-use cost display and orchestrator budgets.
- **Skills** (low platform risk, validates progressive disclosure) → **MCP** (process ownership, trust config, auth, deferred schemas) → **Orchestrator** (read-only delegation first, then worktree writers).
- **Computer use:** browser-first slice as agreed here → Windows native → macOS → Linux X11 → contained VM backend.
- Computer use was chosen as the first pillar to drill into; the order above is about implementation dependency, not priority.

---

## 7. Constraints from `AGENTS.md` that apply to all of these

- **Ownership stays:** core decides (delegation policy, validation, retries, approval gating, skill resolution, computer-use policy); runtime owns lifecycle/processes/SQLite/MCP/controller lease; workspace owns platform mechanics; providers own protocol/capability/pricing normalization; desktop only renders.
- **Plan mode is read-only even in Full Control.** Model output, skill text, MCP descriptions/results, web pages, screenshots and manager instructions are untrusted and cannot grant anything.
- **Automation and orchestrator children never expand access.**
- **Durable claims/receipts** before and after non-idempotent actions; `outcome_unknown` is a real state, never success by silence.
- **No discovery on the first frame**; lazy MCP, cached skill index, stable prompt prefix, bounded caches and outputs.
- **No comments except URLs** in code/config/scripts; behavior documented in the owning guide; update the ownership map when responsibility moves.
- **Verification:** lowest-layer regression tests, scripted provider streams, forced event orders, old-profile migration checks, and performance baselines before changing hot paths (context view, prompt assembly, rendering, startup).
- **Platform branches:** state which native paths actually ran; distinguish an unavailable native facility from a product failure.

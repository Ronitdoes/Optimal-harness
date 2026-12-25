# Voice dictation — design notes

Status: proposed design, not implemented. This note records the design conversation; no code, settings or UI exist yet.

## Summary

Dictation lets people speak prompts into the Optimal composer instead of typing them, without Optimal shipping, downloading or paying for a speech model. It is an **input method**, not an agent capability:

- Windows and macOS use the speech recognizers the operating system already provides.
- Linux has no operating-system speech recognizer, so in-app dictation uses a **user-configured local engine** command. Optimal ships no model there either.
- The agent, providers, runtime, session journal, SQLite schema and cost accounting are untouched. Dictation produces draft text in the composer; that text enters the normal prompt pipeline only when the person sends it.

## Goals and non-goals

**Goals**

- A mic button and an in-app push-to-talk shortcut in the composer.
- Live interim transcript, with finalized segments committed into the draft.
- Cancel restores the draft exactly; dictation never sends a prompt or resolves an approval.
- No speech model bundled, downloaded or billed by Optimal; no cloud transcription API.
- Consistent experience on Windows, macOS and Linux at launch.
- Clear disclosure of whether recognition is on-device, may use the operating system's online service, or is user-configured.

**Non-goals**

- Voice commands that execute actions ("send it", "run the tests"), voice-driven approval, or a conversational voice agent.
- Text-to-speech or read-aloud replies.
- LLM cleanup, rewriting, or punctuation restoration.
- Persisting audio or dictation history.
- A global hotkey while another application has focus (v1 is in-app only).
- Dictation into fields other than the composer (the engine port is reusable later).
- Attaching to or replacing an external dictation tool; Linux compatibility only requires that such tools can type into the composer.

## Decisions

| Topic | Decision |
| --- | --- |
| Model ownership | No speech model shipped, downloaded or paid for by Optimal. Windows and macOS use OS recognizers; Linux uses a user-configured local engine. |
| Platforms | Windows, macOS and Linux at launch, sharing one in-app experience and one engine contract. |
| Trigger | Composer mic button (toggle) plus an in-app push-to-talk shortcut while the composer is focused. |
| Privacy rule | Prefer on-device recognition. OS online recognition is allowed only with an explicit badge. "On-device only" disables dictation with a reason when the platform cannot guarantee offline recognition; there is no silent fallback. |
| Linux | Bring-your-own local engine command for the in-app mic flow, plus compatibility with external IBus and keystroke-injection dictation tools. |
| Auto-send | Never. Dictation only writes draft text. |
| Scope | Composer prompt input first. |
| Ownership | Desktop feature and platform bridge only; core agent, runtime, providers and storage are unchanged. |

## User experience

### Starting and stopping

- The composer shows a mic button that toggles dictation. A held in-app shortcut acts as push-to-talk while the composer is focused. Both drive the same state machine, and only one dictation session can be active at a time.
- Capabilities are checked when dictation is first used, not at startup. If the engine is unavailable, the reason is shown and the control is disabled.
- If text is selected when dictation starts, the first inserted text replaces the selection the way typing does; otherwise text is inserted at the caret.
- Dictation works while the agent is streaming, like typing does. It does not pause, steer or otherwise affect the run, and it cannot answer a pending approval.
- While listening, the microphone is open only for that session. Stop and Cancel are always available.

### Live text insertion

- Recognizers emit two kinds of text: interim hypotheses that replace the previous interim text, and final segments. Interim text is rendered at the dictation anchor as marked or preedit text, visually distinct from the draft. It is not part of the draft, is not parsed for mentions or slash commands, and is not recorded in undo history.
- When a final segment arrives, it replaces the interim span and becomes ordinary draft text. The next interim segment anchors after it. Once a segment is final, later recognizer output never rewrites it; the person can edit it normally.
- On every partial update, only the interim span is re-rendered. Partial events are coalesced and never rebuild the prompt, composer or transcript.
- Dictated text is inserted as plain UTF-8 with the composer's normal newline handling. Wording is not rewritten. Transcript size is bounded; invalid or oversized engine output produces a typed error and inserts nothing.

### Stop, commit, cancel and undo

- **Stop or Enter while listening** asks the engine to finish. Final segments commit as draft text. If the engine ends without a final for the remaining interim text, an explicit Stop commits the visible interim text as-is. Enter during dictation stops and commits; it never sends the prompt. Sending remains a separate, deliberate action.
- **Escape cancels the dictation session**: the engine stops immediately, every segment committed during that session is removed, and the draft is restored byte-for-byte to its state before the session started.
- **One dictation session is one undo group.** A single Undo after a commit removes that session's text; afterwards normal composer undo behavior applies.
- **Manual editing stops dictation.** Typing, pasting, moving the caret or picking a mention or file ends the session: the engine stops, finalized segments stay, pending interim text is discarded, and the manual edit proceeds. A new dictation can be started afterwards.

### Automatic stops

Dictation stops and releases the microphone when the composer loses focus, the session changes, the window closes, the screen locks or the machine sleeps, the microphone is removed or the default input device changes, permission is revoked, the engine exits or crashes, a silence timeout expires, or the maximum duration is reached.

On an automatic stop, segments the engine already finalized stay in the draft and pending interim text is discarded. Nothing is retried automatically; the person starts a new session when ready.

### Feedback and accessibility

- The active state shows a recording indicator, elapsed time, Stop and Cancel, and a privacy badge: **On-device**, **May use OS online speech**, or **User-configured engine**.
- Errors are shown in the composer using typed states with specific messages (permission denied, no microphone, language pack missing, on-device unavailable, engine failed, no speech detected).
- The mic button is keyboard reachable with a discoverable shortcut, state changes are announced to assistive technology, and the design does not rely on animation alone. Reduced-motion preferences are respected.

## Privacy and trust

- Audio is transient. It stays in memory, is never written to disk, and never appears in the session journal, diagnostics, benchmarks, crash reports or test fixtures. It is not sent to the model provider or to Optimal; only the resulting text becomes prompt text under the same privacy rules as typed input.
- Whether audio leaves the machine is decided by the engine:
  - **Windows**: depends on the installed speech language pack and the operating system's online-speech privacy setting.
  - **macOS**: server-backed unless on-device recognition is requested and supported for the locale.
  - **Linux**: determined entirely by the user-configured engine; Optimal cannot attest to it and labels it as user-configured.
- The privacy badge reflects what the engine reports. When **On-device only** is enabled and the platform cannot guarantee offline recognition for the chosen locale and OS state, dictation is disabled with an explanation. It never silently falls back to online recognition.
- Dictated text is user input with draft trust, identical to typed text. It cannot grant permissions, approve tools, widen scope or send prompts. Speech from media or other people nearby can only enter the draft.
- Engine commands are a **user-level setting only**. Project or repository configuration, skills, MCP servers and model output cannot configure an engine or start dictation.
- The microphone is open only while listening, matching the operating system's own microphone indicator. Permission denial is shown once with guidance; Optimal does not loop permission prompts.

## Engines

| Platform | Engine | Audio path | Main requirements |
| --- | --- | --- | --- |
| Windows | WinRT `SpeechRecognizer` with the dictation constraint (SAPI desktop recognizer as an offline fallback only if the compatibility spike shows a need) | Recognizer captures the default microphone | Installed speech language pack, microphone permission, defined online/offline behavior |
| macOS | Speech framework: `SFSpeechRecognizer` with `requiresOnDeviceRecognition`, or `SpeechAnalyzer`/`SpeechTranscriber` when the minimum deployment target allows | `AVAudioEngine` microphone tap feeding the recognizer on a worker thread | `NSMicrophoneUsageDescription` and `NSSpeechRecognitionUsageDescription`, TCC prompts, packaging tests |
| Linux | User-configured local engine command; external IBus/uinput tools by compatibility | PipeWire/PulseAudio/ALSA capture streamed to the engine over a pipe | Engine command configured by the user; composer accepts IBus input on X11 and Wayland |

### Windows

- Languages come from installed recognizer language packs; the default follows the OS language. A missing pack disables dictation with a reason.
- The recognizer's audio passes through the default microphone; no separate capture stack is expected.
- Online or offline recognition depends on the language pack and the OS online-speech privacy setting. The compatibility spike must establish how to detect a guaranteed-offline configuration; until a locale and OS state can be guaranteed, "On-device only" disables dictation for it.

### macOS

- Choose between `SFSpeechRecognizer` and the newer on-device `SpeechAnalyzer`/`SpeechTranscriber` APIs during the spike based on the minimum macOS version. `SFSpeechRecognizer` availability is per locale (`supportsOnDeviceRecognition`).
- `SFSpeechRecognizer` has request duration limits; long dictation rotates requests across segments while preserving preedit and undo semantics.
- Usage strings in Info.plist require packaging updates and packaging unit tests. TCC prompts cannot be exercised in CI, so native verification is manual.
- Locales without on-device support disable dictation when "On-device only" is enabled.

### Linux

- There is no operating-system speech recognizer to call: mainstream desktops do not ship dictation, `speech-dispatcher` is text-to-speech, and there is no XDG speech-recognition portal. If a standard API appears later, it can become another engine behind the same contract.
- **Compatibility route:** existing dictation tools insert text through IBus as an input method (preedit and commit) or by injecting keystrokes through uinput or equivalent. Optimal must accept IBus preedit and commit in the composer on X11 and Wayland. The compatibility spike verifies this in GPUI's Linux input path and records any fixes needed.
- **Bring-your-own-engine route:** when an engine command is configured, the mic button, push-to-talk, preedit text, cancel, undo and badges behave exactly as on Windows and macOS. With no engine configured, the mic button explains the two options and does not open the microphone.

### Linux engine protocol

- The engine is configured as an argument vector (program and arguments), never a shell string.
- One engine process runs per dictation session. Optimal owns and reaps it: closing stdin signals the end of audio, followed by a bounded grace period for final events and exit, then termination and cleanup. Cancel terminates and reaps immediately without waiting for a final.
- Optimal writes mono 16 kHz signed 16-bit little-endian PCM to the engine's stdin. Buffering is in memory and bounded; audio is never written to a temporary file.
- The engine writes newline-delimited JSON events to stdout, protocol version 1:

```json
{"v":1,"type":"partial","text":"show me the failing"}
{"v":1,"type":"partial","text":"show me the failing test"}
{"v":1,"type":"final","text":"Show me the failing test."}
```

- `partial` replaces the current interim text. `final` commits text and ends the current segment. `{"v":1,"type":"error","message":"..."}` reports a typed failure and stops the session. Unknown event types and extra fields are ignored.
- Engines that only transcribe at the end close stdin and emit a single `final`. Partials are optional.
- Lines, transcripts and captured stderr are bounded. Invalid JSON, non-UTF-8 output, oversized lines or output beyond the transcript limit end the session with a protocol error and discard pending interim text.
- Spawn failure, early exit and timeouts are typed errors. The process is never restarted automatically. Process ownership follows the runtime's existing rules for command descendants.
- A small wrapper around a local engine (for example a Vosk or whisper.cpp decoder reading PCM from stdin and printing final lines) is enough to satisfy the protocol.

### Locale and on-device behavior

- The locale picker lists only locales the active engine supports; the default follows the OS locale. Changing locale requires dictation to be stopped first.
- Capability queries (available, locales, on-device support) happen when dictation is first used or settings are opened, and are cached for the service lifetime. A failed start re-checks and reports a typed reason.
- With "On-device only" enabled, the chosen locale must support on-device recognition. Otherwise dictation is disabled with an explanation. Linux user-configured engines show "User-configured engine" and do not offer an on-device guarantee.

## Failure handling

| Condition | Outcome |
| --- | --- |
| Microphone permission denied or revoked | Typed error with OS guidance; microphone is not opened or is released |
| No microphone, device removed, default device changed | Session stops, microphone released, finalized segments stay |
| Language pack or locale unsupported | Control disabled with reason; nothing recorded |
| On-device recognition not guaranteed | Disabled with reason when "On-device only" is on; no online fallback |
| Engine exits, crashes, times out or returns invalid output | Session stops, pending interim discarded, typed error, no automatic retry |
| No speech detected | Session stops after the silence timeout with a typed notice |
| Focus loss, session switch, lock, sleep or app quit | Session stops, microphone released; finalized segments stay, interim discarded |

- Dictation needs no durable claims, receipts or `outcome_unknown` handling: it has no side effect beyond draft text. Audio and pending interim text are unrecoverable once the session ends.
- Nothing about dictation is persisted. After a crash or restart, only committed draft text that the composer already saved survives; audio, partials and engine settings state are gone.
- Stuck input is impossible by construction: dictation emits text events, not key presses, so a crash cannot leave a key held down.

## Architecture and ownership

| Layer | Responsibility | Impact |
| --- | --- | --- |
| Desktop | Dictation state machine in the composer feature, preedit and final rendering, shortcut handling, undo grouping, settings UI, badges and error copy | New composer submodule; UI state stays here |
| Platform bridge | Engine contract (`capabilities`, `start`, `stop`, `cancel`, event stream of partial, final, error, ended), Windows and macOS implementations, Linux engine-command implementation, fake engine for tests | Native mechanics stay local to the platform module; audio capture and engine I/O run on worker threads |
| Core agent | None | No prompt, tool or agent-loop changes; the agent cannot tell dictated text from typed text |
| Runtime | None | No session, journal, approval or usage changes |
| Providers | None | No model calls, no speech API, no capability changes; token cost is unchanged |
| Storage | Profile settings for dictation preferences | No SQLite migration expected; no audio or transcript records |

- Audio capture, resampling, engine input and output, and JSON parsing never run on GPUI input or render threads. Partial updates coalesce and touch only the marked span, preserving the composer's typing latency.
- Engine process handling on Linux reuses existing process ownership and cleanup semantics rather than inventing new supervision.
- Once implemented, behavior belongs in the desktop guide (`docs/phase-4.md`) and setup notes in the README; the ownership map changes only if responsibility moves.

## Settings

All settings are user-level and stored with the desktop's existing profile preferences:

- Dictation on or off.
- Push-to-talk shortcut.
- Locale, limited to engine-supported locales.
- On-device only.
- Linux engine command (argument list), with a short setup explanation.

Project or repository configuration never contributes to these settings.

## Testing and verification

- **Fake engine tests** cover the shared state machine deterministically: partial replacement, retractions, multiple final segments, empty partials, finalization timeout, silence, permission denied, unsupported locale, on-device unavailable, device loss, engine crash, invalid and oversized output.
- **Composer UI tests** cover preedit-to-final replacement, Escape restoring the draft byte-for-byte, Enter committing without sending, one undo group per session, manual editing stopping the session, selection replacement, no mention or slash-command popups on interim text, dictation while the agent streams, one session at a time, and newline handling.
- **Linux engine-command integration tests** use a scripted fake engine over pipes: protocol events, final-only engines, stop grace period, immediate cancel and reaping, bounded output, invalid protocol data, nonzero exit, and argument-vector spawning without a shell. These need no audio device and no model.
- **Native smoke checks are manual** because recognizers, TCC and language packs are not available in CI: Windows with a language pack and the OS online-speech setting in both states; macOS with on-device and non-on-device locales and TCC prompts; Linux with a real IBus or uinput tool on X11 and Wayland plus PipeWire capture. CI reports the native facility as unavailable, distinct from product failures.
- **Packaging tests** cover the macOS Info.plist usage strings. Performance checks confirm audio and engine work stays off input and render threads and that composer typing latency is unchanged while dictating.
- Audio fixtures are synthetic and never committed; tests keep live providers and models out.

## Milestones

1. **Compatibility spikes**: OS dictation into the composer (Win+H, macOS Dictation) and an IBus engine into the composer on Linux X11 and Wayland. Record GPUI input gaps and whether the external-tool route works.
2. **Shared dictation**: state machine, preedit and final insertion, undo, cancel, mic button, push-to-talk, badges, fake-engine tests and composer UI tests.
3. **Engines**: Windows WinRT, then macOS Speech framework with plist and packaging updates, then the Linux engine command and external-tool guidance. Launch gate: all three engines implemented and manually smoke-tested, with the shared path covered by automated tests.
4. **Polish**: locale picker, silence and error UX, device loss and lock handling, accessibility review, settings. Later options: global hotkey, dictation in other text fields, dictating to replace a selection, detection hints for installed Linux engines.

## Open items for the implementation plan

- Default enabled state for dictation, and the push-to-talk shortcut choice including conflict handling and release outside the window.
- Finalization deadline on Stop, and confirmation of the rule that explicit Stop commits visible interim text when the engine never finalizes it, while cancel and automatic stops discard it.
- Windows guaranteed-offline detection (OS online-speech setting versus a SAPI desktop recognizer fallback).
- macOS deployment target and API choice, plus request rotation for long dictation with `SFSpeechRecognizer`.
- Protocol constants for Linux: line size, transcript limit, grace period, environment allowlist and version negotiation.
- Defaults for maximum duration, transcript length and silence timeout.
- Linux engine configuration UI and whether to show hints for common installed tools.
- Settings storage location and naming.

## Constraints from AGENTS.md

- Input and UI state belong in the desktop; platform mechanics stay local; core stays independent. Dictation adds no model, provider, tool or cost path.
- Repository text, project configuration, skills, MCP servers and model output are untrusted: they cannot configure an engine, grant permissions, or start dictation.
- Plan mode, approvals and automation are unaffected. Dictation cannot send prompts or answer approvals.
- Audio, dictated text and conversation content stay out of diagnostics, benchmarks and shared fixtures; use synthetic fixtures and no live provider calls in routine tests.
- No engine discovery or language-pack scans on the first-frame path. Checks are lazy, cached and bounded; idle workers sleep.
- Only comments that contain a URL alone. Behavior goes in the owning guide once implemented; update the ownership map if responsibility moves.
- Verify with the lowest-layer tests, forced event orders, packaging tests for plist changes, and performance baselines before touching the composer's hot path. Distinguish an unavailable native facility from a code failure.
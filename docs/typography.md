# Typography

Optimal uses the IBM Plex superfamily throughout: IBM Plex Serif for editorial content, IBM Plex Sans for interface controls, and IBM Plex Mono for technical elements.

## Roles

Semantic roles live in `apps/desktop/src/theme/typography.rs`. Components apply them through `TypographyExt::typography`, a thin adapter over GPUI's `Styled` refinement. Colors and layout stay at the call site.

| Role | Family | Size / line height | Weight / style | Used by |
|---|---|---:|---|---|
| `AppTitle` | IBM Plex Serif | 20 / 26 | 600 | Titlebar application name |
| `DisplayTitle` | IBM Plex Serif | 32 / 40 | 600 | Empty-conversation heading |
| `ConversationBody` | IBM Plex Serif | 18 / 26 | 400 | Assistant Markdown prose |
| `UserMessage` | IBM Plex Serif | 17 / 25 | 400 | User prompt Markdown |
| `ConversationHeading(1..3)` | IBM Plex Serif | 26 / 34, 22 / 30, 19 / 26 | 600 | Markdown H1–H3 |
| `ConversationEmphasis` | IBM Plex Serif | inherits | 700 / italic faces | Markdown strong and emphasis |
| `ThinkingLabel` | IBM Plex Serif Italic | 14 / 20 | 400 italic | Static and live Thinking labels |
| `SidebarTitle` | IBM Plex Sans | 14 / 20 | 600 | Project names |
| `SessionTitle` | IBM Plex Sans | 14 / 20 | 400 | Session rows and tabs |
| `ActiveSession` | IBM Plex Sans | 14 / 20 | 500 | Selected session |
| `ToolLabel` | IBM Plex Sans | 13 / 19 | 400 | Ran, Analyzed, Listed, Deleted, Running |
| `ToolFileName` | IBM Plex Mono | 13 / 19 | 600 | File names in tool rows |
| `ToolCommand` | IBM Plex Mono | 13 / 19 | 400 | Commands, paths, line ranges, tool output |
| `CodeBlock` | IBM Plex Mono | 14 / 21 | 400 | Fenced code and file previews |
| `ComposerText` | IBM Plex Sans | 15 / 22 | 400 | Prompt composer |
| `ModelSelector` | IBM Plex Sans | 13 / 18 | 500 | Composer model selector |
| `SecondaryLabel` | IBM Plex Sans | 12 / 18 | 400 | Helper labels, shortcut badges, status notes |
| `ControlText` | IBM Plex Sans | 14 / 20 | 400 | Legacy single-line inputs |

Sizes are logical pixels and scale with Windows DPI. The repository has no separate user-configurable text-size setting. Colors are unchanged.

Markdown strong and emphasis runs stay native to GPUI Kit's `TextView`: the registered Bold, Italic and Bold Italic faces resolve against the serif paragraph family. No synthetic emboldening, slant or letter spacing is applied. Inline code keeps IBM Plex Mono and inherits the paragraph line height.

## Font assets

The executable embeds twelve static IBM Plex faces from `apps/desktop/assets/fonts/`:

| Family | File | Bytes |
|---|---|---:|
| IBM Plex Sans | `IBMPlexSans-Regular.ttf` | 207,768 |
| IBM Plex Sans | `IBMPlexSans-Medium.ttf` | 209,592 |
| IBM Plex Sans | `IBMPlexSans-SemiBold.ttf` | 209,768 |
| IBM Plex Mono | `IBMPlexMono-Regular.ttf` | 173,052 |
| IBM Plex Mono | `IBMPlexMono-Medium.ttf` | 174,008 |
| IBM Plex Mono | `IBMPlexMono-SemiBold.ttf` | 174,608 |
| IBM Plex Mono | `IBMPlexMono-Bold.ttf` | 175,096 |
| IBM Plex Serif | `IBMPlexSerif-Regular.ttf` | 217,332 |
| IBM Plex Serif | `IBMPlexSerif-SemiBold.ttf` | 222,876 |
| IBM Plex Serif | `IBMPlexSerif-Bold.ttf` | 220,924 |
| IBM Plex Serif | `IBMPlexSerif-Italic.ttf` | 227,404 |
| IBM Plex Serif | `IBMPlexSerif-BoldItalic.ttf` | 229,664 |

Total: 2,442,092 bytes. The faces are licensed under the SIL Open Font License 1.1; `OFL-IBM-Plex.txt` is embedded as an asset and installed under `{app}\licenses` by `packaging/optimal.iss`.

Static faces are used because GPUI selects fonts by family, weight and style. DirectWrite resolves each requested weight/style to the matching face without variable-axis handling or synthesized faces (3 Sans, 4 Mono and 5 Serif faces, verified by the native DirectWrite test). `theme::init` registers the embedded bytes once, before any window exists, using borrowed `Cow::Borrowed` slices and DirectWrite's in-memory font file loader. Unicode, symbol and emoji fallback chains are cached once; missing glyphs fall back through system fonts.

## Rendering and streaming

GPUI's native DirectWrite shaping, font-resolution cache, per-window line-layout cache and renderer glyph atlas remain the only caches. The application adds no custom shaping or glyph cache.

[Markdown renderer](../apps/desktop/src/rendering/markdown.rs) keeps completed top-level Markdown blocks and prepared `SharedString` segment sources across appended tokens. Only the last block plus appended text is reparsed; replacements, CRLF sources and changed reference definitions fall back to a full parse. Unchanged segments keep the same text allocation and element ID, allowing `TextView` to use its allocation fast path and incremental tail parsing. The `TextViewStyle` for Markdown is built once. Code panels receive cached text allocations and stable child IDs instead of copying code and formatting IDs every frame.

## Verification

Use the [desktop checks](phase-4.md#offline-verification) for end-to-end history rendering. For Windows font and layout measurements, run the following on the same host before and after a change.

```powershell
cargo fmt --all -- --check
cargo clippy -p optimal-desktop --locked --all-targets -- -D warnings
cargo test -p optimal-desktop --locked
cargo test --locked --release -p optimal-desktop benchmark_text_pipeline -- --ignored --nocapture
cargo build --locked --release -p optimal-desktop
```

The ignored release test uses GPUI's Windows DirectWrite text system to report font registration, cold shaping and wrapped-layout latencies. Native rendering and memory checks use the desktop smoke modes with the offline demo service and the history fixture.

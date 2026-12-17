use crate::app::{
    files::{code_highlighter, code_syntaxes, highlight_code_line},
    scroll,
    theme::*,
};
use gpui_kit::base::{Scrollbar, ScrollbarMode, SelectableText};
use gpui_kit::component::Sizable;
use gpui_kit::{
    App, ClipboardItem, Div, FontWeight, HighlightStyle, IntoElement, RenderOnce, ScrollHandle,
    SharedString, ViewElement, Window, div, prelude::*, px, rgb, rgba,
};
use std::ops::Range;

pub(crate) const SURFACE: u32 = 0x303236ff;
pub(crate) const RADIUS: f32 = 18.;
const BORDER: u32 = 0x3d4045ff;
const CODE_GLYPH: &str = "icons/code.svg";
const MAX_HIGHLIGHT_BYTES: usize = 64 * 1024;

fn presentation(language: Option<&str>, text: &str) -> (String, &'static str, Option<String>) {
    let language = language.unwrap_or_default().to_ascii_lowercase();
    let (label, syntax, shell) = match language.as_str() {
        "cmd" | "bat" | "batch" => ("Command Prompt", "bat", true),
        "ps" | "ps1" | "pwsh" | "powershell" => ("PowerShell", "ps1", true),
        "bash" | "sh" | "zsh" | "shell" => ("Shell", "sh", true),
        "console" | "terminal" => ("Terminal", "", true),
        "rs" | "rust" => ("Rust", "rs", false),
        "java" => ("Java", "java", false),
        "js" | "javascript" => ("JavaScript", "js", false),
        "ts" | "typescript" | "tsx" => ("TypeScript", "js", false),
        "py" | "python" => ("Python", "py", false),
        "json" => ("JSON", "json", false),
        "yml" | "yaml" => ("YAML", "yaml", false),
        "diff" | "patch" => ("Diff", "diff", false),
        "" | "text" | "plain" | "plaintext"
            if text
                .lines()
                .next()
                .is_some_and(|line| line.trim() == "execute_command") =>
        {
            ("Command", "", true)
        }
        "" | "text" | "plain" | "plaintext" => ("Code", "", false),
        other
            if other.len() <= 24
                && other
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || "+#_-".contains(c)) =>
        {
            (other, other, false)
        }
        _ => ("Code", "", false),
    };
    (
        label.to_owned(),
        if shell { TERMINAL } else { CODE_GLYPH },
        (!syntax.is_empty()).then(|| syntax.to_owned()),
    )
}

fn copy(id: SharedString, text: &str) -> impl IntoElement {
    let exact = text.to_owned();
    icon_button(id, COPY, "Copy code")
        .small()
        .rounded_full()
        .text_color(rgb(TEXT))
        .on_click(move |_, _, app| app.write_to_clipboard(ClipboardItem::new_string(exact.clone())))
}

fn is_shell_presentation(language: Option<&str>) -> bool {
    matches!(
        language.unwrap_or_default().to_ascii_lowercase().as_str(),
        "cmd"
            | "bat"
            | "batch"
            | "ps"
            | "ps1"
            | "pwsh"
            | "powershell"
            | "bash"
            | "sh"
            | "zsh"
            | "fish"
            | "shell"
            | "console"
            | "terminal"
            | "command"
    )
}

fn push_span(
    ranges: &mut Vec<(Range<usize>, HighlightStyle)>,
    range: Range<usize>,
    color: u32,
    weight: Option<FontWeight>,
) {
    if range.start >= range.end {
        return;
    }
    ranges.push((
        range,
        HighlightStyle {
            color: Some(rgb(color).into()),
            font_weight: weight,
            ..Default::default()
        },
    ));
}

fn highlight_command_line(
    line: &str,
    base: usize,
    ranges: &mut Vec<(Range<usize>, HighlightStyle)>,
) {
    const COMMENT: u32 = 0x8b9bb0;
    const HEADER: u32 = 0xc792ea;
    const KEY: u32 = 0x7dcfff;
    const VERB: u32 = 0x7cc4ff;
    const FLAG: u32 = 0xd2a8ff;
    const STRING: u32 = 0x7ee787;
    const VAR: u32 = 0x56d4dd;
    const PATH: u32 = 0xf2cc60;
    const NUMBER: u32 = 0xffb86c;
    const OP: u32 = 0xff7b9c;
    const PLAIN: u32 = 0xe8edf5;

    let trimmed = line.trim();
    if trimmed == "execute_command" {
        let lead = line.len() - line.trim_start().len();
        push_span(
            ranges,
            base + lead..base + lead + trimmed.len(),
            HEADER,
            Some(FontWeight::SEMIBOLD),
        );
        return;
    }

    let mut pos = 0usize;
    let mut expect_command = true;
    let leading_ws = line.len() - line.trim_start().len();
    if leading_ws > 0
        && let Some(colon) = line[leading_ws..].find(':')
        && line[leading_ws..leading_ws + colon]
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
    {
        let key_end = leading_ws + colon;
        push_span(
            ranges,
            base + leading_ws..base + key_end,
            KEY,
            Some(FontWeight::MEDIUM),
        );
        push_span(ranges, base + key_end..base + key_end + 1, OP, None);
        pos = key_end + 1;
        expect_command = matches!(
            &line[leading_ws..key_end],
            "command" | "cmd" | "script" | "run"
        );
    }

    let bytes = line.as_bytes();
    while pos < line.len() {
        let ch = line[pos..].chars().next().unwrap();
        if ch.is_whitespace() {
            pos += ch.len_utf8();
            continue;
        }
        // Prompt sigils like `$ ` or `> ` or `PS `
        if expect_command && (ch == '$' || ch == '>') && line[pos + 1..].starts_with(' ') {
            push_span(
                ranges,
                base + pos..base + pos + 1,
                OP,
                Some(FontWeight::SEMIBOLD),
            );
            pos += 1;
            continue;
        }
        // `# comment`
        if ch == '#' && (pos == 0 || bytes[pos - 1].is_ascii_whitespace()) {
            push_span(ranges, base + pos..base + line.len(), COMMENT, None);
            break;
        }
        // Quoted strings
        if ch == '"' || ch == '\'' || ch == '`' {
            let start = pos;
            pos += ch.len_utf8();
            let mut escaped = false;
            while pos < line.len() {
                let c = line[pos..].chars().next().unwrap();
                pos += c.len_utf8();
                if ch != '\'' && !escaped && c == '\\' {
                    escaped = true;
                    continue;
                }
                if !escaped && c == ch {
                    break;
                }
                escaped = false;
            }
            push_span(ranges, base + start..base + pos, STRING, None);
            expect_command = false;
            continue;
        }
        // Environment / shell variables `$VAR`, `${VAR}`, `$env:VAR`
        if ch == '$' {
            let start = pos;
            pos += 1;
            if line[pos..].starts_with('{') {
                while pos < line.len() {
                    let c = line[pos..].chars().next().unwrap();
                    pos += c.len_utf8();
                    if c == '}' {
                        break;
                    }
                }
            } else {
                while pos < line.len() {
                    let c = line[pos..].chars().next().unwrap();
                    if c.is_ascii_alphanumeric() || matches!(c, '_' | ':') {
                        pos += c.len_utf8();
                    } else {
                        break;
                    }
                }
            }
            push_span(ranges, base + start..base + pos, VAR, None);
            expect_command = false;
            continue;
        }
        // Shell control & redirection operators
        if matches!(ch, '|' | '&' | ';' | '>' | '<' | '(' | ')') {
            let start = pos;
            let two = line.get(pos..pos + 2).unwrap_or_default();
            let advance = if matches!(two, "&&" | "||" | ">>" | "<<" | ">&" | "<&") {
                2
            } else {
                ch.len_utf8()
            };
            pos += advance;
            push_span(
                ranges,
                base + start..base + pos,
                OP,
                Some(FontWeight::SEMIBOLD),
            );
            expect_command = matches!(line[start..pos].trim(), "|" | "||" | "&&" | ";" | "(");
            continue;
        }
        // Word token
        let start = pos;
        while pos < line.len() {
            let c = line[pos..].chars().next().unwrap();
            if c.is_whitespace()
                || matches!(
                    c,
                    '|' | '&' | ';' | '>' | '<' | '"' | '\'' | '`' | '(' | ')'
                )
            {
                break;
            }
            pos += c.len_utf8();
        }
        let token = &line[start..pos];
        if let Some(eq) = token.find('=')
            && eq > 0
            && !token.starts_with('-')
            && token[..eq]
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '_')
        {
            push_span(ranges, base + start..base + start + eq, VAR, None);
            push_span(ranges, base + start + eq..base + start + eq + 1, OP, None);
            let val_start = start + eq + 1;
            if val_start < pos {
                let val_color = if token[eq + 1..].chars().all(|c| c.is_ascii_digit()) {
                    NUMBER
                } else if token[eq + 1..].contains(['/', '\\']) {
                    PATH
                } else {
                    STRING
                };
                push_span(ranges, base + val_start..base + pos, val_color, None);
            }
            continue;
        }
        let (color, weight) = if expect_command {
            expect_command = matches!(
                token,
                "sudo" | "env" | "command" | "exec" | "npx" | "uv" | "time"
            );
            if token.contains(['/', '\\']) {
                (PATH, Some(FontWeight::MEDIUM))
            } else {
                (VERB, Some(FontWeight::MEDIUM))
            }
        } else if token.starts_with('-')
            || (token.starts_with('/') && token.len() <= 8 && !token[1..].contains('/'))
        {
            (FLAG, None)
        } else if token.chars().all(|c| c.is_ascii_digit() || c == '.')
            && token.chars().any(|c| c.is_ascii_digit())
        {
            (NUMBER, None)
        } else if token.contains("://")
            || token.contains(['/', '\\'])
            || token.contains(".rs")
            || token.contains(".ts")
            || token.contains(".js")
            || token.contains(".json")
            || token.contains(".md")
            || token.contains(".toml")
            || token.contains(".py")
        {
            (PATH, None)
        } else {
            (PLAIN, None)
        };
        push_span(ranges, base + start..base + pos, color, weight);
    }
}

fn highlight_command_text(text: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut ranges = Vec::new();
    let mut offset = 0usize;
    for line in text.split_inclusive('\n') {
        highlight_command_line(line.trim_end_matches(['\r', '\n']), offset, &mut ranges);
        offset += line.len();
    }
    ranges
}

fn highlight_output_text(text: &str, is_error: bool) -> Vec<(Range<usize>, HighlightStyle)> {
    const ERR: u32 = 0xff7b87;
    const WARN: u32 = 0xf2c97d;
    const OK: u32 = 0x7ee787;
    const PATH: u32 = 0x7cc4ff;
    const MUTED_NUM: u32 = 0xffb86c;
    const PLAIN: u32 = 0xe8edf5;

    let mut ranges = Vec::new();
    let mut offset = 0usize;
    for segment in text.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        if !line.is_empty() {
            let lower = line.to_ascii_lowercase();
            let color = if lower.contains("error")
                || lower.contains("failed")
                || lower.contains("panic")
                || lower.contains("fatal")
                || (is_error && lower.starts_with("   -->"))
            {
                if lower.starts_with("   -->") {
                    PATH
                } else {
                    ERR
                }
            } else if lower.contains("warning") || lower.starts_with("note:") {
                WARN
            } else if lower.starts_with("test result: ok")
                || lower.contains("passed")
                || lower.starts_with("finished")
            {
                OK
            } else if lower.starts_with("exit code") {
                MUTED_NUM
            } else if is_error {
                0xf5c2c7
            } else {
                PLAIN
            };
            push_span(&mut ranges, offset..offset + line.len(), color, None);
        }
        offset += segment.len();
    }
    ranges
}

fn highlight_git_status_text(text: &str) -> Vec<(Range<usize>, HighlightStyle)> {
    let mut ranges = Vec::new();
    let mut offset = 0usize;
    for segment in text.split_inclusive('\n') {
        let line = segment.trim_end_matches(['\r', '\n']);
        if line.len() >= 3 {
            let code = &line[..2];
            let code_color = if code.contains('D') {
                0xff7b87
            } else if code.contains('A') || code == "??" {
                0x7ee787
            } else if code.contains('M') || code.contains('R') {
                0xf2cc60
            } else {
                0x7cc4ff
            };
            push_span(
                &mut ranges,
                offset..offset + 2,
                code_color,
                Some(FontWeight::SEMIBOLD),
            );
            push_span(&mut ranges, offset + 2..offset + line.len(), 0xe8edf5, None);
        } else if !line.is_empty() {
            push_span(&mut ranges, offset..offset + line.len(), 0xe8edf5, None);
        }
        offset += segment.len();
    }
    ranges
}

pub(crate) fn highlights(
    language: Option<&str>,
    text: &str,
) -> Vec<(Range<usize>, HighlightStyle)> {
    if text.len() > MAX_HIGHLIGHT_BYTES {
        return Vec::new();
    }
    let normalized = language.unwrap_or_default().to_ascii_lowercase();
    if normalized == "__output_err" {
        return highlight_output_text(text, true);
    }
    if normalized == "__output_out" {
        return highlight_output_text(text, false);
    }
    if normalized == "__git_status" {
        return highlight_git_status_text(text);
    }
    if is_shell_presentation(language)
        || (matches!(normalized.as_str(), "" | "text" | "plain" | "plaintext")
            && text
                .lines()
                .next()
                .is_some_and(|line| line.trim() == "execute_command"))
    {
        return highlight_command_text(text);
    }
    let (_, _, syntax) = presentation(language, text);
    let Some(syntax) = syntax.and_then(|token| code_syntaxes().find_syntax_by_token(&token)) else {
        return Vec::new();
    };
    let mut highlighter = code_highlighter(syntax);
    let mut offset = 0;
    let mut ranges = Vec::new();
    for line in text.split_inclusive('\n') {
        ranges.extend(highlight_code_line(
            &mut highlighter,
            line.trim_end_matches(['\r', '\n']),
            offset,
        ));
        offset += line.len();
    }
    ranges
}

pub(crate) fn actions(language: Option<&str>, text: &str) -> Div {
    let (label, glyph, _) = presentation(language, text);
    div()
        .flex()
        .gap_2()
        .items_center()
        .pl_2()
        .text_color(rgb(MUTED))
        .child(icon(glyph, 13.))
        .child(div().text_size(px(12.)).child(label))
        .child(copy("copy-nested-code".into(), text))
}

pub(crate) fn fenced(
    id: SharedString,
    language: Option<&str>,
    text: &str,
    row: &crate::app::history::RowMeasurement,
) -> Div {
    let (label, glyph, _) = presentation(language, text);
    div().w_full().min_w_0().child(CodePanel {
        id,
        label: label.into(),
        glyph,
        language: language.map(str::to_owned),
        text: text.to_owned().into(),
        row: Some(row.clone()),
    })
}

pub(crate) fn output(id: SharedString, label: &str, text: &str) -> Div {
    let trimmed = text.trim_start();
    let language = if label == "Arguments" && (trimmed.starts_with('{') || trimmed.starts_with('['))
        || (trimmed.starts_with('{') && text.trim_end().ends_with('}'))
    {
        Some("json".to_owned())
    } else if label == "Git status" {
        Some("__git_status".to_owned())
    } else if label == "Standard error" {
        Some("__output_err".to_owned())
    } else if trimmed.starts_with("execute_command") {
        Some("command".to_owned())
    } else {
        Some("__output_out".to_owned())
    };
    div().w_full().min_w_0().child(CodePanel {
        id,
        label: label.to_owned().into(),
        glyph: TERMINAL,
        language,
        text: text.to_owned().into(),
        row: None,
    })
}

struct CodePanel {
    id: SharedString,
    label: SharedString,
    glyph: &'static str,
    language: Option<String>,
    text: SharedString,
    row: Option<crate::app::history::RowMeasurement>,
}

#[derive(Default)]
struct CodeDisplay {
    source: SharedString,
    language: Option<String>,
    text: SharedString,
    spans: Vec<(Range<usize>, HighlightStyle)>,
}

impl IntoElement for CodePanel {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

impl RenderOnce for CodePanel {
    fn render(self, window: &mut Window, app: &mut App) -> impl IntoElement {
        let Self {
            id,
            label,
            glyph,
            language,
            text,
            row,
        } = self;
        let _ = row;
        let state = window.use_keyed_state(
            SharedString::from(format!("{id}-display-state")),
            app,
            |_, _| CodeDisplay::default(),
        );
        let cached = state.read(app);
        if cached.source != text || cached.language != language {
            state.update(app, |cached, _| {
                let display = text.replace("\r\n", "\n").replace('\t', "    ");
                cached.spans = highlights(language.as_deref(), &display);
                cached.text = display.into();
                cached.source = text.clone();
                cached.language = language;
            });
        }
        let cached = state.read(app);
        let display = cached.text.clone();
        let spans = cached.spans.clone();
        let content_id = SharedString::from(format!("{id}-body"));
        let body = div()
            .px_4()
            .pt(px(2.))
            .pb_4()
            .font_family(MONO_FONT)
            .with_font_fallbacks(typography::mono_fallbacks())
            .text_size(px(typography::CODE_SIZE))
            .line_height(px(typography::CODE_LINE_HEIGHT))
            .text_color(rgb(TEXT))
            .flex_none()
            .whitespace_nowrap()
            .child(SelectableText::new(content_id, display).highlights(spans));

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .rounded(px(RADIUS))
            .overflow_hidden()
            .bg(rgba(SURFACE))
            .border_1()
            .border_color(rgba(BORDER))
            .child(
                div()
                    .h(px(46.))
                    .pl_4()
                    .pr_3()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .child(div().text_color(rgb(INLINE_CODE)).child(icon(glyph, 16.)))
                            .child(
                                div()
                                    .text_size(px(13.))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(label),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .child(copy(SharedString::from(format!("{id}-copy")), &text)),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("{id}-scroll")))
                    .w_full()
                    .min_w_0()
                    .flex()
                    .overflow_x_scroll()
                    .restrict_scroll_to_axis()
                    .child(body),
            )
    }
}

pub(crate) fn command_card(
    id: SharedString,
    cwd_label: String,
    command: String,
    stdout: String,
    stderr: String,
    note: Option<String>,
) -> Div {
    div().w_full().min_w_0().child(CommandCard {
        id,
        cwd_label: cwd_label.into(),
        command: command.into(),
        stdout: stdout.into(),
        stderr: stderr.into(),
        note: note.map(Into::into),
    })
}

struct CommandCard {
    id: SharedString,
    cwd_label: SharedString,
    command: SharedString,
    stdout: SharedString,
    stderr: SharedString,
    note: Option<SharedString>,
}

#[derive(Default)]
struct CommandDisplay {
    prompt_key: (SharedString, SharedString),
    prompt_text: SharedString,
    prompt_spans: Vec<(Range<usize>, HighlightStyle)>,
    out_key: (SharedString, SharedString),
    out_text: SharedString,
    out_spans: Vec<(Range<usize>, HighlightStyle)>,
    scroll: ScrollHandle,
}

impl IntoElement for CommandCard {
    type Element = ViewElement<Self>;

    fn into_element(self) -> Self::Element {
        ViewElement::new(self)
    }
}

impl RenderOnce for CommandCard {
    fn render(self, window: &mut Window, app: &mut App) -> impl IntoElement {
        let Self {
            id,
            cwd_label,
            command,
            stdout,
            stderr,
            note,
        } = self;
        let state = window.use_keyed_state(
            SharedString::from(format!("{id}-cmd-state")),
            app,
            |_, _| CommandDisplay::default(),
        );
        let needs_prompt = state.read(app).prompt_key != (cwd_label.clone(), command.clone());
        let needs_out = state.read(app).out_key != (stdout.clone(), stderr.clone());
        if needs_prompt || needs_out {
            state.update(app, |cached, _| {
                if needs_prompt {
                    let clean_cmd = command.replace("\r\n", "\n").replace('\t', "  ");
                    let prefix = if cwd_label.is_empty() {
                        "$ ".to_owned()
                    } else {
                        format!("{cwd_label} $ ")
                    };
                    let mut spans = Vec::new();
                    push_span(&mut spans, 0..prefix.len(), MUTED, None);
                    let mut base = prefix.len();
                    for line in clean_cmd.split_inclusive('\n') {
                        highlight_command_line(
                            line.trim_end_matches(['\r', '\n']),
                            base,
                            &mut spans,
                        );
                        base += line.len();
                    }
                    cached.prompt_text = format!("{prefix}{clean_cmd}").into();
                    cached.prompt_spans = spans;
                    cached.prompt_key = (cwd_label.clone(), command.clone());
                }
                if needs_out {
                    let clean_out = stdout.replace("\r\n", "\n").replace('\t', "    ");
                    let clean_err = stderr.replace("\r\n", "\n").replace('\t', "    ");
                    let (combined, spans) = match (clean_out.is_empty(), clean_err.is_empty()) {
                        (true, true) => (String::new(), Vec::new()),
                        (false, true) => {
                            let s = highlights(Some("__output_out"), &clean_out);
                            (clean_out, s)
                        }
                        (true, false) => {
                            let s = highlights(Some("__output_err"), &clean_err);
                            (clean_err, s)
                        }
                        (false, false) => {
                            let mut combined = clean_out.clone();
                            if !combined.ends_with('\n') {
                                combined.push('\n');
                            }
                            let err_offset = combined.len();
                            combined.push_str(&clean_err);
                            let mut s = highlights(Some("__output_out"), &clean_out);
                            for (range, style) in highlights(Some("__output_err"), &clean_err) {
                                s.push((range.start + err_offset..range.end + err_offset, style));
                            }
                            (combined, s)
                        }
                    };
                    cached.out_text = combined.into();
                    cached.out_spans = spans;
                    cached.out_key = (stdout.clone(), stderr.clone());
                    cached.scroll.set_offset(Default::default());
                }
            });
        }
        let cached = state.read(app);
        let prompt_text = cached.prompt_text.clone();
        let prompt_spans = cached.prompt_spans.clone();
        let out_text = cached.out_text.clone();
        let out_spans = cached.out_spans.clone();
        let scroll_handle = cached.scroll.clone();
        let has_body = !out_text.is_empty() || note.is_some();

        div()
            .w_full()
            .min_w_0()
            .flex()
            .flex_col()
            .rounded(px(10.))
            .overflow_hidden()
            .bg(rgba(PANEL))
            .border_1()
            .border_color(rgba(LINE))
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .px_3()
                    .py_2()
                    .flex()
                    .items_start()
                    .justify_between()
                    .gap_2()
                    .when(has_body, |bar| bar.border_b_1().border_color(rgba(LINE)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .font_family(MONO_FONT)
                            .with_font_fallbacks(typography::mono_fallbacks())
                            .text_size(px(typography::CODE_SM_SIZE))
                            .line_height(px(typography::CODE_SM_LINE_HEIGHT))
                            .text_color(rgb(TEXT))
                            .child(
                                SelectableText::new(
                                    SharedString::from(format!("{id}-cmd")),
                                    prompt_text,
                                )
                                .highlights(prompt_spans),
                            ),
                    )
                    .child(copy(SharedString::from(format!("{id}-copy")), &command)),
            )
            .when(has_body, |card| {
                let scrollable = div()
                    .id(SharedString::from(format!("{id}-out-scroll")))
                    .w_full()
                    .min_w_0()
                    .max_h(px(220.))
                    .overflow_y_scroll()
                    .track_scroll(&scroll_handle)
                    .restrict_scroll_to_axis()
                    .pl_3()
                    .pr_4()
                    .py_2()
                    .flex()
                    .flex_col()
                    .gap_1()
                    .when(!out_text.is_empty(), |area| {
                        area.child(
                            div()
                                .w_full()
                                .min_w_0()
                                .font_family(MONO_FONT)
                                .with_font_fallbacks(typography::mono_fallbacks())
                                .text_size(px(typography::DIFF_SIZE))
                                .line_height(px(typography::DIFF_LINE_HEIGHT))
                                .text_color(rgb(TEXT))
                                .child(
                                    SelectableText::new(
                                        SharedString::from(format!("{id}-out")),
                                        out_text,
                                    )
                                    .highlights(out_spans),
                                ),
                        )
                    })
                    .when_some(note, |area, note| {
                        area.child(div().text_size(px(11.5)).text_color(rgb(MUTED)).child(note))
                    });
                let viewport = div()
                    .id(SharedString::from(format!("{id}-out-viewport")))
                    .relative()
                    .w_full()
                    .min_w_0()
                    .child(scrollable)
                    .child(
                        Scrollbar::new(&scroll_handle)
                            .id(SharedString::from(format!("{id}-out-scrollbar")))
                            .mode(ScrollbarMode::Always),
                    );
                card.child(scroll::isolate_scrollable(scroll_handle, viewport))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_labels_and_syntax_spans_follow_the_display_text() {
        assert_eq!(
            presentation(None, "execute_command\n  command: dir").0,
            "Command"
        );
        assert_eq!(presentation(Some("pwsh"), "Get-ChildItem").0, "PowerShell");
        assert_eq!(presentation(Some("java"), "Scanner sc;").0, "Java");
        assert_eq!(presentation(None, "ordinary text").0, "Code");
        let code = "let name = \"café\";\nprintln!(\"{name}\");";
        let spans = highlights(Some("rust"), code);
        assert!(spans.len() > 2);
        assert!(
            spans
                .iter()
                .all(|(span, _)| code.get(span.clone()).is_some())
        );
        assert!(
            spans
                .iter()
                .any(|(span, _)| span.start > code.find('\n').unwrap())
        );

        let command_text =
            "execute_command\n  command: cargo test --features desktop && git status";
        let command_spans = highlights(None, command_text);
        assert!(command_spans.len() >= 5);
        assert!(
            command_spans
                .iter()
                .all(|(span, _)| command_text.get(span.clone()).is_some())
        );
        let ps_spans = highlights(
            Some("pwsh"),
            "Get-ChildItem -Path src/bin/app | Where-Object { $_ -ne $null }",
        );
        assert!(ps_spans.len() >= 5);
    }
}

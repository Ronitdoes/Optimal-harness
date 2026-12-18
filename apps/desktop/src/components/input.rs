use crate::app::theme::{ACCENT, DIM, FOCUS, INPUT, LINE, TEXT, TEXT_SELECTION, TypographyRole};
use gpui_kit::{
    Bounds, ClipboardItem, ContentMask, Context, ElementInputHandler, EntityInputHandler,
    EventEmitter, FocusHandle, Focusable, IndentAdjustment, IntoElement, KeyDownEvent,
    LineFragment, MouseButton, Pixels, Point, Render, ShapedLine, SharedString, TextAlign, TextRun,
    UTF16Selection, Window, canvas, div, fill, point, prelude::*, px, rgb, rgba, size,
};
use std::ops::Range;
use zeroize::Zeroize;

pub struct Submitted;

pub struct Input {
    pub text: String,
    hint: SharedString,
    focus: FocusHandle,
    anchor: usize,
    cursor: usize,
    selecting: bool,
    marked: Option<Range<usize>>,
    lines: Vec<Line>,
    wrapped_height: usize,
    multiline: bool,
    secret: bool,
}

struct Line {
    shaped: ShapedLine,
    origin: Point<Pixels>,
    range: Range<usize>,
    height: Pixels,
    contains_cursor: bool,
}

impl Input {
    pub fn new(
        hint: &'static str,
        initial: String,
        multiline: bool,
        secret: bool,
        cx: &mut Context<Self>,
    ) -> Self {
        let cursor = initial.len();
        Self {
            text: initial,
            hint: hint.into(),
            focus: cx.focus_handle().tab_index(0).tab_stop(true),
            anchor: cursor,
            cursor,
            selecting: false,
            marked: None,
            lines: Vec::new(),
            wrapped_height: 1,
            multiline,
            secret,
        }
    }

    pub fn set(&mut self, value: String, cx: &mut Context<Self>) {
        if self.secret {
            self.text.zeroize();
        }
        self.text = value;
        self.cursor = self.text.len();
        self.anchor = self.cursor;
        self.selecting = false;
        self.marked = None;
        self.wrapped_height = 1;
        cx.notify();
    }

    fn visible_lines(&self) -> usize {
        if self.multiline {
            self.wrapped_height.max(
                1 + self
                    .text
                    .bytes()
                    .filter(|&byte| byte == b'\n')
                    .take(3)
                    .count(),
            )
        } else {
            1
        }
    }

    fn selection(&self) -> Range<usize> {
        self.cursor.min(self.anchor)..self.cursor.max(self.anchor)
    }

    fn to_bytes(&self, range: Range<usize>) -> Range<usize> {
        utf16_to_byte(&self.text, range.start)..utf16_to_byte(&self.text, range.end)
    }

    fn to_utf16(&self, range: Range<usize>) -> Range<usize> {
        self.text[..range.start].encode_utf16().count()
            ..self.text[..range.end].encode_utf16().count()
    }

    fn change(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        cx: &mut Context<Self>,
    ) -> Range<usize> {
        let range = range
            .map(|range| self.to_bytes(range))
            .or_else(|| self.marked.take())
            .unwrap_or_else(|| self.selection());
        let text = if self.multiline {
            text.replace("\r\n", "\n").replace('\r', "\n")
        } else {
            text.replace(['\r', '\n'], " ")
        };
        let end = if self.multiline {
            text.len()
        } else {
            let room = 4096usize.saturating_sub(self.text.len() - range.len());
            text.floor_char_boundary(room.min(text.len()))
        };
        self.text.replace_range(range.clone(), &text[..end]);
        self.cursor = range.start + end;
        self.anchor = self.cursor;
        self.marked = None;
        cx.notify();
        range.start..self.cursor
    }

    fn key(&mut self, event: &KeyDownEvent, _: &mut Window, cx: &mut Context<Self>) {
        let modifiers = event.keystroke.modifiers;
        let key = event.keystroke.key.as_str();
        let shortcut = modifiers.control || modifiers.platform;
        let shift = modifiers.shift;
        match (key, shortcut) {
            ("a", true) => {
                self.anchor = 0;
                self.cursor = self.text.len();
            }
            ("v", true) => {
                if let Some(text) = cx
                    .read_from_clipboard()
                    .and_then(|clipboard| clipboard.text())
                {
                    self.change(None, &text, cx);
                }
            }
            ("c" | "x", true) => {
                let selection = self.selection();
                if !self.secret && !selection.is_empty() {
                    cx.write_to_clipboard(ClipboardItem::new_string(self.text[selection].into()));
                    if key == "x" {
                        self.change(None, "", cx);
                    }
                }
            }
            ("enter", _) if shift && self.multiline => {
                self.change(None, "\n", cx);
            }
            ("enter", _) => cx.emit(Submitted),
            ("left" | "right" | "home" | "end", _) => {
                let previous = self.text[..self.cursor]
                    .char_indices()
                    .next_back()
                    .map_or(0, |(index, _)| index);
                let next = self.cursor
                    + self.text[self.cursor..]
                        .chars()
                        .next()
                        .map_or(0, char::len_utf8);
                self.cursor = match key {
                    "left" if !shift && self.anchor != self.cursor => self.selection().start,
                    "right" if !shift && self.anchor != self.cursor => self.selection().end,
                    "left" => previous,
                    "right" => next,
                    "home" => self.text[..self.cursor]
                        .rfind('\n')
                        .map_or(0, |index| index + 1),
                    _ => self.text[self.cursor..]
                        .find('\n')
                        .map_or(self.text.len(), |index| self.cursor + index),
                };
                if !shift {
                    self.anchor = self.cursor;
                }
            }
            ("backspace" | "delete", _) => {
                if self.anchor == self.cursor {
                    self.anchor = if key == "backspace" {
                        self.text[..self.cursor]
                            .char_indices()
                            .next_back()
                            .map_or(0, |(index, _)| index)
                    } else {
                        self.cursor
                            + self.text[self.cursor..]
                                .chars()
                                .next()
                                .map_or(0, char::len_utf8)
                    };
                }
                self.change(None, "", cx);
            }
            _ => return,
        }
        cx.stop_propagation();
        cx.notify();
    }

    fn index(&self, position: Point<Pixels>) -> Option<usize> {
        let line = self
            .lines
            .iter()
            .find(|line| position.y < line.origin.y + line.height)
            .or_else(|| self.lines.last())?;
        let displayed = line.shaped.closest_index_for_x(position.x - line.origin.x);
        let original = &self.text[line.range.clone()];
        let offset = if self.secret {
            original
                .char_indices()
                .nth(displayed / '•'.len_utf8())
                .map_or(original.len(), |(index, _)| index)
        } else {
            original.floor_char_boundary(displayed.min(original.len()))
        };
        Some(line.range.start + offset)
    }

    fn paint_lines(&self, bounds: Bounds<Pixels>, window: &mut Window) -> (Vec<Line>, usize) {
        let line_height = px(TypographyRole::ControlText.spec().line_height);
        let style = window.text_style();
        let font_size = px(TypographyRole::ControlText.spec().size);
        let mut ranges = Vec::new();
        let mut wrapper = self
            .multiline
            .then(|| window.text_system().line_wrapper(style.font(), font_size));
        let wrap_width = (bounds.size.width - px(5.)).max(px(16.));
        let mut start = 0;
        for original in self.text.split('\n') {
            let mut last = start;
            if let Some(wrapper) = &mut wrapper {
                for boundary in wrapper.wrap_line(
                    &[LineFragment::text(original)],
                    wrap_width,
                    IndentAdjustment::NoIndent,
                ) {
                    let split = start + boundary.ix;
                    ranges.push(last..split);
                    last = split;
                }
            }
            let end = start + original.len();
            ranges.push(last..end);
            start = end + 1;
        }
        let height = ranges.len().min(4);
        let cursor_line = ranges.partition_point(|range| range.start <= self.cursor) - 1;
        let max_lines = self.visible_lines();
        let origin_line = cursor_line.saturating_sub(max_lines - 1);
        let lines = ranges
            .iter()
            .enumerate()
            .skip(origin_line)
            .take(max_lines)
            .map(|(index, range)| {
                let original = &self.text[range.clone()];
                let shown: SharedString = if self.text.is_empty() {
                    self.hint.clone()
                } else if self.secret {
                    "•".repeat(original.chars().count()).into()
                } else {
                    original.to_owned().into()
                };
                let run = TextRun {
                    len: shown.len(),
                    font: style.font(),
                    color: if self.text.is_empty() {
                        rgb(DIM).into()
                    } else {
                        style.color
                    },
                    background_color: None,
                    underline: None,
                    strikethrough: None,
                };
                let shaped = window
                    .text_system()
                    .shape_line(shown, font_size, &[run], None);
                let caret = self.cursor.clamp(range.start, range.end);
                let offset = displayed_offset(original, caret - range.start, self.secret);
                let shift = if index == cursor_line {
                    (shaped.x_for_index(offset) - bounds.size.width + px(4.)).max(px(0.))
                } else {
                    px(0.)
                };
                Line {
                    shaped,
                    origin: point(
                        bounds.left() - shift,
                        bounds.top() + line_height * (index - origin_line) as f32,
                    ),
                    range: range.clone(),
                    height: line_height,
                    contains_cursor: index == cursor_line,
                }
            })
            .collect();
        (lines, height)
    }
}

fn displayed_offset(line: &str, offset: usize, secret: bool) -> usize {
    if secret {
        line[..offset].chars().count() * '•'.len_utf8()
    } else {
        offset
    }
}

fn utf16_to_byte(value: &str, target: usize) -> usize {
    let mut used = 0;
    for (index, character) in value.char_indices() {
        if used >= target {
            return index;
        }
        used += character.len_utf16();
    }
    value.len()
}

impl Drop for Input {
    fn drop(&mut self) {
        if self.secret {
            self.text.zeroize();
        }
    }
}
impl EventEmitter<Submitted> for Input {}
impl Focusable for Input {
    fn focus_handle(&self, _: &gpui_kit::App) -> FocusHandle {
        self.focus.clone()
    }
}

impl EntityInputHandler for Input {
    fn text_for_range(
        &mut self,
        range: Range<usize>,
        actual: &mut Option<Range<usize>>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<String> {
        if self.secret {
            return None;
        }
        let bytes = self.to_bytes(range);
        *actual = Some(self.to_utf16(bytes.clone()));
        Some(self.text[bytes].into())
    }
    fn selected_text_range(
        &mut self,
        _: bool,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<UTF16Selection> {
        Some(UTF16Selection {
            range: self.to_utf16(self.selection()),
            reversed: self.cursor < self.anchor,
        })
    }
    fn marked_text_range(&self, _: &mut Window, _: &mut Context<Self>) -> Option<Range<usize>> {
        self.marked.clone().map(|range| self.to_utf16(range))
    }
    fn unmark_text(&mut self, _: &mut Window, _: &mut Context<Self>) {
        self.marked = None;
    }
    fn replace_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.change(range, text, cx);
    }
    fn replace_and_mark_text_in_range(
        &mut self,
        range: Option<Range<usize>>,
        text: &str,
        selection: Option<Range<usize>>,
        _: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let inserted = self.change(range, text, cx);
        if let Some(selection) = selection {
            let current = &self.text[inserted.clone()];
            self.anchor = inserted.start + utf16_to_byte(current, selection.start);
            self.cursor = inserted.start + utf16_to_byte(current, selection.end);
        }
        self.marked = (!inserted.is_empty()).then_some(inserted);
        cx.notify();
    }
    fn bounds_for_range(
        &mut self,
        range: Range<usize>,
        bounds: Bounds<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<Bounds<Pixels>> {
        let start = self.to_bytes(range).start;
        let line = self
            .lines
            .iter()
            .rev()
            .find(|line| line.range.contains(&start) || line.range.end == start)?;
        let offset = displayed_offset(
            &self.text[line.range.clone()],
            start - line.range.start,
            self.secret,
        );
        Some(Bounds::new(
            point(
                line.origin.x + line.shaped.x_for_index(offset),
                line.origin.y,
            ),
            size(px(1.), bounds.size.height.min(line.height)),
        ))
    }
    fn character_index_for_point(
        &mut self,
        point: Point<Pixels>,
        _: &mut Window,
        _: &mut Context<Self>,
    ) -> Option<usize> {
        self.index(point)
            .map(|index| self.text[..index].encode_utf16().count())
    }
}

impl Render for Input {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let data = cx.entity();
        let paint = data.clone();
        div()
            .track_focus(&self.focus)
            .w_full()
            .min_w_0()
            .text_color(rgb(TEXT))
            .when(!self.multiline, |input| {
                input
                    .px_2()
                    .py_1()
                    .rounded(px(7.))
                    .border_1()
                    .border_color(rgba(LINE))
                    .bg(rgba(INPUT))
                    .focus(|style| style.border_color(rgba(FOCUS)))
            })
            .cursor_text()
            .on_key_down(cx.listener(Self::key))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &gpui_kit::MouseDownEvent, window, cx| {
                    this.focus.focus(window, cx);
                    if let Some(index) = this.index(event.position) {
                        this.selecting = true;
                        this.cursor = index;
                        if !event.modifiers.shift {
                            this.anchor = index;
                        }
                    }
                    cx.notify();
                }),
            )
            .on_mouse_move(
                cx.listener(|this, event: &gpui_kit::MouseMoveEvent, _, cx| {
                    this.selecting &= event.pressed_button == Some(MouseButton::Left);
                    if this.selecting
                        && let Some(index) = this.index(event.position)
                        && this.cursor != index
                    {
                        this.cursor = index;
                        cx.notify();
                    }
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.selecting = false),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, _| this.selecting = false),
            )
            .child(
                canvas(
                    move |bounds, window, app| data.read(app).paint_lines(bounds, window),
                    move |bounds, (lines, height), window, app| {
                        let input = paint.read(app);
                        let focus = input.focus.clone();
                        let text = if input.secret {
                            String::new()
                        } else {
                            input.text.clone()
                        };
                        let offsets: Vec<_> = if input.secret {
                            input
                                .text
                                .char_indices()
                                .map(|(offset, _)| offset)
                                .collect()
                        } else {
                            Vec::new()
                        };
                        let secret = input.secret;
                        let focused = focus.is_focused(window);
                        if focused {
                            window.handle_input(
                                &focus,
                                ElementInputHandler::new(bounds, paint.clone()),
                                app,
                            );
                        }
                        let selection = input.selection();
                        let cursor = input.cursor;
                        window.with_content_mask(Some(ContentMask { bounds }), |window| {
                            for line in &lines {
                                let x = |pos: usize| {
                                    let index = if secret {
                                        offsets.partition_point(|offset| *offset < pos)
                                            * '•'.len_utf8()
                                    } else {
                                        displayed_offset(
                                            &text[line.range.clone()],
                                            pos - line.range.start,
                                            false,
                                        )
                                    };
                                    line.origin.x + line.shaped.x_for_index(index)
                                };
                                let start = selection.start.max(line.range.start);
                                let end = selection.end.min(line.range.end);
                                if focused && start < end {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(x(start), line.origin.y),
                                            size(x(end) - x(start), line.height),
                                        ),
                                        rgba(TEXT_SELECTION),
                                    ));
                                }
                                let _ = line.shaped.paint(
                                    line.origin,
                                    line.height,
                                    TextAlign::Left,
                                    None,
                                    window,
                                    app,
                                );
                                if focused && selection.is_empty() && line.contains_cursor {
                                    window.paint_quad(fill(
                                        Bounds::new(
                                            point(x(cursor), line.origin.y + px(2.)),
                                            size(px(1.), line.height - px(4.)),
                                        ),
                                        rgb(ACCENT),
                                    ));
                                }
                            }
                        });
                        paint.update(app, |input, cx| {
                            input.lines = lines;
                            if input.multiline && input.wrapped_height != height {
                                input.wrapped_height = height;
                                cx.notify();
                            }
                        });
                    },
                )
                .w_full()
                .h(px(20. * self.visible_lines() as f32))
                .overflow_hidden(),
            )
    }
}

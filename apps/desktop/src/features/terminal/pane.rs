use super::*;
use super::{encode_key, pty::*, screen::*};

pub(crate) struct CloseTerminal;

impl gpui_kit::EventEmitter<CloseTerminal> for TerminalPane {}

pub(crate) struct TerminalPane {
    focus: FocusHandle,
    scroll: UniformListScrollHandle,
    screen: TerminalScreen,
    pty: Option<Box<dyn PtyHandle>>,
    cwd: PathBuf,
    shell: ShellKind,
    exited: Option<String>,
    auto_follow: bool,
    cell_width: Pixels,
    last_bounds: Option<Bounds<Pixels>>,
    generation: u64,
}

impl Focusable for TerminalPane {
    fn focus_handle(&self, _: &App) -> FocusHandle {
        self.focus.clone()
    }
}

impl TerminalPane {
    pub(crate) fn new(cwd: PathBuf, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let mut pane = Self {
            focus: cx.focus_handle(),
            scroll: UniformListScrollHandle::new(),
            screen: TerminalScreen::new(DEFAULT_COLS as usize, DEFAULT_ROWS as usize),
            pty: None,
            cwd: clean_cwd(&cwd),
            shell: ShellKind::Default,
            exited: None,
            auto_follow: true,
            cell_width: px(7.8),
            last_bounds: None,
            generation: 0,
        };
        let _ = window;
        pane.restart(cx);
        pane
    }

    pub(crate) fn focus(&self, window: &mut Window, cx: &mut Context<Self>) {
        self.focus.focus(window, cx);
    }

    pub(crate) fn sync_workspace(&mut self, workspace: &Path) {
        if !workspace.as_os_str().is_empty() {
            self.cwd = clean_cwd(workspace);
        }
    }

    pub(crate) fn restart(&mut self, cx: &mut Context<Self>) {
        self.generation = self.generation.wrapping_add(1);
        let gen_id = self.generation;
        self.pty = None;
        self.exited = None;
        self.auto_follow = true;
        self.screen = TerminalScreen::new(self.screen.cols(), self.screen.rows());

        let (tx, rx) = mpsc::channel();
        let cols = self.screen.cols().min(u16::MAX as usize) as u16;
        let rows = self.screen.rows().min(u16::MAX as usize) as u16;
        match spawn_pty(&self.cwd, self.shell, cols, rows, tx) {
            Ok(pty) => {
                self.pty = Some(pty);
                let entity = cx.entity().downgrade();
                cx.spawn(async move |_, cx| {
                    let mut rx_opt = Some(rx);
                    while let Some(rx) = rx_opt.take() {
                        let Some((events, returned_rx)) = cx
                            .background_executor()
                            .spawn(async move {
                                let first = rx.recv().ok()?;
                                let mut items = vec![first];
                                while let Ok(next) = rx.try_recv() {
                                    items.push(next);
                                    if items.len() >= 64 {
                                        break;
                                    }
                                }
                                Some((items, rx))
                            })
                            .await
                        else {
                            break;
                        };
                        let mut alive = true;
                        let _ = entity.update(cx, |this, cx| {
                            if this.generation != gen_id {
                                alive = false;
                                return;
                            }
                            for event in events {
                                match event {
                                    PtyEvent::Output(bytes) => this.screen.feed(&bytes),
                                    PtyEvent::Closed(reason) => {
                                        this.pty = None;
                                        this.exited =
                                            Some(reason.unwrap_or_else(|| "Exited".into()));
                                        alive = false;
                                    }
                                }
                            }
                            if this.auto_follow {
                                this.scroll.scroll_to_item(
                                    this.screen.total_lines().saturating_sub(1),
                                    gpui_kit::ScrollStrategy::Bottom,
                                );
                            }
                            cx.notify();
                        });
                        if !alive {
                            break;
                        }
                        rx_opt = Some(returned_rx);
                    }
                })
                .detach();
            }
            Err(err) => {
                self.exited = Some(format!("Failed to start {}: {err}", self.shell.label()));
            }
        }
        cx.notify();
    }

    fn clear_buffer(&mut self, cx: &mut Context<Self>) {
        self.screen.clear();
        self.auto_follow = true;
        cx.notify();
    }

    fn send_bytes(&mut self, bytes: &[u8], cx: &mut Context<Self>) {
        if let Some(pty) = &mut self.pty
            && pty.write_input(bytes).is_ok()
        {
            self.auto_follow = true;
            self.scroll.scroll_to_item(
                self.screen.total_lines().saturating_sub(1),
                gpui_kit::ScrollStrategy::Bottom,
            );
            cx.notify();
        }
    }

    fn sync_size(&mut self, bounds: Bounds<Pixels>, window: &Window) {
        let mono = typography::mono_font(FontWeight::NORMAL);
        let font_id = window.text_system().resolve_font(&mono);
        if let Ok(adv) = window.text_system().advance(font_id, px(FONT_SIZE_PX), 'M') {
            let w = f32::from(adv.width);
            if w > 3.0 && (w - f32::from(self.cell_width)).abs() > 0.1 {
                self.cell_width = adv.width;
            }
        }
        let avail_w = (f32::from(bounds.size.width) - 24.0).max(160.0);
        let avail_h = (f32::from(bounds.size.height) - 12.0).max(LINE_HEIGHT_PX);
        let cols = (avail_w / f32::from(self.cell_width).max(6.0)).floor() as u16;
        let rows = (avail_h / LINE_HEIGHT_PX).floor() as u16;
        let cols = cols.clamp(20, 400);
        let rows = rows.clamp(4, 160);
        if cols as usize != self.screen.cols() || rows as usize != self.screen.rows() {
            self.screen.resize(cols as usize, rows as usize);
            if let Some(pty) = &mut self.pty {
                let _ = pty.resize(cols, rows);
            }
        }
        self.last_bounds = Some(bounds);
    }

    fn render_line(cells: &[TerminalCell], cursor_col: Option<usize>, focused: bool) -> Div {
        let trimmed_end = cells
            .iter()
            .rposition(|c| c.ch != ' ' || c.fg.is_some())
            .map_or(0, |i| i + 1);
        let visible_len = trimmed_end
            .max(cursor_col.map_or(0, |c| c + 1))
            .min(cells.len());

        let mut text = String::with_capacity(visible_len.max(1));
        let mut runs: Vec<(std::ops::Range<usize>, HighlightStyle)> = Vec::new();
        for (col_ix, cell) in cells.iter().take(visible_len).enumerate() {
            let start = text.len();
            text.push(cell.ch);
            let end = text.len();
            let is_cursor = focused && cursor_col == Some(col_ix);
            if cell.fg.is_some() || cell.bold || cell.dim || is_cursor {
                let color = if is_cursor {
                    Some(rgb(PANEL).into())
                } else {
                    cell.fg.map(|hex| rgb(hex).into())
                };
                let style = HighlightStyle {
                    color,
                    background_color: is_cursor.then(|| rgb(ACCENT).into()),
                    font_weight: cell.bold.then_some(FontWeight::BOLD),
                    ..Default::default()
                };
                if let Some((prev_range, prev_style)) = runs.last_mut()
                    && prev_range.end == start
                    && *prev_style == style
                {
                    prev_range.end = end;
                } else {
                    runs.push((start..end, style));
                }
            }
        }
        if text.is_empty() {
            text.push(' ');
        }

        div()
            .h(px(LINE_HEIGHT_PX))
            .w_full()
            .whitespace_nowrap()
            .font_family(MONO_FONT)
            .with_font_fallbacks(typography::mono_fallbacks())
            .text_size(px(FONT_SIZE_PX))
            .line_height(px(LINE_HEIGHT_PX))
            .text_color(rgb(TEXT))
            .child(StyledText::new(SharedString::from(text)).with_highlights(runs))
    }
}

impl Render for TerminalPane {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let focused = self.focus.is_focused(window);
        let total = self.screen.total_lines();
        let scrollback_len = self.screen.scrollback.len();
        let (cursor_row, cursor_col) = self.screen.cursor();

        let lines: Vec<(Vec<TerminalCell>, Option<usize>)> = (0..total)
            .map(|idx| {
                let cells = self
                    .screen
                    .line_at(idx)
                    .map(<[TerminalCell]>::to_vec)
                    .unwrap_or_default();
                let cursor = (idx >= scrollback_len && idx - scrollback_len == cursor_row)
                    .then_some(cursor_col);
                (cells, cursor)
            })
            .collect();

        let list = uniform_list("terminal-lines", lines.len().max(1), move |range, _, _| {
            if lines.is_empty() {
                return vec![div().h(px(LINE_HEIGHT_PX))];
            }
            range
                .map(|idx| {
                    let (cells, cursor) = &lines[idx];
                    Self::render_line(cells, *cursor, focused)
                })
                .collect()
        })
        .track_scroll(&self.scroll)
        .size_full();

        let cwd_label = self
            .cwd
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .filter(|n| !n.is_empty())
            .unwrap_or_else(|| self.cwd.to_string_lossy().into_owned());
        let subtitle = cwd_label;

        let pane_entity = cx.entity().downgrade();

        div()
            .id("terminal-pane")
            .track_focus(&self.focus)
            .size_full()
            .rounded(px(SURFACE_RADIUS))
            .bg(rgb(WORKSPACE))
            .overflow_hidden()
            .flex()
            .flex_col()
            .on_mouse_down(
                gpui_kit::MouseButton::Left,
                cx.listener(|this, _, window, cx| {
                    this.focus(window, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let mods = event.keystroke.modifiers;
                if mods.control && event.keystroke.key == "v" {
                    cx.stop_propagation();
                    if let Some(item) = cx.read_from_clipboard()
                        && let Some(text) = item.text()
                    {
                        this.send_bytes(text.as_bytes(), cx);
                    }
                    return;
                }
                if mods.control && mods.shift && event.keystroke.key == "c" {
                    cx.stop_propagation();
                    let all: String = (0..this.screen.total_lines())
                        .filter_map(|idx| this.screen.line_at(idx))
                        .map(|cells| {
                            cells
                                .iter()
                                .map(|c| c.ch)
                                .collect::<String>()
                                .trim_end()
                                .to_owned()
                        })
                        .collect::<Vec<_>>()
                        .join("\n");
                    cx.write_to_clipboard(ClipboardItem::new_string(all));
                    return;
                }
                if let Some(bytes) = encode_key(event) {
                    cx.stop_propagation();
                    this.send_bytes(&bytes, cx);
                }
            }))
            .child(
                div()
                    .h(px(34.))
                    .flex_none()
                    .px_3()
                    .rounded_t(px(SURFACE_RADIUS))
                    .border_b_1()
                    .border_color(rgba(LINE))
                    .bg(rgba(PANEL))
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap_2()
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_2()
                            .min_w_0()
                            .child(icon(TERMINAL, 14.).text_color(rgb(ACCENT)))
                            .child(
                                div()
                                    .text_size(px(12.5))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(TEXT))
                                    .child(self.shell.label()),
                            )
                            .child(muted(subtitle).truncate())
                            .when_some(self.exited.as_ref(), |bar, reason| {
                                bar.child(
                                    div()
                                        .px_2()
                                        .py(px(1.))
                                        .rounded(px(4.))
                                        .bg(rgba(WARNING_SURFACE))
                                        .text_size(px(11.))
                                        .text_color(rgb(GOLD))
                                        .child(reason.clone()),
                                )
                            }),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap_1()
                            .flex_none()
                            .child({
                                #[cfg(windows)]
                                {
                                    let next_shell = match self.shell {
                                        ShellKind::Default => ShellKind::Cmd,
                                        ShellKind::Cmd => ShellKind::Default,
                                    };
                                    button("terminal-shell-switch", next_shell.label())
                                        .ghost()
                                        .small()
                                        .on_click(cx.listener(move |this, _, window, cx| {
                                            this.shell = next_shell;
                                            this.restart(cx);
                                            this.focus(window, cx);
                                        }))
                                        .into_any_element()
                                }
                                #[cfg(not(windows))]
                                {
                                    div().into_any_element()
                                }
                            })
                            .child(button("terminal-clear", "Clear").ghost().small().on_click(
                                cx.listener(|this, _, window, cx| {
                                    this.clear_buffer(cx);
                                    this.focus(window, cx);
                                }),
                            ))
                            .child(
                                icon_button("terminal-restart", REFRESH, "Restart terminal")
                                    .small()
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.restart(cx);
                                        this.focus(window, cx);
                                    })),
                            )
                            .child(
                                icon_button("terminal-close", CLOSE, "Close terminal")
                                    .small()
                                    .on_click(cx.listener(|_, _, _, cx| {
                                        cx.emit(CloseTerminal);
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .relative()
                    .flex_1()
                    .min_h_0()
                    .w_full()
                    .px_3()
                    .py_2()
                    .on_scroll(cx.listener(|this, event: &ScrollEvent, _, _| {
                        let y = match event.delta {
                            ScrollDelta::Lines(p) => p.y,
                            ScrollDelta::Pixels(p) => f32::from(p.y),
                        };
                        if y > 0.0 {
                            this.auto_follow = false;
                        }
                    }))
                    .child(list)
                    .child(
                        canvas(
                            move |bounds, window, app| {
                                let _ = pane_entity.update(app, |this, _| {
                                    if this.last_bounds != Some(bounds) {
                                        this.sync_size(bounds, window);
                                    }
                                });
                            },
                            |_, (), _, _| {},
                        )
                        .size_full()
                        .absolute()
                        .inset_0(),
                    )
                    .child(
                        Scrollbar::new(&self.scroll)
                            .id("terminal-scrollbar")
                            .mode(ScrollbarMode::Always),
                    ),
            )
    }
}

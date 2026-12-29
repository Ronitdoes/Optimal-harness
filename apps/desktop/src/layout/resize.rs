use super::*;
#[derive(Clone, Copy)]
pub(crate) enum ResizeTarget {
    Sessions,
    Split,
    Right,
    Terminal,
}

pub(crate) struct EmptyDrag;

impl Render for EmptyDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        div()
    }
}

pub(crate) fn terminal_resize_divider(cx: &mut Context<Desktop>) -> Div {
    div()
        .h(px(4.))
        .w_full()
        .flex_none()
        .flex()
        .items_center()
        .child(
            div().relative().h(px(1.)).w_full().child(
                resize_handle("resize-terminal", Axis::Vertical)
                    .with_appearance(std::rc::Rc::new(|handle: &ResizeHandleContext, _, _| {
                        let (width, color, alpha) = match handle.state() {
                            ResizeHandleState::Idle => {
                                return Some(div().h(px(1.)).w_full().into_any_element());
                            }
                            ResizeHandleState::Hovered => (36., 0x737373, 0.75),
                            ResizeHandleState::Pressed | ResizeHandleState::Dragging => {
                                (64., ACCENT, 0.95)
                            }
                        };
                        Some(
                            div()
                                .flex_none()
                                .h(px(1.))
                                .w_full()
                                .flex()
                                .justify_center()
                                .items_center()
                                .child(
                                    div()
                                        .flex_none()
                                        .h(px(3.))
                                        .w(px(width))
                                        .rounded_full()
                                        .bg(rgb(color))
                                        .opacity(alpha),
                                )
                                .into_any_element(),
                        )
                    }))
                    .on_drag(ResizeTarget::Terminal, |_, _, _, cx| cx.new(|_| EmptyDrag))
                    .on_mouse_down(gpui_kit::MouseButton::Left, |event, _, cx| {
                        if event.click_count >= 2 {
                            cx.stop_propagation();
                        }
                    })
                    .on_click(cx.listener(|this, event: &ClickEvent, _, cx| {
                        if event.click_count() >= 2 {
                            this.terminal_height = TERMINAL_DEFAULT_HEIGHT;
                            cx.notify();
                        }
                    })),
            ),
        )
}

pub(crate) fn resize_divider(
    id: &'static str,
    target: ResizeTarget,
    on_reset: impl Fn(&mut Desktop, &mut Window, &mut Context<Desktop>) + 'static,
    cx: &mut Context<Desktop>,
) -> Div {
    div()
        .w(px(4.))
        .h_full()
        .flex_none()
        .flex()
        .justify_center()
        .child(
            div().relative().w(px(1.)).h_full().child(
                resize_handle(id, Axis::Horizontal)
                    .with_appearance(std::rc::Rc::new(|handle: &ResizeHandleContext, _, _| {
                        let (height, color, alpha) = match handle.state() {
                            ResizeHandleState::Idle => {
                                return Some(div().w(px(1.)).h_full().into_any_element());
                            }
                            ResizeHandleState::Hovered => (36., 0x737373, 0.75),
                            ResizeHandleState::Pressed | ResizeHandleState::Dragging => {
                                (64., ACCENT, 0.95)
                            }
                        };
                        Some(
                            div()
                                .flex_none()
                                .w(px(1.))
                                .h_full()
                                .flex()
                                .items_center()
                                .child(
                                    div()
                                        .flex_none()
                                        .w(px(3.))
                                        .h(px(height))
                                        .ml(px(-1.))
                                        .rounded_full()
                                        .bg(rgb(color))
                                        .opacity(alpha),
                                )
                                .into_any_element(),
                        )
                    }))
                    .on_drag(target, |_, _, _, cx| cx.new(|_| EmptyDrag))
                    .on_double_click(cx.listener(move |this, _, window, cx| {
                        on_reset(this, window, cx);
                    })),
            ),
        )
}

impl Desktop {
    pub(crate) fn resize_pane(
        &mut self,
        event: &DragMoveEvent<ResizeTarget>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let viewport = f32::from(window.viewport_size().width);
        let x = f32::from(event.event.position.x);
        let layout = self.layout_for(window, cx);
        match *event.drag(cx) {
            ResizeTarget::Sessions => {
                let min_center = if layout.split { SPLIT_WIDTH } else { 360. };
                let max_w = (viewport - layout.right_width - min_center)
                    .clamp(MIN_SESSIONS_WIDTH, MAX_SESSIONS_WIDTH);
                self.pane_widths.sessions = (x - 2.).clamp(MIN_SESSIONS_WIDTH, max_w);
            }
            ResizeTarget::Split => {
                let left_offset = if layout.sessions {
                    layout.sessions_width + 4.
                } else {
                    7.
                };
                let right_offset = if layout.right.is_some() {
                    layout.right_width + 4.
                } else {
                    0.
                } + 7.;
                let center = (viewport - left_offset - right_offset).max(0.);
                let max_w = (center - MIN_PREVIEW_WIDTH - 4.).max(MIN_CONVERSATION_WIDTH);
                self.pane_widths.conversation =
                    Some((x - left_offset - 2.).clamp(MIN_CONVERSATION_WIDTH, max_w));
            }
            ResizeTarget::Right => {
                let Some(dock) = layout.right else { return };
                let min_center = if layout.split { SPLIT_WIDTH } else { 360. };
                let max_w = (viewport - layout.sessions_width - min_center)
                    .clamp(MIN_RIGHT_WIDTH, MAX_RIGHT_WIDTH);
                self.pane_widths
                    .set_right(dock, (viewport - 9. - x).clamp(MIN_RIGHT_WIDTH, max_w));
            }
            ResizeTarget::Terminal => {
                let vh = f32::from(window.viewport_size().height);
                let y = f32::from(event.event.position.y);
                let max_h = (vh - 180.).clamp(MIN_TERMINAL_HEIGHT, MAX_TERMINAL_HEIGHT);
                self.terminal_height = (vh - 7. - y).clamp(MIN_TERMINAL_HEIGHT, max_h);
            }
        }
        cx.notify();
    }
}

use super::*;

fn closed_message(state: &PanelState) -> &str {
    if let Some(notice) = state.notice.as_deref().filter(|text| !text.is_empty()) {
        notice
    } else if state.engine == Some("CEF") {
        "CEF browser engine closed."
    } else {
        "Browser closed. Check that Chrome, Edge, Brave or Chromium is installed."
    }
}

fn position(bounds: Bounds<Pixels>, point: Point<Pixels>, size: (f64, f64)) -> (f64, f64) {
    let axis = |distance: Pixels, extent: Pixels, pixels: f64| {
        let fraction = f64::from(f32::from(distance) / f32::from(extent).max(1.));
        (fraction * pixels).clamp(0., (pixels - 1.).max(0.))
    };
    (
        axis(point.x - bounds.origin.x, bounds.size.width, size.0),
        axis(point.y - bounds.origin.y, bounds.size.height, size.1),
    )
}

impl BrowserPane {
    fn coordinates(&self, p: Point<Pixels>) -> Option<(f64, f64)> {
        let bounds = self.bounds?;
        Some(position(
            bounds,
            p,
            (
                f64::from(f32::from(bounds.size.width)).max(1.),
                f64::from(f32::from(bounds.size.height)).max(1.),
            ),
        ))
    }

    fn pointer(
        &mut self,
        p: Point<Pixels>,
        pressed: Option<bool>,
        count: usize,
        cx: &mut Context<Self>,
    ) {
        if let Some((x, y)) = self.coordinates(p) {
            if let Some(down) = pressed {
                if !down && !self.pressed {
                    return;
                }
                self.pressed = down;
            }
            self.send(
                Control::Pointer {
                    x,
                    y,
                    pressed,
                    held: self.pressed,
                    count: count.min(3) as u8,
                },
                cx,
            );
        }
    }

    fn key(&mut self, event: &KeyDownEvent, window: &mut Window, cx: &mut Context<Self>) {
        let stroke = &event.keystroke;
        let m = stroke.modifiers;
        cx.stop_propagation();
        if m.control || m.platform {
            match stroke.key.as_str() {
                "v" => {
                    if let Some(text) = cx.read_from_clipboard().and_then(|clip| clip.text()) {
                        self.send(Control::Paste(text), cx);
                    }
                    return;
                }
                "l" | "t" => return self.edit_address(stroke.key == "t", window, cx),
                "r" => return self.send(Control::Reload, cx),
                _ => {}
            }
        }
        let modifiers = u8::from(m.alt)
            | u8::from(m.control) << 1
            | u8::from(m.platform) << 2
            | u8::from(m.shift) << 3;
        self.send(
            Control::Key {
                key: stroke.key.clone(),
                text: stroke.key_char.clone().unwrap_or_default(),
                modifiers,
            },
            cx,
        );
    }

    pub(super) fn viewport(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let pane = cx.weak_entity();
        let reduced = cx.reduce_motion() || crate::app::motion::reduced_motion();
        let cursor_overlay = if !self.state.manual
            && let Some(bounds) = self.bounds
            && let Some((overlay, animating)) =
                self.cursor
                    .render(bounds, reduced, std::time::Instant::now())
        {
            if animating {
                window.request_animation_frame();
            }
            Some(overlay)
        } else {
            None
        };
        div()
            .id("browser-viewport")
            .relative()
            .flex_1()
            .min_h_0()
            .w_full()
            .rounded_b(px(SURFACE_RADIUS))
            .overflow_hidden()
            .flex()
            .items_center()
            .justify_center()
            .when_some(
                self.image.clone().filter(|_| {
                    !self.state.suspended
                        && !self.state.restoring
                        && (!self.state.independent() || !self.current_url().is_empty())
                }),
                |el, image| {
                    el.child(
                        img(image)
                            .size_full()
                            .rounded_b(px(SURFACE_RADIUS))
                            .object_fit(ObjectFit::Fill),
                    )
                },
            )
            .when_some(cursor_overlay, |el, overlay| el.child(overlay))
            .when(
                self.image.is_none()
                    || self.state.suspended
                    || self.state.restoring
                    || self.state.independent() && self.current_url().is_empty(),
                |el| {
                    el.child(muted(if self.state.closed {
                        closed_message(&self.state)
                    } else if self.state.restoring {
                        "Restoring tabs…"
                    } else if self.state.suspended {
                        self.state.notice.as_deref().unwrap_or(
                            "Browser suspended to free a slot. Select Restore to reopen its tabs.",
                        )
                    } else if self.state.independent() && self.current_url().is_empty() {
                        "Enter an address above to start browsing"
                    } else if self.state.tabs.is_empty() {
                        "Waiting for the first approved page…"
                    } else {
                        "Loading page…"
                    }))
                },
            )
            .when(
                !self.state.tabs.is_empty() && !self.state.suspended && !self.state.restoring,
                |el| {
                    el.child(
                        canvas(
                            move |bounds, window, app| {
                                let scale = window.scale_factor();
                                let _ = pane.update(app, |this, _| {
                                    if this.bounds.map(|b| b.size) != Some(bounds.size)
                                        || (this.scale - scale).abs() > 0.01
                                    {
                                        this.scale = scale;
                                        this.panel.send(
                                            &this.state,
                                            Control::Resize(
                                                f32::from(bounds.size.width).round() as u32,
                                                f32::from(bounds.size.height).round() as u32,
                                                scale,
                                            ),
                                        );
                                    }
                                    let was_none = this.bounds.is_none();
                                    this.bounds = Some(bounds);
                                    if was_none && !this.state.manual && this.state.cursor.is_some()
                                    {
                                        window.request_animation_frame();
                                    }
                                });
                            },
                            |_, (), _, _| {},
                        )
                        .size_full()
                        .absolute()
                        .inset_0(),
                    )
                },
            )
            .when(self.state.manual, |el| {
                el.track_focus(&self.focus)
                    .on_key_down(cx.listener(Self::key))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|this, e: &gpui_kit::MouseDownEvent, window, cx| {
                            this.focus.focus(window, cx);
                            this.pointer(e.position, Some(true), e.click_count, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, e: &gpui_kit::MouseUpEvent, _, cx| {
                            this.pointer(e.position, Some(false), e.click_count, cx)
                        }),
                    )
                    .on_mouse_up_out(
                        MouseButton::Left,
                        cx.listener(|this, e: &gpui_kit::MouseUpEvent, _, cx| {
                            this.pointer(e.position, Some(false), 1, cx)
                        }),
                    )
                    .on_mouse_move(cx.listener(|this, e: &gpui_kit::MouseMoveEvent, _, cx| {
                        this.pointer(e.position, None, 0, cx)
                    }))
                    .on_scroll(cx.listener(|this, e: &ScrollEvent, _, cx| {
                        if let Some((x, y)) = this.coordinates(e.position) {
                            let delta = e.delta.pixel_delta(px(34.));
                            this.send(
                                Control::Scroll {
                                    x,
                                    y,
                                    dx: -f64::from(f32::from(delta.x)),
                                    dy: -f64::from(f32::from(delta.y)),
                                },
                                cx,
                            );
                            cx.stop_propagation();
                        }
                    }))
            })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_message_prefers_notice_and_engine() {
        let mut state = PanelState::default();
        state.closed = true;
        assert_eq!(
            closed_message(&state),
            "Browser closed. Check that Chrome, Edge, Brave or Chromium is installed."
        );
        state.engine = Some("CEF");
        assert_eq!(closed_message(&state), "CEF browser engine closed.");
        state.notice = Some("Browser is busy in another chat.".into());
        assert_eq!(closed_message(&state), "Browser is busy in another chat.");
    }
    #[test]
    fn pointer_coordinates_follow_the_scaled_frame_and_clip_drag_release() {
        let bounds = Bounds::new(
            gpui_kit::point(px(313.), px(87.)),
            gpui_kit::size(px(500.), px(250.)),
        );
        assert_eq!(
            position(bounds, gpui_kit::point(px(563.), px(212.)), (1200., 600.)),
            (600., 300.)
        );
        assert_eq!(
            position(bounds, gpui_kit::point(px(213.), px(912.)), (1200., 600.)),
            (0., 599.)
        );
    }
}

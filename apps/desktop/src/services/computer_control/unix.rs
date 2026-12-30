use super::*;
use gpui_kit::{
    AsyncApp, Bounds, Context, FontWeight, IntoElement, Render, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, div, prelude::*, px, rgb, rgba, size,
};
use tokio_util::sync::CancellationToken;

struct Badge {
    stop: CancellationToken,
    keys: StopKeys,
    started: Instant,
}

impl Render for Badge {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let elapsed = if cx.reduce_motion() || crate::app::motion::reduced_motion() {
            Duration::ZERO
        } else {
            window.request_animation_frame();
            self.started.elapsed()
        };
        let (dx, dy, ripple) = badge_cursor(elapsed);
        let radius = 8. * ripple;
        div()
            .id("take-back")
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap_2()
            .rounded(px(20.))
            .border_1()
            .border_color(rgb(0x414950))
            .bg(rgb(0x191e23))
            .text_color(rgb(0xf5f8fa))
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(
                div()
                    .relative()
                    .size(px(24.))
                    .when(ripple > 0. && ripple < 1., |icon| {
                        icon.child(
                            div()
                                .absolute()
                                .left(px(7. - radius))
                                .top(px(4. - radius))
                                .size(px(2. * radius))
                                .rounded_full()
                                .border_1()
                                .border_color(rgba(0x55dff000 | ((1. - ripple) * 210.) as u32)),
                        )
                    })
                    .child(
                        crate::theme::icon("icons/mouse-pointer-2.svg", 20.)
                            .absolute()
                            .left(px(dx))
                            .top(px(4. + dy))
                            .text_color(rgb(0x55dff0)),
                    ),
            )
            .child("Optimal has control")
            .cursor_pointer()
            .on_click(cx.listener(|this, _, _, _| this.stop.cancel()))
            .on_key_down(cx.listener(|this, event: &gpui_kit::KeyDownEvent, _, _| {
                if event.keystroke.key == "escape"
                    && !event.is_held
                    && event.keystroke.modifiers.number_of_modifiers() == 0
                    && this.keys.press(Instant::now())
                {
                    this.stop.cancel();
                }
            }))
    }
}

#[cfg(target_os = "macos")]
async fn monitor_escape(stop: CancellationToken) {
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventSourceKeyState(source: i32, key: u16) -> bool;
    }
    let pressed = || unsafe { CGEventSourceKeyState(1, 53) };
    let mut down = pressed();
    let mut keys = StopKeys::default();
    while !stop.is_cancelled() {
        tokio::time::sleep(Duration::from_millis(15)).await;
        let current = pressed();
        if current && !down && keys.press(Instant::now()) {
            stop.cancel();
        }
        down = current;
    }
}

pub(super) async fn show(
    cx: &mut AsyncApp,
    _runtime: &tokio::runtime::Handle,
    mut control: ComputerControl,
) {
    let stop = control.stop.clone();
    let opened = cx.update(|app| {
        let mut bounds = Bounds::centered(
            None,
            size(px(BADGE_WIDTH as f32), px(BADGE_HEIGHT as f32)),
            app,
        );
        if let Some(display) = app.primary_display() {
            bounds.origin.y = display.bounds().origin.y + px(42.);
        }
        app.open_window(
            WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds)),
                window_background: WindowBackgroundAppearance::Transparent,
                titlebar: None,
                kind: WindowKind::PopUp,
                focus: false,
                is_movable: false,
                is_resizable: false,
                is_minimizable: false,
                ..Default::default()
            },
            move |window, app| {
                let closing = stop.clone();
                window.on_window_should_close(app, move |_, _| {
                    closing.cancel();
                    true
                });
                app.new(|_| Badge {
                    stop,
                    started: Instant::now(),
                    keys: StopKeys::default(),
                })
            },
        )
    });
    let Ok(window) = opened.await else { return };
    if control.ready.send(()).is_ok() {
        #[cfg(target_os = "macos")]
        let monitor = _runtime.spawn(monitor_escape(control.stop.clone()));
        loop {
            tokio::select! {
                _ = control.stop.cancelled() => break,
                update = control.cursor.changed() => if update.is_err() { break; }
            }
        }
        #[cfg(target_os = "macos")]
        monitor.abort();
    }
    let _ = window.update(cx, |_, window, _| window.remove_window());
}

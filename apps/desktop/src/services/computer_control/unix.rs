use super::*;
use gpui_kit::{
    AsyncApp, Bounds, Context, FontWeight, IntoElement, Render, Window, WindowBackgroundAppearance,
    WindowBounds, WindowKind, WindowOptions, div, prelude::*, px, rgb, size,
};
use tokio_util::sync::CancellationToken;

struct Badge {
    stop: CancellationToken,
    keys: StopKeys,
}

impl Render for Badge {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let shortcut = if cfg!(target_os = "macos") {
            "Esc ×3 to take back"
        } else {
            "Esc ×3 in Optimal"
        };
        div()
            .size_full()
            .flex()
            .items_center()
            .justify_center()
            .gap_3()
            .rounded(px(22.))
            .bg(rgb(0x1d2125))
            .text_color(rgb(0xffffff))
            .text_size(px(14.))
            .font_weight(FontWeight::SEMIBOLD)
            .child(crate::theme::icon("icons/mouse-pointer-2.svg", 20.).text_color(rgb(0x55dff0)))
            .child("Optimal agent has control")
            .child(div().text_color(rgb(0x55dff0)).child(shortcut))
            .child(
                div()
                    .id("take-back")
                    .cursor_pointer()
                    .rounded(px(12.))
                    .bg(rgb(0x363e45))
                    .px_3()
                    .py_1()
                    .child("Stop")
                    .on_click(cx.listener(|this, _, _, _| this.stop.cancel())),
            )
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
        let mut bounds = Bounds::centered(None, size(px(448.), px(44.)), app);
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

#![cfg_attr(windows, windows_subsystem = "windows")]

mod app;
mod components;
mod features;
mod layout;
mod probes;
mod rendering;
mod services;
mod theme;

mod smoke {
    use anyhow::{Result, ensure};
    use gpui_kit::{
        App, Bounds, Context, IntoElement, Window, WindowBounds, WindowOptions, div, prelude::*,
        px, rgb, size,
    };
    use optimal_runtime::protocol::{Command, DEMO_STEPS, EventKind, VERSION, connect};
    use std::{cell::Cell, rc::Rc, time::Duration};

    #[derive(Default)]
    struct Demo {
        sequence: u64,
        progress: u8,
        clicks: u64,
        in_flight_renders: u64,
        status: &'static str,
    }

    impl Render for Demo {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            if self.status == "Running" {
                self.in_flight_renders += 1;
            }
            div()
                .size_full()
                .flex()
                .flex_col()
                .gap_4()
                .p_6()
                .bg(rgb(0x15201f))
                .text_color(rgb(0xf2f4eb))
                .child(div().text_xl().child("Optimal · Foundation"))
                .child(format!(
                    "{} · Step {} of {}",
                    self.status, self.progress, DEMO_STEPS
                ))
                .child(format!("Last event sequence {}", self.sequence))
                .child(
                    div()
                        .id("render-check")
                        .cursor_pointer()
                        .rounded_md()
                        .px_3()
                        .py_2()
                        .bg(rgb(0x293b36))
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.clicks += 1;
                            cx.notify();
                        }))
                        .child(format!("Check responsiveness · {} clicks", self.clicks)),
                )
        }
    }

    pub fn run() -> Result<()> {
        let smoke = std::env::args().any(|arg| arg == "--smoke");
        let runtime = tokio::runtime::Runtime::new()?;
        let (commands, mut events) = connect(runtime.handle());
        let verified = Rc::new(Cell::new(false));
        let window_opened = Rc::new(Cell::new(false));
        let result = verified.clone();
        let opened = window_opened.clone();
        gpui_kit::application().run(move |cx: &mut App| {
            let bounds = Bounds::centered(None, size(px(500.), px(280.)), cx);
            let window = cx.open_window(
                WindowOptions {
                    window_bounds: Some(WindowBounds::Windowed(bounds)),
                    ..Default::default()
                },
                |_, cx| {
                    cx.new(|_| Demo {
                        status: "Waiting for Tokio",
                        ..Demo::default()
                    })
                },
            );
            cx.on_window_closed(|cx, _| cx.quit()).detach();
            cx.spawn(async move |cx| {
                let view = match window.await.and_then(|window| window.entity(cx)) {
                    Ok(view) => view,
                    Err(error) => {
                        eprintln!("Opening the GPUI window failed: {error:#}");
                        cx.update(|cx| cx.quit());
                        return;
                    }
                };
                opened.set(true);
                cx.update(|cx| cx.activate(true));
                if commands.send(Command::start_demo(1)).is_err() {
                    eprintln!("The Tokio command receiver closed.");
                    cx.update(|cx| cx.quit());
                    return;
                }
                while let Some(event) = events.recv().await {
                    let update = view.update(cx, |demo, cx| {
                        if event.version != VERSION
                            || event.run_id != 1
                            || event.sequence != demo.sequence + 1
                        {
                            demo.status = "Invalid event";
                            cx.notify();
                            return false;
                        }
                        demo.sequence = event.sequence;
                        match event.kind {
                            EventKind::Started => demo.status = "Running",
                            EventKind::Progress { step } => demo.progress = step,
                            EventKind::Completed => {
                                demo.status = "Complete";
                                result.set(
                                    demo.in_flight_renders >= 2
                                        && demo.progress == DEMO_STEPS
                                        && demo.sequence == u64::from(DEMO_STEPS) + 2,
                                );
                            }
                            EventKind::Rejected { .. } => demo.status = "Rejected",
                        }
                        cx.notify();
                        true
                    });
                    if !update {
                        break;
                    }
                }
                if smoke {
                    cx.update(|cx| cx.quit());
                }
            })
            .detach();

            if smoke {
                let timer = cx.background_executor().timer(Duration::from_secs(8));
                cx.spawn(async move |cx| {
                    timer.await;
                    cx.update(|cx| cx.quit());
                })
                .detach();
            }
        });
        ensure!(window_opened.get(), "the GPUI window failed to open");
        if smoke {
            ensure!(
                verified.get(),
                "GPUI did not render multiple times during the Tokio run"
            );
            println!("PASS: GPUI rendered multiple times while receiving ordered Tokio events.");
        }
        Ok(())
    }
}

fn main() -> anyhow::Result<()> {
    #[cfg(unix)]
    if std::env::args_os().nth(1).as_deref()
        == Some(std::ffi::OsStr::new("--optimal-command-supervisor"))
    {
        return optimal_workspace::run_command_supervisor().map_err(Into::into);
    }
    let result = run_desktop();
    #[cfg(windows)]
    if std::env::args_os().len() == 1
        && let Err(error) = &result
    {
        use windows_sys::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MB_OK, MessageBoxW};

        let title: Vec<u16> = "Optimal could not start"
            .encode_utf16()
            .chain([0])
            .collect();
        let message: Vec<u16> = format!("{error:#}").encode_utf16().chain([0]).collect();
        unsafe {
            MessageBoxW(
                std::ptr::null_mut(),
                message.as_ptr(),
                title.as_ptr(),
                MB_OK | MB_ICONERROR,
            );
        }
    }
    result
}

fn desktop_runtime() -> std::io::Result<tokio::runtime::Runtime> {
    // SQLite, file reads and blocking tasks have their own workers. Keep
    // async scheduling proportional to the service's four concurrent runs.
    let workers = std::thread::available_parallelism().map_or(4, |n| n.get().min(4));
    tokio::runtime::Builder::new_multi_thread()
        .worker_threads(workers)
        .enable_all()
        .build()
}

fn run_desktop() -> anyhow::Result<()> {
    if std::env::args_os().len() == 2
        && std::env::args_os()
            .nth(1)
            .is_some_and(|flag| flag == "--parity-smoke")
    {
        return desktop_runtime()?.block_on(app::parity::run());
    }
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--backup-conversations" || arg == "--restore-conversations")
    {
        return services::connection::maintain_profile(
            &std::env::args_os().skip(1).collect::<Vec<_>>(),
        );
    }
    if std::env::args_os().len() == 2
        && std::env::args_os()
            .nth(1)
            .is_some_and(|arg| arg == "--version" || arg == "-V")
    {
        println!("optimal-desktop {}", env!("CARGO_PKG_VERSION"));
        return Ok(());
    }
    #[cfg(windows)]
    let _running = optimal_runtime::service::installation::protect_running_app()?;
    #[cfg(feature = "bench")]
    if std::env::args().nth(1).as_deref() == Some("--automation-smoke") {
        return desktop_runtime()?.block_on(services::automation::benchmark());
    }
    if std::env::args().any(|arg| arg == "--smoke") {
        smoke::run()
    } else {
        app::run()
    }
}

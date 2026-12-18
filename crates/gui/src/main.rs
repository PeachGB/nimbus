#![cfg_attr(all(target_os = "windows", not(test)), windows_subsystem = "windows")]
//! Start the window before opening vaults: a slow origin must never hold up the first frame.
//!
//! On Windows the release binary is a GUI-subsystem executable, so launching it from the Start
//! Menu or Explorer doesn't open a console window beside the app. Test builds keep the console
//! subsystem so the headless test harness can report as usual.

use gpui::{
    Bounds, Context, Entity, Window, WindowBounds, WindowOptions, div, prelude::*, px, size,
};
use gpui_component::Root;
use nimbus_gui::{
    layout,
    runtime::{self, Runtime},
    session::Session,
    startup::Args,
    windowing,
    workspace::Workspace,
};

struct Startup {
    workspace: Option<Entity<Workspace>>,
    status: String,
}

impl Startup {
    fn new(
        window: &mut Window,
        cx: &mut Context<Self>,
        directory: Option<std::path::PathBuf>,
        notice: Option<String>,
    ) -> Self {
        let session = Session::new(Default::default());
        let starting = runtime::spawn(cx, session.clone().start(directory));
        cx.spawn_in(window, async move |this, cx| {
            let result = starting.await;
            let _ = this.update_in(cx, |this, window, cx| {
                match result {
                    Ok(mut started) => {
                        if let Some(notice) = notice {
                            started.report.warnings.push(format!("NOTE: {notice}"));
                        }
                        this.workspace = Some(cx.new(|cx| {
                            Workspace::new_with_startup(
                                session,
                                started.report,
                                started.directory,
                                layout::path(),
                                window,
                                cx,
                            )
                        }))
                    }
                    Err(error) => {
                        this.status = format!("Nimbus couldn't open your vaults. {error}")
                    }
                }
                cx.notify();
            });
        })
        .detach();
        Self {
            workspace: None,
            status: "Opening your vaults…".into(),
        }
    }
}

impl Render for Startup {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        match &self.workspace {
            Some(view) => div().size_full().child(view.clone()),
            None => div().p_4().child(self.status.clone()),
        }
    }
}

fn main() -> std::process::ExitCode {
    let Args { directory, notice } = Args::parse(std::env::args_os().skip(1));
    windowing::run(move |cx| {
        gpui_component::init(cx);
        if let Err(error) = Runtime::init(cx) {
            nimbus_gui::diagnostic::report_startup_failure(&format!(
                "Nimbus couldn't start its background workers. {error}"
            ));
            cx.quit();
            return;
        }
        cx.on_window_closed(|cx, _| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        let options = WindowOptions {
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1100.), px(720.)),
                cx,
            ))),
            ..Default::default()
        };
        let opening = cx.open_window(options, |window, cx| {
            window.set_window_title("Nimbus");
            let startup = cx.new(|cx| Startup::new(window, cx, directory, notice));
            cx.new(|cx| Root::new(startup, window, cx))
        });
        cx.spawn(async move |cx| {
            if let Err(error) = opening.await {
                nimbus_gui::diagnostic::report_startup_failure(&format!(
                    "Nimbus couldn't open a window. {error:#}"
                ));
                cx.update(|cx| cx.quit());
            }
        })
        .detach();
    })
}

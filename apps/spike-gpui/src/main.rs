//! Rigel desktop GUI spike built on gpui + gpui-component.
//!
//! `cargo run --release` opens the prototype; `--bench` runs the automated
//! benchmark and prints one JSON line.

mod app;
mod bench;
mod data;
mod json;
mod server;
mod sys;

use std::sync::OnceLock;
use std::time::{Duration, Instant};

use gpui_kit::component::{ActiveTheme as _, Theme, ThemeMode};
use gpui_kit::*;

use crate::app::{AppView, T0};

/// Shared tokio runtime for the engine and the demo server.
pub fn runtime() -> &'static tokio::runtime::Runtime {
    static RT: OnceLock<tokio::runtime::Runtime> = OnceLock::new();
    RT.get_or_init(|| {
        tokio::runtime::Builder::new_multi_thread()
            .worker_threads(4)
            .enable_all()
            .build()
            .expect("tokio runtime")
    })
}

fn main() {
    let _ = T0.set(Instant::now());
    let bench = std::env::args().any(|a| a == "--bench");

    let (listener, port) = match server::bind() {
        Ok(v) => v,
        Err(e) => {
            eprintln!("cannot bind demo server: {e}");
            std::process::exit(1);
        }
    };
    runtime().spawn(server::serve(listener));

    gpui_kit::application().run(move |cx| {
        gpui_kit::init(cx);
        Theme::change(ThemeMode::Dark, None, cx);
        let _ = cx.theme();
        Theme::set_scrollbar_mode(gpui_kit::component::scroll::ScrollbarMode::Hover, cx);
        let opts = WindowOptions {
            titlebar: Some(TitlebarOptions {
                title: Some("Rigel".into()),
                appears_transparent: true,
                traffic_light_position: Some(point(px(16.), px(14.))),
            }),
            window_bounds: Some(WindowBounds::Windowed(Bounds::centered(
                None,
                size(px(1280.), px(800.)),
                cx,
            ))),
            window_min_size: Some(size(px(720.), px(480.))),
            // The benchmark must measure the renderer, not macOS power policy
            // (Low Power Mode / inactive windows cap gpui at ~30 fps by default).
            inactive_frame_interval: if bench {
                None
            } else {
                Some(Duration::from_micros(33_333))
            },
            low_power_frame_interval: if bench {
                None
            } else {
                Some(Duration::from_micros(33_333))
            },
            ..Default::default()
        };
        let opened = gpui_kit::open_window(opts, cx, move |window, cx| {
            let view = cx.new(|cx| AppView::new(window, cx, port, bench));
            if bench {
                let weak = view.downgrade();
                window
                    .spawn(cx, async move |cx| {
                        bench::run(weak, cx).await;
                    })
                    .detach();
            }
            view
        });
        if let Err(e) = opened {
            eprintln!("cannot open window: {e}");
            std::process::exit(1);
        }
        cx.on_window_closed(|cx, _id| {
            if cx.windows().is_empty() {
                cx.quit();
            }
        })
        .detach();
        cx.activate(true);
    });
}

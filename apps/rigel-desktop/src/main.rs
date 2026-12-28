//! Rigel desktop: a native, GPU-rendered API client built on gpui.
//!
//! ```text
//! rigel-desktop [COLLECTION_DIR]   open a collection (welcome screen if none)
//! rigel-desktop --demo             open an offline demo collection
//! rigel-desktop --bench            run the automated benchmark, print one JSON line
//! rigel-desktop --bench-scale DIR  scale scenarios on a collection (scripts/bench-scale.sh)
//! rigel-desktop --smoke-test       open the demo, send one request, exit 0/non-zero (CI)
//! rigel-desktop --qa=<case-id>     run one QA case with screenshots (docs/qa/README.md)
//! ```

// A GUI app on Windows: without this the binary is a console program, so starting Rigel
// from the Start menu or the MSI also opened an empty terminal window that closed the app
// when it was closed. Output still reaches files and pipes (`--smoke-test`, `--bench`
// redirected by scripts); it is not shown when typed in an interactive terminal.
#![cfg_attr(windows, windows_subsystem = "windows")]

mod about;
mod actions;
mod app;
mod assets;
mod assure_ui;
mod autosave;
mod bench;
mod bench_scale;
mod bulk_import;
mod chrome;
mod coll_tabs;
mod cross_wizard;
mod demo;
mod demo_server;
mod disk_conflict;
#[cfg(test)]
mod e2e_tests;
mod exec;
mod json;
#[cfg(test)]
mod layer_tests;
#[cfg(test)]
mod menu_tests;
mod model;
mod new_collection;
mod open_ui;
mod ops;
mod outside_files;
mod palette;
mod panels;
mod paths;
mod project_settings;
mod project_ui;
mod proto_tab;
mod qa;
mod rail;
mod render;
mod request_bar;
mod scene;
mod scratch;
mod send_gate;
mod session_ui;
mod sidebar;
mod sidebar_index;
mod smoke;
mod startup_error;
mod sys;
mod tabbar;
#[cfg(test)]
mod test_project;
mod theme;
mod trust;
mod ui;
mod updater;
mod varpop;
mod welcome;
mod widgets;
mod window_size;
mod ws_export;
mod ws_view;

use std::path::PathBuf;
use std::time::Instant;

use gpui::{
    App, AppContext as _, Application, Bounds, Menu, MenuItem, TitlebarOptions, WindowBounds,
    WindowOptions, point, px, size,
};
use gpui_component::Root;

use crate::app::{AppView, T0};

fn menus() -> Vec<Menu> {
    use crate::actions::*;
    vec![
        Menu {
            name: "Rigel".into(),
            items: vec![
                MenuItem::action("About Rigel", ShowAbout),
                MenuItem::separator(),
                MenuItem::action("Settings…", OpenAppSettings),
                MenuItem::separator(),
                MenuItem::action("Quit Rigel", Quit),
            ],
        },
        Menu {
            name: "File".into(),
            items: vec![
                MenuItem::action("New Project…", NewProject),
                MenuItem::action("Open Project…", OpenFolder),
                MenuItem::action("New Folder…", NewCollection),
                MenuItem::action("New Request", NewRequest),
                MenuItem::action("New Folder", NewFolder),
                MenuItem::separator(),
                MenuItem::action("Save", Save),
                MenuItem::action("Save All", SaveAll),
                MenuItem::action("Save As…", SaveAs),
                MenuItem::separator(),
                MenuItem::action("Import…", ToggleImport),
                MenuItem::action("Export Folder…", ToggleExport),
                MenuItem::separator(),
                MenuItem::action("Close Tab", CloseTab),
            ],
        },
        Menu {
            name: "Request".into(),
            items: vec![
                MenuItem::action("Send", Send),
                MenuItem::action("Cancel", CancelRequest),
                MenuItem::separator(),
                MenuItem::action("Find in Response", FindInResponse),
            ],
        },
        Menu {
            name: "View".into(),
            items: vec![
                MenuItem::action("Command Palette", OpenPalette),
                MenuItem::action("Zoom Window", ZoomWindow),
                MenuItem::action("Toggle Full Screen", ToggleFullScreen),
                MenuItem::action("Toggle Sidebar", ToggleSidebar),
                MenuItem::action("Toggle Layout", ToggleSplit),
                MenuItem::separator(),
                MenuItem::action("Project", ShowCollections),
                MenuItem::action("Environments", ShowEnvironments),
                MenuItem::action("Connections", ShowConnections),
                MenuItem::action("History", ShowHistory),
                MenuItem::action("Hidden Folders…", ShowHiddenFolders),
                MenuItem::separator(),
                MenuItem::action("Runs", ToggleRuns),
                MenuItem::action("Requirements & Traceability", ToggleRequirements),
                MenuItem::action("Load Test", ToggleLoad),
                MenuItem::action("Capture Inbox", ToggleInbox),
                MenuItem::action("Database", ToggleDatabase),
                MenuItem::action("Realtime (WebSocket, SSE…)", ToggleRealtime),
                MenuItem::action("gRPC", ToggleGrpc),
                MenuItem::action("Kafka", ToggleKafka),
                MenuItem::action("Messaging (Redis, MQTT…)", ToggleMessaging),
                MenuItem::action("Safety (policy, secrets, plugins…)", ToggleSafety),
                MenuItem::action("Mock Servers", ToggleMock),
                MenuItem::action("Kubernetes", ToggleKubernetes),
                MenuItem::action("Proxy & Interceptor", ToggleProxy),
                MenuItem::action("Network Checks", ToggleNetCheck),
                MenuItem::action("Network Log", ToggleNetLog),
                MenuItem::action("Preview Request", PreviewRequest),
                MenuItem::separator(),
                MenuItem::action("Zoom In", ZoomIn),
                MenuItem::action("Zoom Out", ZoomOut),
                MenuItem::action("Reset Zoom", ZoomReset),
                MenuItem::action("UI Larger", UiZoomIn),
                MenuItem::action("UI Smaller", UiZoomOut),
            ],
        },
        Menu {
            name: "Help".into(),
            items: vec![
                MenuItem::action("Report a Problem…", ReportProblem),
                MenuItem::action("Request a Feature…", RequestFeature),
                MenuItem::separator(),
                MenuItem::action("About Rigel", ShowAbout),
            ],
        },
    ]
}

/// Where the main window opens: its remembered bounds fitted to the display it was on (when
/// still connected; else the primary one), else centered. Bounds are relative to the display
/// they open on, so the clamp always uses that display and no other.
fn initial_bounds(
    cx: &App,
    saved: Option<&model::Settings>,
) -> (WindowBounds, Option<gpui::DisplayId>) {
    use gpui_component::PixelsExt as _;
    use window_size::{WinRect, choose_screen, fit_main};
    // Windows: keep clear of the taskbar (gpui has no work-area query).
    // (48 px assumes a bottom taskbar.)
    let reserve = if cfg!(windows) { 48.0 } else { 0.0 };
    let rect = |d: &std::rc::Rc<dyn gpui::PlatformDisplay>| {
        let b = d.bounds();
        WinRect {
            x: b.origin.x.as_f32(),
            y: b.origin.y.as_f32(),
            w: b.size.width.as_f32(),
            h: (b.size.height.as_f32() - reserve).max(1.0),
        }
    };
    let displays = cx.displays();
    let Some(primary) = cx.primary_display().as_ref().map(rect) else {
        return (
            WindowBounds::Windowed(Bounds::centered(None, size(px(1360.), px(860.)), cx)),
            None,
        );
    };
    let screens: Vec<(Option<String>, WinRect)> = displays
        .iter()
        .map(|d| (d.uuid().ok().map(|u| u.to_string()), rect(d)))
        .collect();
    let (screen, ix) = choose_screen(
        saved.and_then(|s| s.window_display.as_deref()),
        &screens,
        primary,
    );
    let display_id = ix.map(|i| displays[i].id());
    match saved.and_then(|s| fit_main(s.window, &screen).map(|r| (r, s.window_maximized))) {
        Some((r, maximized)) => {
            let b = Bounds::new(point(px(r.x), px(r.y)), size(px(r.w), px(r.h)));
            let wb = if maximized {
                WindowBounds::Maximized(b)
            } else {
                WindowBounds::Windowed(b)
            };
            (wb, display_id)
        }
        None => {
            // First launch: fit the screen (a fixed size could start above its top edge).
            let r = window_size::first_main(&primary);
            (
                WindowBounds::Windowed(Bounds::new(
                    point(px(r.x), px(r.y)),
                    size(px(r.w), px(r.h)),
                )),
                None,
            )
        }
    }
}

fn main() {
    let _ = T0.set(Instant::now());
    let args: Vec<String> = std::env::args().skip(1).collect();
    let bench = args.iter().any(|a| a == "--bench");
    let bench_scale = args.iter().any(|a| a == "--bench-scale");
    let scene_arg = args.iter().any(|a| a.starts_with("--scene="));
    let smoke = smoke::Opts::parse(&args);
    if let Some(case) = args.iter().find_map(|a| a.strip_prefix("--qa=")) {
        if case == "list" {
            qa::print_list();
            return;
        }
        qa::set_case(case);
    }
    let demo_mode = bench
        || smoke.is_some()
        || args.iter().any(|a| a == "--demo" || a == "--demo-deep")
        || (scene_arg && !args.iter().any(|a| a.starts_with("--scene=welcome")));
    let path_arg: Option<PathBuf> = args
        .iter()
        .find(|a| !a.starts_with("--"))
        .map(PathBuf::from);

    // Local log and crash reports. Demo, bench and scene runs use a throwaway
    // directory so they never touch (or offer) the user's real crash reports.
    let diag_dir = if demo_mode {
        std::env::temp_dir().join(format!("rigel-demo-diag-{}", std::process::id()))
    } else {
        paths::data_dir().join("diagnostics")
    };
    if demo_mode && std::env::var("RIGEL_DEMO_REPORT").as_deref() == Ok("crash") {
        panels::report::seed_demo_crash(&diag_dir);
    }
    rigel_diag::log::init(&diag_dir);
    rigel_diag::crash::install(rigel_diag::crash_dir(&diag_dir), "rigel-desktop");
    startup_error::install_hook(diag_dir.clone());
    let log_dir = diag_dir.clone();
    panels::report::set_diag_dir(diag_dir);
    if let Some(o) = &smoke {
        smoke::arm(o);
    }
    // Every request the app sends goes to the network log (data dir, never the workspace;
    // a throwaway directory for demo, bench, scene and smoke runs).
    if demo_mode {
        panels::netlog::service::use_dir(
            std::env::temp_dir().join(format!("rigel-demo-netlog-{}", std::process::id())),
        );
    }
    panels::netlog::service::install();
    // Large response bodies of earlier runs (spooled, pretty copies): gone at startup.
    std::thread::spawn(exec::clean_spool);

    let scene: Option<String> = args
        .iter()
        .find_map(|a| a.strip_prefix("--scene=").map(str::to_owned));
    // The demo/bench API server and collection (offline).
    let mut port = 0u16;
    let mut root = path_arg;
    if demo_mode {
        match demo_server::bind() {
            Ok((listener, p)) => {
                port = p;
                exec::runtime().spawn(demo_server::serve(listener));
            }
            Err(e) => {
                eprintln!("cannot bind demo server: {e}");
                std::process::exit(1);
            }
        }
        match demo::write_with(port, args.iter().any(|a| a == "--demo-deep")) {
            Ok(dir) => {
                // Screenshot runs of git screens bring their own repository.
                root = Some(std::env::var_os("RIGEL_DEMO_ROOT").map_or(dir, PathBuf::from));
            }
            Err(e) => {
                eprintln!("cannot write demo folder: {e}");
                std::process::exit(1);
            }
        }
    }

    Application::new()
        .with_assets(assets::Assets)
        .run(move |cx: &mut App| {
            gpui_component::init(cx);
            actions::bind(cx);
            cx.set_menus(menus());
            theme::set_dark(cx, true);

            let saved_window = (!demo_mode && !qa::active())
                .then(|| model::Settings::load(&model::settings_path()));
            let (start_bounds, start_display) = if qa::active() {
                // QA screenshots: a fixed size at a fixed place.
                (
                    WindowBounds::Windowed(Bounds::new(
                        point(px(0.), px(30.)),
                        size(px(qa::WINDOW.0), px(qa::WINDOW.1)),
                    )),
                    None,
                )
            } else {
                initial_bounds(cx, saved_window.as_ref())
            };
            let opts = WindowOptions {
                titlebar: Some(TitlebarOptions {
                    title: Some("Rigel".into()),
                    // macOS and Windows: the app draws the title bar. Linux keeps the
                    // window manager's (client-side controls appear only if the
                    // compositor requires them).
                    appears_transparent: cfg!(any(target_os = "macos", windows)),
                    traffic_light_position: Some(point(px(16.), px(13.))),
                }),
                // Linux: Rigel draws its own title bar and window buttons. gpui otherwise
                // asks for server-side decorations, and GNOME on Wayland (Ubuntu's default)
                // draws none, so the window had no minimize, maximize or close at all.
                // Where the compositor insists on drawing its own, gpui reports server-side
                // and Rigel hides its buttons (chrome.rs).
                window_decorations: cfg!(all(unix, not(target_os = "macos")))
                    .then_some(gpui::WindowDecorations::Client),
                window_bounds: Some(start_bounds),
                display_id: start_display,
                window_min_size: Some(size(px(760.), px(520.))),
                ..Default::default()
            };
            let opened = cx.open_window(opts, move |window, cx| {
                // Follow the system appearance from the first frame.
                theme::set_dark(
                    cx,
                    matches!(
                        window.appearance(),
                        gpui::WindowAppearance::Dark | gpui::WindowAppearance::VibrantDark
                    ),
                );
                let view = cx.new(|cx| AppView::new(window, cx, root.clone(), demo_mode));
                view.update(cx, |v, cx| v.track_window_bounds(window, cx));
                if let Some(scene) = scene.clone() {
                    let weak = view.downgrade();
                    window
                        .spawn(cx, async move |cx| scene::run(weak, scene, cx).await)
                        .detach();
                }
                if qa::active() {
                    let weak = view.downgrade();
                    window
                        .spawn(cx, async move |cx| qa::run(weak, cx).await)
                        .detach();
                }
                if bench_scale {
                    let weak = view.downgrade();
                    window
                        .spawn(cx, async move |cx| {
                            bench_scale::run(weak, cx).await;
                        })
                        .detach();
                }
                if let Some(o) = smoke.clone() {
                    let weak = view.downgrade();
                    window
                        .spawn(cx, async move |cx| smoke::run(weak, o, cx).await)
                        .detach();
                }
                if bench {
                    let weak = view.downgrade();
                    window
                        .spawn(cx, async move |cx| {
                            bench::run(weak, port, cx).await;
                        })
                        .detach();
                }
                {
                    // Closing the window must not silently drop unsaved tabs.
                    let v = view.clone();
                    window.on_window_should_close(cx, move |_, cx| {
                        v.update(cx, |this, cx| this.should_close(cx))
                    });
                }
                cx.new(|cx| Root::new(view, window, cx))
            });
            match opened {
                Ok(_) => startup_error::window_opened(),
                Err(e) => {
                    startup_error::show(&format!("{e:#}"), Some(&log_dir));
                    std::process::exit(1);
                }
            }
            cx.on_window_closed(|cx| {
                if cx.windows().is_empty() {
                    cx.quit();
                }
            })
            .detach();
            cx.activate(true);
        });
}

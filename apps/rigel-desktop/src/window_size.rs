//! Window sizes (BUG-015): the main window's remembered bounds, each tool sheet's remembered
//! size, and the rules that keep both on screen and above a sensible minimum. The rules are
//! pure functions on plain numbers so they can be tested without a window.

use gpui::{Context, Window};
use gpui_component::PixelsExt as _;
use serde::{Deserialize, Serialize};

use crate::app::AppView;

/// Smallest main window (matches the window's own minimum size).
pub const MIN_MAIN: (f32, f32) = (760.0, 520.0);
/// Smallest tool sheet in px (before UI scale); never larger than the window allows.
pub const MIN_SHEET: (f32, f32) = (480.0, 320.0);
/// Smallest side drawer width.
pub const MIN_DRAWER: f32 = 320.0;
/// A sheet never covers more than this share of the window.
pub const MAX_SHEET: (f32, f32) = (0.96, 0.92);

/// A window rectangle in screen px.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct WinRect {
    /// Left edge.
    pub x: f32,
    /// Top edge.
    pub y: f32,
    /// Width.
    pub w: f32,
    /// Height.
    pub h: f32,
}

impl WinRect {
    fn finite(&self) -> bool {
        [self.x, self.y, self.w, self.h]
            .iter()
            .all(|v| v.is_finite())
    }
}

/// The remembered main window bounds fitted to `screen`: a size between the minimum and the
/// screen, and a position that keeps the whole window on it. `None` when nothing usable was
/// saved. `screen` must be the screen the window opens on, never another one.
pub fn fit_main(saved: Option<WinRect>, screen: &WinRect) -> Option<WinRect> {
    let saved = saved.filter(WinRect::finite)?;
    if !screen.finite() {
        // A NaN screen size would make clamp(min, max) panic.
        return None;
    }
    let w = saved.w.clamp(MIN_MAIN.0.min(screen.w), screen.w);
    let h = saved.h.clamp(MIN_MAIN.1.min(screen.h), screen.h);
    let x = saved
        .x
        .clamp(screen.x, (screen.x + screen.w - w).max(screen.x));
    let y = saved
        .y
        .clamp(screen.y, (screen.y + screen.h - h).max(screen.y));
    Some(WinRect { x, y, w, h })
}

/// The main window's preferred first-launch size (unscaled px).
pub const FIRST_MAIN: (f32, f32) = (1360.0, 860.0);

/// The main window on first launch (nothing saved): [`FIRST_MAIN`], but at most 90% of the
/// screen's usable area, and centered in it. A fixed 1360x860 centered on a smaller screen
/// (a laptop at 150% scaling has about 1280x720) put the title bar, and with it the window
/// buttons, above the top of the screen on Windows and Linux.
pub fn first_main(screen: &WinRect) -> WinRect {
    let fit = |pref: f32, min: f32, avail: f32| pref.min(avail * 0.9).max(min.min(avail));
    let w = fit(FIRST_MAIN.0, MIN_MAIN.0, screen.w);
    let h = fit(FIRST_MAIN.1, MIN_MAIN.1, screen.h);
    WinRect {
        x: screen.x + ((screen.w - w) / 2.0).max(0.0),
        y: screen.y + ((screen.h - h) / 2.0).max(0.0),
        w,
        h,
    }
}

/// The screen the main window opens on: the saved display when it is still connected (its index
/// in `screens`, each `(stable id, bounds)`), else the primary screen with no display request.
pub fn choose_screen(
    saved: Option<&str>,
    screens: &[(Option<String>, WinRect)],
    primary: WinRect,
) -> (WinRect, Option<usize>) {
    let found = saved.and_then(|id| {
        screens
            .iter()
            .position(|(sid, _)| sid.as_deref() == Some(id))
    });
    match found {
        Some(i) => (screens[i].1, Some(i)),
        None => (primary, None),
    }
}

/// A tool sheet's size kept inside the window: at least [`MIN_SHEET`] (or the window, when it
/// is smaller) and at most [`MAX_SHEET`] of `avail` (the window's size in unscaled px).
pub fn fit_sheet(size: (f32, f32), avail: (f32, f32)) -> (f32, f32) {
    let max = (avail.0 * MAX_SHEET.0, avail.1 * MAX_SHEET.1);
    let min = (MIN_SHEET.0.min(max.0), MIN_SHEET.1.min(max.1));
    let fin = |v: f32, d: f32| if v.is_finite() { v } else { d };
    (
        fin(size.0, min.0).clamp(min.0, max.0.max(min.0)),
        fin(size.1, min.1).clamp(min.1, max.1.max(min.1)),
    )
}

/// A side drawer's width kept between [`MIN_DRAWER`] and most of the window.
pub fn fit_drawer(w: f32, avail_w: f32) -> f32 {
    let max = (avail_w * MAX_SHEET.0).max(MIN_DRAWER.min(avail_w));
    let min = MIN_DRAWER.min(max);
    (if w.is_finite() { w } else { min }).clamp(min, max)
}

/// The size of a centered sheet while an edge is dragged: the pointer is on the edge, so the
/// sheet is twice the distance from the window's center on each axis being dragged. `grab`
/// says which axes move; the other keeps `current`. Always within [`fit_sheet`]'s bounds.
pub fn drag_sheet(
    pointer: (f32, f32),
    window: (f32, f32),
    grab: (bool, bool),
    current: (f32, f32),
    scale: f32,
) -> (f32, f32) {
    let sc = if scale > 0.0 { scale } else { 1.0 };
    let avail = (window.0 / sc, window.1 / sc);
    let want = (
        if grab.0 {
            2.0 * (pointer.0 - window.0 / 2.0).abs() / sc
        } else {
            current.0
        },
        if grab.1 {
            2.0 * (pointer.1 - window.1 / 2.0).abs() / sc
        } else {
            current.1
        },
    );
    let fit = fit_sheet(want, avail);
    // An axis that is not dragged keeps its value as is (height 0 means "fits its content").
    (
        if grab.0 { fit.0 } else { current.0 },
        if grab.1 { fit.1 } else { current.1 },
    )
}

/// Debounce for writing the settings file while a window is dragged or resized.
static SAVE_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

impl AppView {
    /// Remember the main window's bounds in the settings as it moves and resizes (saved once
    /// the changes stop). Demo and QA runs are not remembered.
    pub fn track_window_bounds(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.ephemeral || crate::qa::active() {
            return;
        }
        cx.observe_window_bounds(window, |this, window, cx| {
            this.remember_window(window, cx);
        })
        .detach();
        // The last moves (still inside the debounce) are written when the app quits.
        cx.on_app_quit(|this, _| {
            this.save_settings();
            async {}
        })
        .detach();
    }

    /// Write the settings once changes (a drag, a resize) have stopped for a moment.
    pub fn save_settings_soon(&mut self, cx: &mut Context<Self>) {
        let n = SAVE_GEN.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
        cx.spawn(async move |this, cx| {
            cx.background_executor()
                .timer(std::time::Duration::from_millis(600))
                .await;
            this.update(cx, |this, _| {
                if SAVE_GEN.load(std::sync::atomic::Ordering::Relaxed) == n {
                    this.save_settings();
                }
            })
            .ok();
        })
        .detach();
    }

    fn remember_window(&mut self, window: &Window, cx: &mut Context<Self>) {
        let (b, maximized) = match window.window_bounds() {
            gpui::WindowBounds::Windowed(b) => (b, false),
            gpui::WindowBounds::Maximized(b) => (b, true),
            // Full screen restores to a normal window next time.
            gpui::WindowBounds::Fullscreen(b) => (b, false),
        };
        let r = WinRect {
            x: b.origin.x.as_f32(),
            y: b.origin.y.as_f32(),
            w: b.size.width.as_f32(),
            h: b.size.height.as_f32(),
        };
        if !r.finite() || r.w < 200.0 || r.h < 200.0 {
            return;
        }
        let display = window
            .display(cx)
            .and_then(|d| d.uuid().ok())
            .map(|u| u.to_string());
        if self.settings.window == Some(r)
            && self.settings.window_maximized == maximized
            && self.settings.window_display == display
        {
            return;
        }
        self.settings.window = Some(r);
        self.settings.window_display = display;
        self.settings.window_maximized = maximized;
        self.save_settings_soon(cx);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_main_rejects_a_non_finite_screen() {
        let ok = WinRect {
            x: 0.0,
            y: 0.0,
            w: 800.0,
            h: 600.0,
        };
        let bad = WinRect {
            x: 0.0,
            y: 0.0,
            w: f32::NAN,
            h: 600.0,
        };
        assert!(fit_main(Some(ok), &bad).is_none());
    }

    #[test]
    fn first_launch_fits_small_screens_and_keeps_the_title_bar_visible() {
        // 1920x1080 at 150% minus a 48 px taskbar: the old fixed 1360x860 started at y < 0.
        let laptop = WinRect {
            x: 0.0,
            y: 0.0,
            w: 1280.0,
            h: 672.0,
        };
        let r = first_main(&laptop);
        assert!(r.y >= laptop.y && r.x >= laptop.x);
        assert!(r.x + r.w <= laptop.x + laptop.w && r.y + r.h <= laptop.y + laptop.h);
        assert!((r.w - 1152.0).abs() < 0.01 && (r.h - 604.8).abs() < 0.01);
        // A large screen gets the preferred size, centered.
        let big = WinRect {
            x: 0.0,
            y: 0.0,
            w: 2560.0,
            h: 1392.0,
        };
        let r = first_main(&big);
        assert_eq!((r.w, r.h), FIRST_MAIN);
        assert_eq!((r.x, r.y), (600.0, 266.0));
        // A second monitor to the left: stays on it.
        let left = WinRect {
            x: -1024.0,
            y: 0.0,
            w: 1024.0,
            h: 720.0,
        };
        let r = first_main(&left);
        assert!(r.x >= -1024.0 && r.x + r.w <= 0.0 && r.y >= 0.0);
        // Smaller than the minimum window: the screen wins, nothing off-screen.
        let tiny = WinRect {
            x: 0.0,
            y: 0.0,
            w: 700.0,
            h: 500.0,
        };
        let r = first_main(&tiny);
        assert!(r.x >= 0.0 && r.y >= 0.0 && r.w <= 700.0 && r.h <= 500.0);
    }

    const SCREEN: WinRect = WinRect {
        x: 0.0,
        y: 0.0,
        w: 1920.0,
        h: 1080.0,
    };

    #[test]
    fn main_window_round_trips_through_the_settings_file() {
        let mut s = crate::model::Settings::default();
        let r = WinRect {
            x: 120.0,
            y: 80.0,
            w: 1200.0,
            h: 800.0,
        };
        s.window = Some(r);
        s.window_maximized = true;
        s.tool_sizes
            .insert(crate::panels::host::Tool::Kafka.key(), (900.0, 600.0));
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("settings.toml");
        s.save(&path);
        let back = crate::model::Settings::load(&path);
        assert_eq!(back.window, Some(r));
        assert!(back.window_maximized);
        assert_eq!(back.tool_sizes.get("Kafka"), Some(&(900.0, 600.0)));
        assert_eq!(fit_main(back.window, &SCREEN), Some(r));
    }

    #[test]
    fn a_saved_window_is_clamped_to_its_screen() {
        // Saved on a bigger screen: shrinks and moves back on.
        let big = WinRect {
            x: 3000.0,
            y: -200.0,
            w: 4000.0,
            h: 2400.0,
        };
        let r = fit_main(Some(big), &SCREEN).unwrap();
        assert!(r.x >= 0.0 && r.x + r.w <= 1920.0);
        assert!(r.y >= 0.0 && r.y + r.h <= 1080.0);
        // Too small: raised to the minimum.
        let tiny = WinRect {
            x: 10.0,
            y: 10.0,
            w: 100.0,
            h: 100.0,
        };
        let r = fit_main(Some(tiny), &SCREEN).unwrap();
        assert_eq!((r.w, r.h), MIN_MAIN);
        assert_eq!(fit_main(None, &SCREEN), None);
        let nan = WinRect {
            x: f32::NAN,
            ..tiny
        };
        assert_eq!(fit_main(Some(nan), &SCREEN), None);
    }

    #[test]
    fn the_saved_display_is_used_only_while_it_is_connected() {
        // macOS: every display's bounds start at (0, 0) and window bounds are relative to it.
        let external = WinRect {
            x: 0.0,
            y: 0.0,
            w: 2560.0,
            h: 1440.0,
        };
        let screens = [
            (Some("laptop".to_owned()), SCREEN),
            (Some("external".to_owned()), external),
        ];
        let (s, ix) = choose_screen(Some("external"), &screens, SCREEN);
        assert_eq!((s, ix), (external, Some(1)));
        // A window saved on the external screen fits there, not the laptop screen.
        let saved = WinRect {
            x: 100.0,
            y: 100.0,
            w: 2400.0,
            h: 1300.0,
        };
        assert_eq!(fit_main(Some(saved), &s), Some(saved));
        // Unplugged: the primary screen, no display request, and the window is clamped to it.
        let (s, ix) = choose_screen(Some("external"), &screens[..1], SCREEN);
        assert_eq!((s, ix), (SCREEN, None));
        let r = fit_main(Some(saved), &s).unwrap();
        assert!(r.x + r.w <= 1920.0 && r.y + r.h <= 1080.0);
        // Nothing saved: the primary screen.
        assert_eq!(choose_screen(None, &screens, SCREEN), (SCREEN, None));
    }

    #[test]
    fn sheets_respect_minimum_and_window() {
        let avail = (1360.0, 860.0);
        assert_eq!(fit_sheet((100.0, 100.0), avail), MIN_SHEET);
        let (w, h) = fit_sheet((5000.0, 5000.0), avail);
        assert_eq!((w, h), (1360.0 * 0.96, 860.0 * 0.92));
        // A window smaller than the minimum: the window rules.
        let (w, _) = fit_sheet((900.0, 600.0), (400.0, 700.0));
        assert!(w <= 400.0 * 0.96 + 0.01);
        assert!((fit_drawer(50.0, 1360.0) - MIN_DRAWER).abs() < 0.01);
    }

    #[test]
    fn dragging_an_edge_follows_the_pointer_and_stops_at_the_minimum() {
        let win = (1360.0, 860.0);
        // Right edge at x = 1000: half-width 320 from the center 680.
        let r = drag_sheet((1000.0, 430.0), win, (true, false), (900.0, 500.0), 1.0);
        assert_eq!(r, (640.0, 500.0));
        // Pulled past the center: minimum, not negative.
        let r = drag_sheet((690.0, 430.0), win, (true, true), (900.0, 500.0), 1.0);
        assert_eq!(r, MIN_SHEET);
        // Far outside: capped at the window share.
        let r = drag_sheet((5000.0, 430.0), win, (true, false), (900.0, 500.0), 1.0);
        assert_eq!(r.0, 1360.0 * 0.96);
        // UI scale 2: the same pointer is half as many logical px.
        let r = drag_sheet((1000.0, 430.0), win, (true, false), (900.0, 500.0), 2.0);
        assert_eq!(r.0, MIN_SHEET.0);
    }
}

//! Mouse input for the QA driver: an `NSEvent` built for this app's own window and handed
//! to that window's `sendEvent:`, so it goes through AppKit, gpui's view, hit-testing and
//! the element's handlers exactly like a real click. Nothing is posted to the system event
//! stream (a scroll `CGEvent` is only built as the source of an `NSEvent`, never posted):
//! another app's window can never receive it.
//!
//! macOS only; elsewhere every call reports that mouse steps are not supported.

/// A mouse event kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Move without a button.
    Move,
    /// Left button down.
    LeftDown,
    /// Left button up.
    LeftUp,
    /// Move with the left button held.
    LeftDrag,
    /// Right button down.
    RightDown,
    /// Right button up.
    RightUp,
}

/// Send one mouse event at `(x, y)` (gpui window coordinates: logical pixels from the
/// top-left of the content).
#[cfg(target_os = "macos")]
pub fn send(kind: Kind, x: f32, y: f32, clicks: i64) -> Result<(), String> {
    use std::ffi::{c_char, c_void};

    type Id = *mut c_void;
    type Sel = *mut c_void;
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Point,
    }
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }
    #[link(name = "AppKit", kind = "framework")]
    unsafe extern "C" {}

    // SAFETY: every message below is sent with the exact argument and return types of the
    // AppKit method it names (cast from `objc_msgSend`), on the main thread (the QA driver
    // runs on gpui's foreground executor), to objects that AppKit keeps alive while the
    // window is open; nil results are checked before use.
    unsafe {
        let sel = |s: &[u8]| sel_registerName(s.as_ptr().cast());
        let msg0: unsafe extern "C" fn(Id, Sel) -> Id =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_ix: unsafe extern "C" fn(Id, Sel, u64) -> Id =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_u: unsafe extern "C" fn(Id, Sel) -> u64 =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_i: unsafe extern "C" fn(Id, Sel) -> i64 =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_b: unsafe extern "C" fn(Id, Sel) -> bool =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_rect: unsafe extern "C" fn(Id, Sel) -> Rect =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_send: unsafe extern "C" fn(Id, Sel, Id) =
            std::mem::transmute(objc_msgSend as *const ());
        #[allow(clippy::type_complexity)]
        let make: unsafe extern "C" fn(
            Id,
            Sel,
            u64,
            Point,
            u64,
            f64,
            i64,
            Id,
            i64,
            i64,
            f32,
        ) -> Id = std::mem::transmute(objc_msgSend as *const ());

        let app = msg0(
            objc_getClass(c"NSApplication".as_ptr()),
            sel(b"sharedApplication\0"),
        );
        if app.is_null() {
            return Err("no NSApplication".into());
        }
        // This process's visible window (the QA run opens exactly one).
        let windows = msg0(app, sel(b"windows\0"));
        let count = msg_u(windows, sel(b"count\0"));
        let mut window: Id = std::ptr::null_mut();
        for i in 0..count {
            let w = msg_ix(windows, sel(b"objectAtIndex:\0"), i);
            if !w.is_null() && msg_b(w, sel(b"isVisible\0")) {
                window = w;
                break;
            }
        }
        if window.is_null() {
            return Err("no visible window of this app".into());
        }
        let content = msg0(window, sel(b"contentView\0"));
        if content.is_null() {
            return Err("the window has no content view".into());
        }
        let frame = msg_rect(content, sel(b"frame\0"));
        let location = Point {
            x: x as f64,
            y: frame.size.y - y as f64,
        };
        let number = msg_i(window, sel(b"windowNumber\0"));
        let ty: u64 = match kind {
            Kind::LeftDown => 1,
            Kind::LeftUp => 2,
            Kind::RightDown => 3,
            Kind::RightUp => 4,
            Kind::Move => 5,
            Kind::LeftDrag => 6,
        };
        let pressure = match kind {
            Kind::LeftDown | Kind::RightDown | Kind::LeftDrag => 1.0,
            _ => 0.0,
        };
        let info = msg0(
            objc_getClass(c"NSProcessInfo".as_ptr()),
            sel(b"processInfo\0"),
        );
        let uptime: unsafe extern "C" fn(Id, Sel) -> f64 =
            std::mem::transmute(objc_msgSend as *const ());
        let now = uptime(info, sel(b"systemUptime\0"));
        let event = make(
            objc_getClass(c"NSEvent".as_ptr()),
            sel(b"mouseEventWithType:location:modifierFlags:timestamp:windowNumber:context:eventNumber:clickCount:pressure:\0"),
            ty,
            location,
            0,
            now,
            number,
            std::ptr::null_mut(),
            0,
            clicks,
            pressure,
        );
        if event.is_null() {
            return Err("NSEvent was not created".into());
        }
        // AppKit leaves the button number of a built right-button event at 0 (left), and
        // gpui reads the button from it: copy through a CGEvent with button 1 (right).
        let event = if matches!(kind, Kind::RightDown | Kind::RightUp) {
            #[link(name = "CoreGraphics", kind = "framework")]
            unsafe extern "C" {
                fn CGEventSetIntegerValueField(e: *mut c_void, field: u32, v: i64);
            }
            let msg_cg: unsafe extern "C" fn(Id, Sel) -> *mut c_void =
                std::mem::transmute(objc_msgSend as *const ());
            let msg_p: unsafe extern "C" fn(Id, Sel, *mut c_void) -> Id =
                std::mem::transmute(objc_msgSend as *const ());
            let cg = msg_cg(event, sel(b"CGEvent\0"));
            if cg.is_null() {
                return Err("no CGEvent for the right-button event".into());
            }
            // kCGMouseEventButtonNumber, and the window under the pointer.
            CGEventSetIntegerValueField(cg, 3, 1);
            CGEventSetIntegerValueField(cg, 91, number);
            CGEventSetIntegerValueField(cg, 92, number);
            let e = msg_p(
                objc_getClass(c"NSEvent".as_ptr()),
                sel(b"eventWithCGEvent:\0"),
                cg,
            );
            if e.is_null() {
                return Err("right-button NSEvent was not created".into());
            }
            e
        } else {
            event
        };
        msg_send(window, sel(b"sendEvent:\0"), event);
    }
    Ok(())
}

/// Scroll by `dy` pixels (negative: reveal content further down) with the pointer at
/// `(x, y)` (gpui window coordinates).
#[cfg(target_os = "macos")]
pub fn scroll(x: f32, y: f32, dy: i32) -> Result<(), String> {
    use std::ffi::{c_char, c_void};

    type Id = *mut c_void;
    type Sel = *mut c_void;
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Point {
        x: f64,
        y: f64,
    }
    #[repr(C)]
    #[derive(Clone, Copy)]
    struct Rect {
        origin: Point,
        size: Point,
    }
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Id;
        fn sel_registerName(name: *const c_char) -> Sel;
        fn objc_msgSend();
    }
    #[link(name = "CoreGraphics", kind = "framework")]
    unsafe extern "C" {
        fn CGEventCreateScrollWheelEvent2(
            source: *const c_void,
            units: u32,
            count: u32,
            w1: i32,
            w2: i32,
            w3: i32,
        ) -> *mut c_void;
        fn CGEventSetLocation(e: *mut c_void, p: Point);
        fn CGEventSetIntegerValueField(e: *mut c_void, field: u32, v: i64);
    }
    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        fn CFRelease(p: *const c_void);
    }

    // SAFETY: as in `send`: exact method signatures, main thread, nil checks; the CGEvent is
    // created here, only read by `eventWithCGEvent:` and released after.
    unsafe {
        let sel = |s: &[u8]| sel_registerName(s.as_ptr().cast());
        let msg0: unsafe extern "C" fn(Id, Sel) -> Id =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_ix: unsafe extern "C" fn(Id, Sel, u64) -> Id =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_u: unsafe extern "C" fn(Id, Sel) -> u64 =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_i: unsafe extern "C" fn(Id, Sel) -> i64 =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_b: unsafe extern "C" fn(Id, Sel) -> bool =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_rect: unsafe extern "C" fn(Id, Sel) -> Rect =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_pt: unsafe extern "C" fn(Id, Sel, Point) -> Point =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_p: unsafe extern "C" fn(Id, Sel, *mut c_void) -> Id =
            std::mem::transmute(objc_msgSend as *const ());
        let msg_send: unsafe extern "C" fn(Id, Sel, Id) =
            std::mem::transmute(objc_msgSend as *const ());

        let app = msg0(
            objc_getClass(c"NSApplication".as_ptr()),
            sel(b"sharedApplication\0"),
        );
        if app.is_null() {
            return Err("no NSApplication".into());
        }
        let windows = msg0(app, sel(b"windows\0"));
        let count = msg_u(windows, sel(b"count\0"));
        let mut window: Id = std::ptr::null_mut();
        for i in 0..count {
            let w = msg_ix(windows, sel(b"objectAtIndex:\0"), i);
            if !w.is_null() && msg_b(w, sel(b"isVisible\0")) {
                window = w;
                break;
            }
        }
        if window.is_null() {
            return Err("no visible window of this app".into());
        }
        let content = msg0(window, sel(b"contentView\0"));
        if content.is_null() {
            return Err("the window has no content view".into());
        }
        let frame = msg_rect(content, sel(b"frame\0"));
        let in_window = Point {
            x: x as f64,
            y: frame.size.y - y as f64,
        };
        // Window -> screen (bottom-left origin) -> CG global (top-left of the main screen).
        let on_screen = msg_pt(window, sel(b"convertPointToScreen:\0"), in_window);
        let screens = msg0(objc_getClass(c"NSScreen".as_ptr()), sel(b"screens\0"));
        if screens.is_null() || msg_u(screens, sel(b"count\0")) == 0 {
            return Err("no screen".into());
        }
        let main = msg_ix(screens, sel(b"objectAtIndex:\0"), 0);
        let main_h = msg_rect(main, sel(b"frame\0")).size.y;
        let ev = CGEventCreateScrollWheelEvent2(std::ptr::null(), 0, 1, dy, 0, 0);
        if ev.is_null() {
            return Err("scroll event was not created".into());
        }
        // The event is built without a window, so AppKit reports its screen position as its
        // window position: place it at the window point, as seen from the screen origin.
        let _ = on_screen;
        CGEventSetLocation(
            ev,
            Point {
                x: in_window.x,
                y: main_h - in_window.y,
            },
        );
        // The window under the pointer: AppKit uses these to target the NSEvent.
        let number = msg_i(window, sel(b"windowNumber\0"));
        CGEventSetIntegerValueField(ev, 91, number);
        CGEventSetIntegerValueField(ev, 92, number);
        let event = msg_p(
            objc_getClass(c"NSEvent".as_ptr()),
            sel(b"eventWithCGEvent:\0"),
            ev,
        );
        CFRelease(ev);
        if event.is_null() {
            return Err("NSEvent was not created".into());
        }
        // It must land where it was aimed, or it would scroll something else.
        let msg_loc: unsafe extern "C" fn(Id, Sel) -> Point =
            std::mem::transmute(objc_msgSend as *const ());
        let got = msg_loc(event, sel(b"locationInWindow\0"));
        if (got.x - in_window.x).abs() > 2.0 || (got.y - in_window.y).abs() > 2.0 {
            return Err(format!(
                "the scroll event lands at {:.0},{:.0}, not {:.0},{:.0} (window {:?})",
                got.x,
                got.y,
                in_window.x,
                in_window.y,
                msg0(event, sel(b"window\0"))
            ));
        }
        let msg_f: unsafe extern "C" fn(Id, Sel) -> f64 =
            std::mem::transmute(objc_msgSend as *const ());
        let delta = msg_f(event, sel(b"scrollingDeltaY\0"));
        if delta.abs() < 0.5 {
            return Err(format!("the scroll event carries no delta (asked {dy})"));
        }
        // Straight to gpui's view (the window does not route a window-less scroll event).
        msg_send(content, sel(b"scrollWheel:\0"), event);
    }
    Ok(())
}

/// Scroll (not supported on this platform).
#[cfg(not(target_os = "macos"))]
pub fn scroll(_: f32, _: f32, _: i32) -> Result<(), String> {
    Err("QA scroll steps need macOS".into())
}

/// Send one mouse event (not supported on this platform).
#[cfg(not(target_os = "macos"))]
pub fn send(_: Kind, _: f32, _: f32, _: i64) -> Result<(), String> {
    Err("QA mouse steps need macOS".into())
}

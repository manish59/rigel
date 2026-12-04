//! A clear message when the window cannot open, usually because no working graphics
//! driver was found. On Windows the app has no console, so a bare `eprintln!` would mean
//! "nothing happens": show a native message box there, and print and log everywhere.

use std::sync::atomic::{AtomicBool, Ordering};

static WINDOW_OPENED: AtomicBool = AtomicBool::new(false);

/// Mark the first window as open: later panics are ordinary crashes, not start-up failures.
pub fn window_opened() {
    WINDOW_OPENED.store(true, Ordering::SeqCst);
}

/// True when a panic message looks like a graphics start-up failure.
pub fn looks_like_graphics(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    [
        "vulkan", "gpu", "adapter", "dxgi", "direct3d", "d3d11", "directx", "blade", "metal",
        "graphics", "renderer", "wgpu", "egl", "display", "wayland", "x11",
    ]
    .iter()
    .any(|k| m.contains(k))
}

/// The message shown to the user, with the platform's next steps.
pub fn text(detail: &str, log_dir: Option<&std::path::Path>) -> String {
    let mut s = String::from(
        "Rigel could not open its window. This usually means no working graphics driver \
         was found.\n\n",
    );
    s.push_str("What to try:\n");
    if cfg!(windows) {
        s.push_str(
            "- Update the graphics driver (Windows Update > Advanced options > Optional \
             updates, or the laptop maker's support page).\n\
             - In a virtual machine or over Remote Desktop, turn on 3D acceleration.\n",
        );
    } else if cfg!(target_os = "linux") {
        s.push_str(
            "- Install a Vulkan driver (for example `mesa-vulkan-drivers`; Mesa's lavapipe \
             works without a graphics card).\n\
             - Check that WAYLAND_DISPLAY or DISPLAY is set.\n",
        );
    } else {
        s.push_str("- Restart the Mac, then open Rigel again.\n");
    }
    s.push_str("- The command-line tool `rigel` works without graphics.\n\n");
    s.push_str(&format!("Details: {detail}\n"));
    if let Some(d) = log_dir {
        s.push_str(&format!("Log: {}\n", d.display()));
    }
    s.push_str("\nPlease report it: https://github.com/manish59/rigel/issues");
    s
}

/// Tell the user the window could not open: stderr, the app log and, on Windows and
/// macOS, a native dialog.
pub fn show(detail: &str, log_dir: Option<&std::path::Path>) {
    let msg = text(detail, log_dir);
    eprintln!("{msg}");
    rigel_diag::log::error(&format!("cannot open window: {detail}"));
    native_dialog(&msg);
}

/// Panics before the first window opens that look like graphics failures get the same
/// message (some drivers fail by panicking inside the renderer, not with an error).
pub fn install_hook(log_dir: std::path::PathBuf) {
    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        prev(info);
        if WINDOW_OPENED.load(Ordering::SeqCst) {
            return;
        }
        let msg = info
            .payload()
            .downcast_ref::<&str>()
            .map(|s| s.to_string())
            .or_else(|| info.payload().downcast_ref::<String>().cloned())
            .unwrap_or_default();
        if looks_like_graphics(&msg) {
            show(&msg, Some(&log_dir));
        }
    }));
}

#[cfg(windows)]
fn native_dialog(msg: &str) {
    use std::ffi::c_void;
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MessageBoxW(hwnd: *mut c_void, text: *const u16, caption: *const u16, t: u32) -> i32;
    }
    let wide = |s: &str| s.encode_utf16().chain(Some(0)).collect::<Vec<u16>>();
    let (text, caption) = (wide(msg), wide("Rigel"));
    const MB_OK_ICONERROR: u32 = 0x10;
    // SAFETY: both pointers are NUL-terminated UTF-16 buffers that outlive the call.
    unsafe {
        MessageBoxW(
            std::ptr::null_mut(),
            text.as_ptr(),
            caption.as_ptr(),
            MB_OK_ICONERROR,
        );
    }
}

#[cfg(target_os = "macos")]
fn native_dialog(msg: &str) {
    // osascript ships with macOS; the text goes in as an argument, never as script source.
    let _ = std::process::Command::new("osascript")
        .args([
            "-e",
            "on run argv",
            "-e",
            "display alert \"Rigel could not open its window\" message (item 1 of argv) as critical",
            "-e",
            "end run",
            msg,
        ])
        .status();
}

#[cfg(not(any(windows, target_os = "macos")))]
fn native_dialog(_msg: &str) {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn graphics_failures_are_recognised() {
        assert!(looks_like_graphics("Failed to create Vulkan instance"));
        assert!(looks_like_graphics("DXGI_ERROR_UNSUPPORTED"));
        assert!(looks_like_graphics("no suitable GPU adapter"));
        assert!(!looks_like_graphics("index out of bounds"));
    }

    #[test]
    fn the_message_names_next_steps_and_the_detail() {
        let t = text("no adapter", Some(std::path::Path::new("/tmp/log")));
        assert!(t.contains("graphics driver"));
        assert!(t.contains("`rigel` works without graphics"));
        assert!(t.contains("Details: no adapter"));
        assert!(t.contains("Log: /tmp/log"));
    }
}

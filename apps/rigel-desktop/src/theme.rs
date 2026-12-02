//! Design tokens: colors, spacing, radii and type scale, in light and dark.
//!
//! Identity: a calm deep-navy night sky with one accent, "starlight" (a cool
//! aqua), echoing a navigation star. Method and status colors are functional
//! and desaturated so the accent stays the only decorative hue.
//!
//! All text colors meet WCAG AA (4.5:1) against the surfaces they sit on;
//! `tests::contrast_aa` enforces it.

use std::sync::atomic::{AtomicU32, Ordering};

use gpui::{App, Global, Hsla, rgb};

/// The color set of one appearance.
#[derive(Debug, Clone, Copy)]
pub struct Palette {
    /// Window background (editor surface).
    pub bg: u32,
    /// Sidebar, tab strip and status bar.
    pub chrome: u32,
    /// Cards and input wells.
    pub panel: u32,
    /// Hover and selected rows.
    pub raised: u32,
    /// Hairlines.
    pub border: u32,
    /// Primary text.
    pub text: u32,
    /// Secondary text.
    pub muted: u32,
    /// Tertiary text (labels, line numbers); still AA on `panel`.
    pub faint: u32,
    /// The one accent.
    pub accent: u32,
    /// Accent hover.
    pub accent_hi: u32,
    /// Text on an accent surface.
    pub on_accent: u32,
    /// Success.
    pub ok: u32,
    /// Warning.
    pub warn: u32,
    /// Error.
    pub err: u32,
    /// Informational blue.
    pub info: u32,
    /// Purple used for literals and PATCH.
    pub violet: u32,
    /// Text selection fill (used with alpha).
    pub selection: u32,
    /// JSON key color.
    pub tok_key: u32,
    /// JSON string color.
    pub tok_str: u32,
    /// JSON number color.
    pub tok_num: u32,
    /// JSON literal color.
    pub tok_lit: u32,
    /// JSON punctuation color.
    pub tok_punct: u32,
}

impl Palette {
    /// Deep-navy dark palette.
    pub const fn dark() -> Self {
        Self {
            bg: 0x0a0f1e,
            chrome: 0x0d1428,
            panel: 0x111a32,
            raised: 0x1a2646,
            border: 0x3a4a78,
            text: 0xe8edf8,
            muted: 0xa3b0cf,
            faint: 0x8593b8,
            accent: 0x5fd3e6,
            accent_hi: 0x8ae4f2,
            on_accent: 0x06121f,
            ok: 0x4fd69c,
            warn: 0xf2bb54,
            err: 0xff7b7e,
            info: 0x7aaeff,
            violet: 0xc4a0ff,
            selection: 0x3a62d0,
            tok_key: 0x86b6ff,
            tok_str: 0xa9dc86,
            tok_num: 0xf4a972,
            tok_lit: 0xc9a0f5,
            tok_punct: 0x8e9bbd,
        }
    }

    /// Light palette (cool paper).
    pub const fn light() -> Self {
        Self {
            bg: 0xffffff,
            chrome: 0xf4f6fa,
            panel: 0xffffff,
            raised: 0xe9edf4,
            border: 0xc8d0de,
            text: 0x111827,
            muted: 0x465169,
            faint: 0x566178,
            accent: 0x0a6f87,
            accent_hi: 0x0c8aa8,
            on_accent: 0xffffff,
            ok: 0x0b7a4f,
            warn: 0x8a5a00,
            err: 0xb3262d,
            info: 0x1b5bd1,
            violet: 0x6a36c8,
            selection: 0x9db8f5,
            tok_key: 0x1b4fb8,
            tok_str: 0x2a7020,
            tok_num: 0xa14d0a,
            tok_lit: 0x7b3ac4,
            tok_punct: 0x5a6788,
        }
    }

    /// Convert a `0xRRGGBB` token to a gpui color.
    pub fn c(&self, x: u32) -> Hsla {
        rgb(x).into()
    }

    /// HTTP method color (functional, AA on `bg`/`panel`).
    pub fn method(&self, m: &str) -> u32 {
        match m {
            "GET" => self.ok,
            "POST" => self.warn,
            "PUT" => self.info,
            "PATCH" => self.violet,
            "DELETE" => self.err,
            _ => self.muted,
        }
    }

    /// Status-code color.
    pub fn status(&self, code: u16) -> u32 {
        match code {
            200..=299 => self.ok,
            300..=399 => self.info,
            400..=499 => self.warn,
            _ => self.err,
        }
    }
}

/// Global holding the active palette.
pub struct Tokens(pub Palette);

impl Global for Tokens {}

/// Active palette accessor, available on `App` (and `Context` through deref).
pub fn pal(cx: &App) -> Palette {
    cx.try_global::<Tokens>()
        .map(|t| t.0)
        .unwrap_or(Palette::dark())
}

/// Install the palette matching the system appearance.
pub fn set_dark(cx: &mut App, dark: bool) {
    cx.set_global(Tokens(if dark {
        Palette::dark()
    } else {
        Palette::light()
    }));
    sync_component_theme(cx, dark);
}

/// Push our tokens into gpui-component's theme so its inputs match.
fn sync_component_theme(cx: &mut App, dark: bool) {
    use gpui_component::{Theme, ThemeMode};
    let p = pal(cx);
    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    let t = Theme::global_mut(cx);
    t.colors.foreground = p.c(p.text);
    t.colors.muted_foreground = p.c(p.muted);
    t.colors.caret = p.c(p.accent);
    t.colors.selection = p.c(p.selection).opacity(0.45);
    t.colors.background = p.c(p.panel);
    t.colors.border = p.c(p.border);
    t.colors.input = p.c(p.border);
    t.colors.scrollbar_thumb = p.c(p.faint).opacity(0.5);
    t.colors.scrollbar_thumb_hover = p.c(p.muted).opacity(0.7);
    t.colors.scrollbar = Hsla::transparent_black();
}

// ---- spacing, radii, typography ------------------------------------------

/// Corner radii (px, before UI scale).
pub mod radius {
    /// Chips and badges.
    pub const S: f32 = 5.0;
    /// Buttons and rows.
    pub const M: f32 = 7.0;
    /// Cards and popovers.
    pub const L: f32 = 11.0;
}

/// Type scale (px, before UI scale).
pub mod font {
    /// Small labels.
    pub const XS: f32 = 10.5;
    /// Secondary UI text.
    pub const S: f32 = 12.0;
    /// Body UI text.
    pub const M: f32 = 13.0;
    /// Headings.
    pub const L: f32 = 15.0;
    /// Monospace family.
    #[cfg(target_os = "macos")]
    pub const MONO: &str = "Menlo";
    /// Monospace family.
    #[cfg(target_os = "windows")]
    pub const MONO: &str = "Consolas";
    /// Monospace family.
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    pub const MONO: &str = "DejaVu Sans Mono";
}

static UI_SCALE: AtomicU32 = AtomicU32::new(0x3f80_0000); // 1.0f32
static EDITOR_PX: AtomicU32 = AtomicU32::new(0x4150_0000); // 13.0f32

/// Current UI scale factor.
pub fn ui_scale() -> f32 {
    f32::from_bits(UI_SCALE.load(Ordering::Relaxed))
}

/// Set the UI scale factor.
pub fn set_ui_scale(v: f32) {
    UI_SCALE.store(v.to_bits(), Ordering::Relaxed);
}

/// Current editor and viewer font size in px (before UI scale).
pub fn editor_px() -> f32 {
    f32::from_bits(EDITOR_PX.load(Ordering::Relaxed))
}

/// Set the editor and viewer font size.
pub fn set_editor_px(v: f32) {
    EDITOR_PX.store(v.to_bits(), Ordering::Relaxed);
}

/// A UI-scaled pixel length.
pub fn s(v: f32) -> gpui::Pixels {
    gpui::px(v * ui_scale())
}

#[cfg(test)]
/// Relative luminance of a `0xRRGGBB` color (WCAG 2.x).
pub fn luminance(c: u32) -> f64 {
    let ch = |v: u32| {
        let x = f64::from(v & 0xff) / 255.0;
        if x <= 0.03928 {
            x / 12.92
        } else {
            ((x + 0.055) / 1.055).powf(2.4)
        }
    };
    0.2126 * ch(c >> 16) + 0.7152 * ch(c >> 8) + 0.0722 * ch(c)
}

#[cfg(test)]
/// WCAG contrast ratio between two colors.
pub fn contrast(a: u32, b: u32) -> f64 {
    let (la, lb) = (luminance(a), luminance(b));
    let (hi, lo) = if la > lb { (la, lb) } else { (lb, la) };
    (hi + 0.05) / (lo + 0.05)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn contrast_aa() {
        for p in [Palette::dark(), Palette::light()] {
            for surface in [p.bg, p.chrome, p.panel, p.raised] {
                for (name, fg) in [("text", p.text), ("muted", p.muted), ("faint", p.faint)] {
                    let r = contrast(fg, surface);
                    assert!(r >= 4.5, "{name} {fg:06x} on {surface:06x} = {r:.2}");
                }
            }
            for fg in [
                p.ok, p.warn, p.err, p.info, p.violet, p.tok_key, p.tok_str, p.tok_num, p.tok_lit,
            ] {
                for surface in [p.bg, p.panel] {
                    let r = contrast(fg, surface);
                    assert!(r >= 4.5, "{fg:06x} on {surface:06x} = {r:.2}");
                }
            }
            assert!(contrast(p.on_accent, p.accent) >= 4.5);
            assert!(contrast(p.accent, p.bg) >= 4.5);
            assert!(contrast(p.tok_punct, p.panel) >= 4.5);
            // Card borders must stay visible against the panel and background.
            assert!(contrast(p.border, p.panel) >= 1.4, "border on panel");
            assert!(contrast(p.border, p.bg) >= 1.4, "border on bg");
        }
    }

    #[test]
    fn luminance_extremes() {
        assert!((contrast(0xffffff, 0x000000) - 21.0).abs() < 0.01);
    }
}

//! "About Rigel": the running version, channel, build commit and OS, with links
//! to this version's release notes, the repository and the license. Testers use
//! it to say exactly which build they run; the version matches the GitHub tag.

use gpui::prelude::*;
use gpui::{AnyElement, ClipboardItem, Context, FontWeight, IntoElement, SharedString, div};
use rigel_update::Version;

use crate::app::AppView;
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{BtnKind, BtnSize, button, icon, kbd};

/// The project's repository.
pub const REPO_URL: &str = "https://github.com/manish59/rigel";

/// The license text in the repository.
pub const LICENSE_URL: &str = "https://github.com/manish59/rigel/blob/main/LICENSE";

/// The GitHub release page of `v` (tag `v<version>`).
pub fn release_notes_url(v: &Version) -> String {
    format!("{REPO_URL}/releases/tag/v{v}")
}

/// The short version label shown in the status bar (`v0.9.0-beta.1`).
pub fn version_label(v: &Version) -> String {
    format!("v{v}")
}

/// The pre-release kind as a pill label (`Beta` for `0.9.0-beta.1`), none for a release.
pub fn pre_label(version: &str) -> Option<String> {
    let pre = version.split('+').next()?.split_once('-')?.1;
    let first = pre.split('.').next().filter(|s| !s.is_empty())?;
    Some(match first.to_ascii_lowercase().as_str() {
        "rc" => "RC".to_owned(),
        _ => {
            let mut c = first.chars();
            match c.next() {
                Some(h) => h.to_uppercase().chain(c).collect(),
                None => return None,
            }
        }
    })
}

/// The first 10 characters of a commit hash (all of it when shorter).
pub fn short_commit(commit: &str) -> &str {
    commit.get(..10).unwrap_or(commit)
}

/// One line that identifies this build: `Rigel <version> (<commit>) <os>/<arch>`.
pub fn build_line(version: &str, commit: &str, os: &str, arch: &str) -> String {
    format!("Rigel {version} ({}) {os}/{arch}", short_commit(commit))
}

/// What the dialog shows, gathered once when it opens.
#[derive(Debug, Clone)]
pub struct AboutInfo {
    /// The running version (`0.9.0-beta.1`).
    pub version: String,
    /// The build commit (short).
    pub commit: String,
    /// The update channel this copy follows (`Beta`, `Stable`).
    pub channel: String,
    /// The OS with its version (`macOS 15.2`).
    pub os: String,
    /// The CPU architecture (`aarch64`).
    pub arch: String,
    /// The release page of this version.
    pub release_url: String,
}

impl AboutInfo {
    /// The running build, following `channel`.
    pub fn current(channel: rigel_update::Channel) -> Self {
        let v = Version::current();
        let ch = channel.as_str();
        let mut chars = ch.chars();
        let channel = chars
            .next()
            .map(|h| h.to_uppercase().chain(chars).collect())
            .unwrap_or_default();
        Self {
            version: v.to_string(),
            commit: short_commit(rigel_diag::COMMIT).to_owned(),
            channel,
            os: rigel_diag::os_name(),
            arch: std::env::consts::ARCH.to_owned(),
            release_url: release_notes_url(&v),
        }
    }

    /// The line "Copy" puts on the clipboard.
    pub fn copy_line(&self) -> String {
        build_line(
            &self.version,
            &self.commit,
            std::env::consts::OS,
            &self.arch,
        )
    }
}

/// The open dialog.
pub struct AboutState {
    /// What it shows.
    pub info: AboutInfo,
    /// "Copy" was clicked (the button says "Copied").
    pub copied: bool,
    /// The last link a button opened (tests read it; the browser is never opened in tests).
    pub last_url: Option<String>,
}

/// Open `url` in the browser (never in tests).
fn open_link(url: &str, cx: &mut gpui::App) {
    if !cfg!(test) {
        cx.open_url(url);
    }
}

impl AppView {
    /// Open the About dialog (closes the palette).
    pub fn open_about(&mut self, cx: &mut Context<Self>) {
        self.palette = None;
        let channel = self.updater.read(cx).eff.channel;
        self.about = Some(AboutState {
            info: AboutInfo::current(channel),
            copied: false,
            last_url: None,
        });
        cx.notify();
    }

    /// Close the About dialog; false when it was not open.
    pub fn close_about(&mut self, cx: &mut Context<Self>) -> bool {
        let was = self.about.take().is_some();
        if was {
            cx.notify();
        }
        was
    }

    fn about_link(&mut self, url: String, cx: &mut Context<Self>) {
        open_link(&url, cx);
        if let Some(a) = &mut self.about {
            a.last_url = Some(url);
        }
        cx.notify();
    }

    /// The muted, clickable version label of the status bar.
    pub fn render_version_label(&self, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let v = Version::current();
        let tip = format!(
            "Rigel {v} ({}). About Rigel",
            short_commit(rigel_diag::COMMIT)
        );
        div()
            .id("status-version")
            .debug_selector(|| "status-version".into())
            .flex_shrink()
            .min_w_0()
            .overflow_hidden()
            .truncate()
            .px(s(4.))
            .rounded(s(radius::S))
            .text_color(p.c(p.faint))
            .cursor_pointer()
            .hover(move |h| h.text_color(p.c(p.text)).bg(p.c(p.raised)))
            .tooltip(crate::ui::tip(tip))
            .on_click(cx.listener(|this, _, _, cx| this.open_about(cx)))
            .child(version_label(&v))
            .into_any_element()
    }

    /// The About dialog overlay, when open.
    pub fn render_about(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let p = pal(cx);
        let a = self.about.as_ref()?;
        let info = a.info.clone();
        let copied = a.copied;
        let pre = pre_label(&info.version);

        let header = div()
            .flex()
            .items_center()
            .gap(s(14.))
            .child(
                div()
                    .flex_none()
                    .size(s(52.))
                    .rounded(s(13.))
                    .bg(p.c(p.accent))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(icon("star", 28.0, p.c(p.on_accent))),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_w_0()
                    .gap(s(2.))
                    .child(
                        div()
                            .text_size(s(22.))
                            .font_weight(FontWeight::BOLD)
                            .text_color(p.c(p.text))
                            .child("Rigel"),
                    )
                    .child(
                        div()
                            .text_size(s(font::M))
                            .text_color(p.c(p.muted))
                            .child("Fast, open-source end-to-end API testing."),
                    ),
            );

        let version_row = div()
            .id("about-version")
            .debug_selector(|| "about-version".into())
            .flex()
            .items_center()
            .gap(s(8.))
            .child(
                div()
                    .text_size(s(font::L))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(p.c(p.text))
                    .child(SharedString::from(format!("Version {}", info.version))),
            )
            .children(pre.map(|l| crate::ui::badge(l, p.c(p.warn))));

        let copy_line = info.copy_line();
        let facts = div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .p(s(12.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.hairline))
            .bg(p.c(p.bg))
            .child(fact("Channel", info.channel.clone(), p))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(fact_label("Build", p))
                    .child(
                        div()
                            .id("about-commit")
                            .debug_selector(|| "about-commit".into())
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .font_family(font::MONO)
                            .text_size(s(font::S))
                            .text_color(p.c(p.text))
                            .child(SharedString::from(info.commit.clone())),
                    )
                    .child(
                        button(
                            "about-copy",
                            if copied { "Copied" } else { "Copy" },
                            Some(if copied { "check" } else { "copy" }),
                            BtnKind::Ghost,
                            BtnSize::Sm,
                            false,
                            p,
                        )
                        .tooltip(crate::ui::tip(copy_line.clone()))
                        .debug_selector(|| "about-copy".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy_line.clone()));
                            if let Some(a) = &mut this.about {
                                a.copied = true;
                            }
                            cx.notify();
                        })),
                    ),
            )
            .child(fact("System", format!("{} · {}", info.os, info.arch), p));

        let release = info.release_url.clone();
        // Two rows of equal-width buttons: links out, then help.
        let row = || div().flex().gap(s(8.));
        let row1 = row()
            .child(
                button(
                    "about-release-notes",
                    "Release notes",
                    Some("file-text"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .tooltip(crate::ui::tip(release.clone()))
                .flex_1()
                .debug_selector(|| "about-release-notes".into())
                .on_click(cx.listener(move |this, _, _, cx| this.about_link(release.clone(), cx))),
            )
            .child(
                button(
                    "about-github",
                    "GitHub",
                    Some("external-link"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .tooltip(crate::ui::tip(REPO_URL))
                .flex_1()
                .debug_selector(|| "about-github".into())
                .on_click(cx.listener(|this, _, _, cx| this.about_link(REPO_URL.to_owned(), cx))),
            );
        let row2 = row()
            .child(
                button(
                    "about-report",
                    "Report a problem…",
                    Some("bug"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .flex_1()
                .debug_selector(|| "about-report".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_about(cx);
                    this.open_report(rigel_diag::issue::Kind::Bug, false, window, cx);
                })),
            )
            .child(
                button(
                    "about-updates",
                    "Check for updates…",
                    Some("refresh-cw"),
                    BtnKind::Secondary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .flex_1()
                .debug_selector(|| "about-updates".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_about(cx);
                    this.open_app_settings_updates(window, cx);
                })),
            );
        let links = div().flex().flex_col().gap(s(8.)).child(row1).child(row2);

        let footer = div()
            .flex()
            .items_center()
            .gap(s(8.))
            .pt(s(4.))
            .child(
                div()
                    .flex()
                    .flex_1()
                    .min_w_0()
                    .items_center()
                    .gap(s(4.))
                    .text_size(s(font::XS + 0.5))
                    .text_color(p.c(p.faint))
                    .child("© Rigel contributors ·")
                    .child(
                        div()
                            .id("about-license")
                            .debug_selector(|| "about-license".into())
                            .cursor_pointer()
                            .text_color(p.c(p.accent))
                            .hover(|h| h.underline())
                            .tooltip(crate::ui::tip(LICENSE_URL))
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.about_link(LICENSE_URL.to_owned(), cx)
                            }))
                            .child("License (Apache-2.0)"),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .text_size(s(font::XS))
                    .text_color(p.c(p.faint))
                    .child(kbd("Esc", p)),
            )
            .child(
                button(
                    "about-close",
                    "Close",
                    None,
                    BtnKind::Primary,
                    BtnSize::Md,
                    false,
                    p,
                )
                .debug_selector(|| "about-close".into())
                .on_click(cx.listener(|this, _, window, cx| {
                    this.close_about(cx);
                    window.focus(&this.focus);
                })),
            );

        Some(
            gpui::deferred(
                div()
                    .id("about-overlay")
                    .absolute()
                    .inset_0()
                    .flex()
                    .items_center()
                    .justify_center()
                    .p(s(16.))
                    .bg(gpui::black().opacity(0.35))
                    .occlude()
                    .child(
                        div()
                            .id("about-dialog")
                            .flex()
                            .flex_col()
                            .gap(s(14.))
                            .w(s(460.))
                            .max_w_full()
                            .max_h_full()
                            .overflow_y_scroll()
                            .p(s(20.))
                            .rounded(s(radius::L))
                            .bg(p.c(p.panel))
                            .border_1()
                            .border_color(p.c(p.border))
                            .shadow_lg()
                            .text_color(p.c(p.text))
                            .child(header)
                            .child(version_row)
                            .child(facts)
                            .child(links)
                            .child(div().h(gpui::px(1.)).bg(p.c(p.hairline)))
                            .child(footer),
                    ),
            )
            .with_priority(80)
            .into_any_element(),
        )
    }

    /// Demo/screenshot runs only: `RIGEL_DEMO_ABOUT=1` opens the dialog once.
    pub(crate) fn demo_about(&mut self, cx: &mut Context<Self>) {
        use std::sync::atomic::{AtomicBool, Ordering};
        static DONE: AtomicBool = AtomicBool::new(false);
        if !self.ephemeral || std::env::var_os("RIGEL_DEMO_ABOUT").is_none() {
            return;
        }
        if !DONE.swap(true, Ordering::Relaxed) {
            self.open_about(cx);
        }
    }
}

/// The muted, clickable "Version …" line under the welcome-screen tagline.
pub fn welcome_version(p: Palette, cx: &mut Context<AppView>) -> gpui::Div {
    // The wrapper keeps the click target as wide as the text, not the column.
    div().mt(s(2.)).flex().child(
        div()
            .id("welcome-version")
            .debug_selector(|| "welcome-version".into())
            .text_size(s(font::S))
            .text_color(p.c(p.faint))
            .cursor_pointer()
            .hover(move |h| h.text_color(p.c(p.accent)).underline())
            .tooltip(crate::ui::tip("About Rigel"))
            .on_click(cx.listener(|this, _, _, cx| this.open_about(cx)))
            .child(SharedString::from(format!(
                "Version {}",
                Version::current()
            ))),
    )
}

fn fact_label(label: &'static str, p: Palette) -> impl IntoElement {
    div()
        .flex_none()
        .w(s(64.))
        .text_size(s(font::S))
        .text_color(p.c(p.faint))
        .child(label)
}

fn fact(label: &'static str, value: String, p: Palette) -> impl IntoElement {
    div()
        .flex()
        .items_center()
        .gap(s(8.))
        .min_h(s(24.))
        .child(fact_label(label, p))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_size(s(font::S))
                .text_color(p.c(p.text))
                .child(SharedString::from(value)),
        )
}

#[cfg(test)]
mod tests;

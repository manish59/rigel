//! Settings > Updates: version and build, update status and actions, channel and
//! automation preferences, the managed-by-organization banner and package-manager help.

use gpui::prelude::*;
use std::time::Duration;

use gpui::{
    Animation, AnimationExt as _, AnyElement, ClipboardItem, Context, FontWeight, SharedString,
    div, relative,
};
use rigel_update::download::Stage;
use rigel_update::install::InstallKind;
use rigel_update::{Channel, platform};

use super::AppSettingsView;
use crate::theme::{Palette, font, radius, s};
use crate::ui::{
    BtnKind, BtnSize, button, icon, settings_card, settings_group, settings_row, switch,
};
use crate::updater::{Phase, Retry, Updater, ago, date, size};

/// A "Managed" chip shown in place of a locked control.
fn managed_chip(id: &'static str, value: &str, p: Palette) -> AnyElement {
    crate::qa::idiv(id)
        .flex()
        .items_center()
        .gap(s(6.))
        .h(s(26.))
        .px(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.raised))
        .border_1()
        .border_color(p.c(p.hairline))
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .tooltip(crate::ui::tip("Set by your organization"))
        .child(icon("lock", 12.0, p.c(p.faint)))
        .child(value.to_owned())
        .into_any_element()
}

/// A round icon badge used at the left of the status card.
fn status_icon(name: &str, color: gpui::Hsla) -> AnyElement {
    div()
        .flex()
        .flex_none()
        .items_center()
        .justify_center()
        .size(s(36.))
        .rounded_full()
        .bg(color.opacity(0.14))
        .child(icon(name, 18.0, color))
        .into_any_element()
}

fn title(text: impl Into<SharedString>, p: Palette) -> AnyElement {
    div()
        .text_size(s(font::M + 1.0))
        .font_weight(FontWeight::SEMIBOLD)
        .text_color(p.c(p.text))
        .child(text.into())
        .into_any_element()
}

fn sub(text: impl Into<SharedString>, p: Palette) -> AnyElement {
    div()
        .text_size(s(font::S))
        .text_color(p.c(p.muted))
        .child(text.into())
        .into_any_element()
}

/// A slim progress bar.
fn progress_bar(frac: f32, p: Palette) -> AnyElement {
    div()
        .w_full()
        .h(s(6.))
        .rounded(s(3.))
        .bg(p.c(p.raised))
        .child(
            div()
                .h_full()
                .w(relative(frac.clamp(0.0, 1.0)))
                .rounded(s(3.))
                .bg(p.c(p.accent)),
        )
        .into_any_element()
}

/// A bar with a sliding segment, for steps that report no percentage.
fn busy_bar(p: Palette) -> AnyElement {
    div()
        .w_full()
        .h(s(6.))
        .rounded(s(3.))
        .bg(p.c(p.raised))
        .overflow_hidden()
        .child(
            div()
                .relative()
                .h_full()
                .w(relative(0.3))
                .rounded(s(3.))
                .bg(p.c(p.accent))
                .with_animation(
                    "upd-busy",
                    Animation::new(Duration::from_millis(1200)).repeat(),
                    |bar, t| bar.left(relative(t * 1.3 - 0.3)),
                ),
        )
        .into_any_element()
}

/// `macOS · Apple silicon`, `Linux · x86_64`, ...
fn build_label() -> String {
    let os = match platform::os() {
        "macos" => "macOS",
        "windows" => "Windows",
        _ => "Linux",
    };
    let arch = match (platform::os(), platform::arch()) {
        ("macos", "aarch64") => "Apple silicon",
        ("macos", _) => "Intel",
        (_, a) => a,
    };
    let profile = if cfg!(debug_assertions) {
        " · debug"
    } else {
        ""
    };
    format!("{os} · {arch}{profile}")
}

impl AppSettingsView {
    fn updater_read<'a>(&self, cx: &'a Context<Self>) -> &'a Updater {
        self.updater.read(cx)
    }

    fn with_updater(
        &self,
        cx: &mut Context<Self>,
        f: impl FnOnce(&mut Updater, &mut Context<Updater>),
    ) {
        self.updater.update(cx, f);
    }

    /// The managed-by-organization banner.
    fn managed_banner(&self, u: &Updater, p: Palette) -> Option<AnyElement> {
        if !u.eff.managed {
            return None;
        }
        let tone = if u.eff.enabled { p.info } else { p.warn };
        Some(
            div()
                .flex()
                .gap(s(12.))
                .p(s(14.))
                .rounded(s(radius::L))
                .border_1()
                .border_color(p.c(tone).opacity(0.45))
                .bg(p.c(tone).opacity(0.08))
                .child(div().pt(s(1.)).child(icon("building-2", 18.0, p.c(tone))))
                .child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(3.))
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(s(font::M))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.c(p.text))
                                .child("Managed by your organization"),
                        )
                        .child(sub(
                            u.eff
                                .notice
                                .clone()
                                .unwrap_or_else(|| "Some settings are managed.".into()),
                            p,
                        ))
                        .children(u.eff.sources.first().map(|src| {
                            div()
                                .pt(s(2.))
                                .font_family(font::MONO)
                                .text_size(s(font::XS + 0.5))
                                .text_color(p.c(p.faint))
                                .child(format!("Policy: {src}"))
                        })),
                )
                .into_any_element(),
        )
    }

    /// The status card: what is happening and the one main action.
    fn status_card(&self, u: &Updater, p: Palette, cx: &mut Context<Self>) -> AnyElement {
        let last = u
            .user
            .last_checked
            .map(|t| format!("Last checked {}", ago(t)))
            .unwrap_or_else(|| "Not checked yet".into());
        let check_btn = |label: &str, loading: bool, cx: &mut Context<Self>| {
            button(
                "upd-check",
                label,
                Some("refresh-cw"),
                BtnKind::Secondary,
                BtnSize::Lg,
                loading,
                p,
            )
            .when(!u.eff.enabled, |b| b.opacity(0.5).cursor_default())
            .on_click(cx.listener(|this, _, _, cx| this.with_updater(cx, |u, cx| u.check_now(cx))))
            .into_any_element()
        };
        // (icon, color, title, subtitle, action, extra body)
        let (ic, col, head, line, action, body): (
            &str,
            gpui::Hsla,
            String,
            String,
            Option<AnyElement>,
            Option<AnyElement>,
        ) = if let Some(cmd) = u.pm_command() {
            let (head, line) = match &u.phase {
                Phase::Available(r) => (
                    format!("Rigel {} is available", r.version),
                    format!(
                        "{}. Update it there so it stays in sync.",
                        u.install.label()
                    ),
                ),
                _ => (
                    u.install.label(),
                    "Rigel does not replace files a package manager owns. Update it there:"
                        .to_owned(),
                ),
            };
            let copy_cmd = cmd.clone();
            let block = div()
                .flex()
                .items_center()
                .gap(s(10.))
                .mt(s(12.))
                .pl(s(12.))
                .pr(s(6.))
                .h(s(40.))
                .rounded(s(radius::M))
                .bg(p.c(p.bg))
                .border_1()
                .border_color(p.c(p.border))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .font_family(font::MONO)
                        .text_size(s(font::S + 0.5))
                        .text_color(p.c(p.text))
                        .child(cmd),
                )
                .child(
                    button(
                        "upd-copy",
                        "Copy",
                        Some("copy"),
                        BtnKind::Secondary,
                        BtnSize::Md,
                        false,
                        p,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy_cmd.clone()));
                        this.copied = true;
                        cx.notify();
                    })),
                )
                .into_any_element();
            let note = self.copied.then(|| sub("Copied to the clipboard.", p));
            (
                "package",
                p.c(p.info),
                head,
                line,
                Some(check_btn(
                    "Check now",
                    matches!(u.phase, Phase::Checking),
                    cx,
                )),
                Some(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(6.))
                        .child(block)
                        .children(note)
                        .into_any_element(),
                ),
            )
        } else if !u.eff.enabled {
            (
                "lock",
                p.c(p.faint),
                "Updates are turned off".into(),
                "Your organization manages Rigel versions on this device.".into(),
                None,
                None,
            )
        } else {
            match &u.phase {
                Phase::Idle | Phase::UpToDate { .. } => {
                    let note = match &u.phase {
                        Phase::UpToDate { note: Some(n), .. } => Some(n.clone()),
                        _ => None,
                    };
                    let dev = matches!(u.install, InstallKind::Development);
                    let head = if matches!(u.phase, Phase::Idle) {
                        "Check for updates".to_owned()
                    } else {
                        "Rigel is up to date".to_owned()
                    };
                    let mut line = last.clone();
                    if let Phase::UpToDate {
                        latest: Some(l), ..
                    } = &u.phase
                    {
                        line = format!("Latest {} release: {l} · {line}", u.eff.channel);
                    }
                    // A pin is already explained by the managed banner.
                    if let Some(n) = note.filter(|_| u.eff.pin.is_none()) {
                        line = format!("{line} · {n}");
                    }
                    if dev {
                        line = format!(
                            "{line} · Development build: updates are shown but not installed"
                        );
                    }
                    (
                        if matches!(u.phase, Phase::Idle) {
                            "refresh-cw"
                        } else {
                            "circle-check"
                        },
                        if matches!(u.phase, Phase::Idle) {
                            p.c(p.muted)
                        } else {
                            p.c(p.ok)
                        },
                        head,
                        line,
                        Some(check_btn("Check now", false, cx)),
                        None,
                    )
                }
                Phase::Checking => (
                    "loader-circle",
                    p.c(p.accent),
                    "Checking for updates…".into(),
                    format!("Verifying the signed {} manifest", u.eff.channel),
                    Some(check_btn("Checking…", true, cx)),
                    None,
                ),
                Phase::Available(r) => {
                    let can = u.install.can_self_update();
                    let mut line =
                        format!("Released {} · {}", date(&r.pub_date), size(r.asset.size));
                    if r.required {
                        line.push_str(" · Required: this version is no longer supported");
                    }
                    if r.downgrade {
                        line.push_str(" · Pinned by your organization");
                    }
                    if !can {
                        line.push_str(" · This development build does not install updates");
                    }
                    let action = if can {
                        button(
                            "upd-download",
                            "Download and install",
                            Some("download"),
                            BtnKind::Primary,
                            BtnSize::Lg,
                            false,
                            p,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.with_updater(cx, |u, cx| u.download(cx))
                        }))
                        .into_any_element()
                    } else {
                        check_btn("Check now", false, cx)
                    };
                    (
                        "download",
                        p.c(p.accent),
                        format!("Rigel {} is available", r.version),
                        line,
                        Some(action),
                        None,
                    )
                }
                Phase::Downloading { release, progress }
                    if progress.stage() != Stage::Downloading =>
                {
                    let (head, line) = if progress.stage() == Stage::Verifying {
                        (
                            format!("Verifying Rigel {}…", release.version),
                            "Download complete. Checking it against the signed SHA-256.",
                        )
                    } else {
                        (
                            format!("Preparing Rigel {} for install…", release.version),
                            "Unpacking the update. This can take a minute; keep Rigel open.",
                        )
                    };
                    (
                        "loader-circle",
                        p.c(p.accent),
                        head,
                        line.into(),
                        None,
                        Some(div().mt(s(14.)).child(busy_bar(p)).into_any_element()),
                    )
                }
                Phase::Downloading { release, progress } => {
                    let frac = progress.fraction();
                    let done = progress.done.load(std::sync::atomic::Ordering::Relaxed);
                    let bar = div()
                        .flex()
                        .flex_col()
                        .gap(s(6.))
                        .mt(s(14.))
                        .child(progress_bar(frac, p))
                        .child(
                            div()
                                .flex()
                                .justify_between()
                                .text_size(s(font::XS + 0.5))
                                .text_color(p.c(p.muted))
                                .child(format!("{} of {}", size(done), size(release.asset.size)))
                                .child(format!("{:.0}%", frac * 100.0)),
                        )
                        .into_any_element();
                    (
                        "download",
                        p.c(p.accent),
                        format!("Downloading Rigel {}", release.version),
                        "The file is checked against the signed SHA-256 before anything is installed.".into(),
                        Some(
                            button("upd-cancel", "Cancel", None, BtnKind::Secondary, BtnSize::Lg, false, p)
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.with_updater(cx, |u, cx| u.cancel(cx))
                                }))
                                .into_any_element(),
                        ),
                        Some(bar),
                    )
                }
                Phase::Ready { release, staged } => {
                    let installer =
                        matches!(staged, rigel_update::apply::Staged::OpenInstaller { .. });
                    let line = match staged {
                        rigel_update::apply::Staged::OpenInstaller { reason, .. } => {
                            format!(
                                "Verified. Rigel cannot replace itself here ({reason}); open the installer to finish."
                            )
                        }
                        rigel_update::apply::Staged::Msi { .. } => {
                            "Verified and ready. Rigel closes and the Windows installer finishes the update; open Rigel again when it is done."
                                .into()
                        }
                        _ => {
                            "Verified and ready. Rigel restarts to finish; your tabs are restored."
                                .into()
                        }
                    };
                    (
                        "circle-check",
                        p.c(p.ok),
                        format!("Rigel {} is ready to install", release.version),
                        line,
                        Some(
                            button(
                                "upd-restart",
                                if installer {
                                    "Open installer"
                                } else {
                                    "Restart to update"
                                },
                                Some(if installer {
                                    "external-link"
                                } else {
                                    "refresh-cw"
                                }),
                                BtnKind::Primary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.with_updater(cx, |u, cx| u.restart(cx))
                            }))
                            .into_any_element(),
                        ),
                        None,
                    )
                }
                Phase::Error {
                    title: t,
                    message,
                    details,
                    retry,
                    ..
                } => {
                    let open = self.show_details;
                    let retry_label = match retry {
                        Retry::Check => "Retry",
                        Retry::Download => "Resume download",
                        Retry::Install => "Try again",
                    };
                    let actions = div()
                        .flex()
                        .gap(s(8.))
                        .child(
                            button(
                                "upd-details",
                                if open { "Hide details" } else { "Details" },
                                None,
                                BtnKind::Ghost,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_details = !this.show_details;
                                cx.notify();
                            })),
                        )
                        .child(
                            button(
                                "upd-retry",
                                retry_label,
                                Some("refresh-cw"),
                                BtnKind::Secondary,
                                BtnSize::Lg,
                                false,
                                p,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.show_details = false;
                                this.with_updater(cx, |u, cx| u.retry(cx))
                            })),
                        )
                        .into_any_element();
                    let body = open.then(|| {
                        div()
                            .mt(s(12.))
                            .p(s(12.))
                            .rounded(s(radius::M))
                            .bg(p.c(p.bg))
                            .border_1()
                            .border_color(p.c(p.border))
                            .font_family(font::MONO)
                            .text_size(s(font::XS + 1.0))
                            .line_height(s(17.))
                            .text_color(p.c(p.muted))
                            .child(details.clone())
                            .into_any_element()
                    });
                    (
                        "triangle-alert",
                        p.c(p.err),
                        t.clone(),
                        message.clone(),
                        Some(actions),
                        body,
                    )
                }
            }
        };
        let notes = match &u.phase {
            Phase::Available(r)
            | Phase::Downloading { release: r, .. }
            | Phase::Ready { release: r, .. }
                if !r.notes.trim().is_empty() =>
            {
                Some(self.release_notes(&r.notes, p))
            }
            _ => None,
        };
        settings_card(p)
            .child(
                div()
                    .flex()
                    .flex_col()
                    .p(s(16.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(s(14.))
                            .child(status_icon(ic, col))
                            .child(
                                div()
                                    .flex()
                                    .flex_col()
                                    .gap(s(2.))
                                    .flex_1()
                                    .min_w_0()
                                    .child(title(head, p))
                                    .child(sub(line, p)),
                            )
                            .children(action),
                    )
                    .children(body),
            )
            .children(notes)
            .into_any_element()
    }

    /// Release notes, rendered Markdown in a bounded, scrollable box.
    fn release_notes(&self, text: &str, p: Palette) -> AnyElement {
        use crate::panels::request::docs::markdown::{Block, parse};
        // Release-note headings sit inside a card: two levels smaller than in docs.
        let blocks: Vec<Block> = parse(text)
            .into_iter()
            .map(|b| match b {
                Block::Heading(l, s) => Block::Heading((l + 2).min(4), s),
                other => other,
            })
            .collect();
        div()
            .flex()
            .flex_col()
            .border_t_1()
            .border_color(p.c(p.hairline))
            .child(
                div()
                    .px(s(16.))
                    .pt(s(12.))
                    .child(crate::ui::label("Release notes", p)),
            )
            .child(
                crate::qa::idiv("upd-notes")
                    .max_h(s(240.))
                    .overflow_y_scroll()
                    .px(s(16.))
                    .py(s(10.))
                    .flex()
                    .flex_col()
                    .gap(s(8.))
                    .children(
                        blocks
                            .iter()
                            .enumerate()
                            .map(|(i, b)| crate::panels::request::docs::render_block(i, b, p)),
                    ),
            )
            .into_any_element()
    }

    /// The whole Updates section.
    pub(super) fn updates_section(&self, p: Palette, cx: &mut Context<Self>) -> gpui::Div {
        let u = self.updater_read(cx).clone_view();
        let eff = &u.eff;
        let ch_ix = Channel::ALL
            .iter()
            .position(|c| *c == eff.channel)
            .unwrap_or(0);
        let channel_ctl = if eff.locked.channel {
            managed_chip(
                "upd-ch-lock",
                if eff.channel == Channel::Beta {
                    "Beta"
                } else {
                    "Stable"
                },
                p,
            )
        } else {
            self.select("channel", ch_ix, p, cx)
        };
        let auto_ctl = if eff.locked.enabled || !eff.enabled {
            managed_chip(
                "upd-auto-lock",
                if eff.check_automatically { "On" } else { "Off" },
                p,
            )
        } else {
            switch("upd-auto", eff.check_automatically, p)
                .on_click(cx.listener(|this, _, _, cx| {
                    let on = !this.updater.read(cx).eff.check_automatically;
                    this.with_updater(cx, |u, cx| u.set_check_automatically(on, cx));
                }))
                .into_any_element()
        };
        let dl_ctl = if eff.locked.auto_download {
            managed_chip(
                "upd-dl-lock",
                if eff.auto_download { "On" } else { "Off" },
                p,
            )
        } else {
            switch("upd-dl", eff.auto_download, p)
                .on_click(cx.listener(|this, _, _, cx| {
                    let on = !this.updater.read(cx).eff.auto_download;
                    this.with_updater(cx, |u, cx| u.set_auto_download(on, cx));
                }))
                .into_any_element()
        };
        let mut prefs = settings_card(p)
            .child(settings_row(
                "Channel",
                Some("Stable gets tested releases. Beta gets new features first."),
                true,
                channel_ctl,
                p,
            ))
            .child(settings_row(
                "Check automatically",
                Some("30 seconds after launch, then once a day. Never blocks startup."),
                false,
                auto_ctl,
                p,
            ))
            .child(settings_row(
                "Download automatically",
                Some("Fetch and verify updates in the background; install on restart."),
                false,
                dl_ctl,
                p,
            ));
        if let Some(pin) = &eff.pin {
            prefs = prefs.child(settings_row(
                "Pinned version",
                Some("Rigel installs this version and does not move past it."),
                false,
                managed_chip("upd-pin", &pin.to_string(), p),
                p,
            ));
        }
        let keys = rigel_update::keys::TrustedKeys::release();
        let source = eff
            .base_url
            .clone()
            .unwrap_or_else(|| "GitHub Releases".into());
        let info = |k: &str, v: String| -> AnyElement {
            div()
                .flex()
                .items_center()
                .gap(s(16.))
                .px(s(16.))
                .py(s(9.))
                .border_t_1()
                .border_color(p.c(p.hairline))
                .child(
                    div()
                        .w(s(150.))
                        .flex_none()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(k.to_owned()),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(s(font::S))
                        .text_color(p.c(p.text))
                        .child(v),
                )
                .into_any_element()
        };
        let about = settings_card(p)
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(12.))
                    .px(s(16.))
                    .py(s(14.))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .justify_center()
                            .size(s(36.))
                            .rounded(s(radius::M + 2.))
                            .bg(p.c(p.accent))
                            .child(icon("rocket", 18.0, p.c(p.on_accent))),
                    )
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(s(1.))
                            .child(title(format!("Rigel {}", u.current), p))
                            .child(sub("Fast, native, open-source API client · Apache-2.0", p)),
                    ),
            )
            .child(info("Build", build_label()))
            .child(info("Installed as", u.install.label()))
            .child(info("Update source", source))
            .child(info(
                "Signature",
                if keys.is_empty() {
                    "Not configured in this build".into()
                } else {
                    "Ed25519 release key, verified before every install".into()
                },
            ));
        div()
            .flex()
            .flex_col()
            .gap(s(28.))
            .child(
                settings_group("Updates", "Keep Rigel current with signed releases.", p).child(
                    div()
                        .flex()
                        .flex_col()
                        .gap(s(12.))
                        .children(self.managed_banner(&u, p))
                        .child(self.status_card(&u, p, cx)),
                ),
            )
            .child(
                settings_group("Preferences", "When and from where Rigel updates.", p).child(prefs),
            )
            .child(
                settings_group("About this build", "What is running on this device.", p)
                    .child(about),
            )
    }

    /// Apply a channel chosen in the select.
    pub(super) fn choose_channel(&mut self, ix: usize, cx: &mut Context<Self>) {
        let ch = Channel::ALL.get(ix).copied().unwrap_or_default();
        self.with_updater(cx, |u, cx| u.set_channel(ch, cx));
    }
}

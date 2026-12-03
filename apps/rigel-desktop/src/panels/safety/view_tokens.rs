//! OAuth tokens tab: the tokens the app has cached, masked, with refresh and clear.

use std::time::Duration;

use gpui::prelude::*;
use gpui::{AnyElement, Context, SharedString, Window, div};
use rigel_engine::auth::{TokenInfo, TokenKind};

use super::{Note, SafetyView, caption, note_line, small_btn, td, th};
use crate::theme::{Palette, font, s};
use crate::ui::{BtnKind, badge, empty_state_i, vscroll};

/// State of the OAuth tokens tab.
#[derive(Default)]
pub(super) struct State {
    pub(super) rows: Vec<TokenInfo>,
    pub(super) note: Note,
}

/// `in 3m 20s`, `in 2h 5m`, `never expires`, `expired`.
pub fn expiry_text(t: &TokenInfo) -> String {
    if t.expired {
        return "expired".into();
    }
    match t.expires_in {
        None => "until cleared".into(),
        Some(d) => format!("in {}", human(d)),
    }
}

fn human(d: Duration) -> String {
    let secs = d.as_secs();
    match secs {
        0..=59 => format!("{secs}s"),
        60..=3599 => format!("{}m {}s", secs / 60, secs % 60),
        _ => format!("{}h {}m", secs / 3600, (secs % 3600) / 60),
    }
}

fn kind_label(k: TokenKind) -> &'static str {
    match k {
        TokenKind::Access => "ACCESS",
        TokenKind::Refresh => "REFRESH",
        TokenKind::Last => "RETRY",
    }
}

impl SafetyView {
    pub(super) fn load_tokens(&mut self, cx: &mut Context<Self>) {
        self.tokens.rows = self
            .ctx
            .tokens
            .as_ref()
            .map(|t| t.entries())
            .unwrap_or_default();
        cx.notify();
    }

    /// Drop one cached token.
    pub fn clear_token(&mut self, key: &str, cx: &mut Context<Self>) {
        if let Some(t) = self.ctx.tokens.as_ref() {
            t.invalidate(key);
        }
        self.tokens.note = Some(("Token cleared".into(), false));
        self.load_tokens(cx);
    }

    /// Drop every cached token.
    pub fn clear_all_tokens(&mut self, cx: &mut Context<Self>) {
        if let Some(t) = self.ctx.tokens.as_ref() {
            t.clear();
        }
        self.tokens.note = Some(("All tokens cleared".into(), false));
        self.load_tokens(cx);
    }

    /// Expire the access token of `base` so the next send refreshes it.
    pub fn refresh_token(&mut self, base: &str, cx: &mut Context<Self>) {
        if let Some(t) = self.ctx.tokens.as_ref() {
            t.expire_access(base);
        }
        self.tokens.note = Some((
            "Access token dropped: the next request refreshes it (or signs in again)".into(),
            false,
        ));
        self.load_tokens(cx);
    }

    pub(super) fn render_tokens(
        &mut self,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if self.tokens.rows.is_empty() {
            return empty_state_i(
                "key",
                "No cached tokens",
                "Tokens appear here after a request with OAuth 2.0 authentication gets one. They live in memory only and are never written to disk.",
                Some(
                    small_btn("tok-reload-empty", "Reload", Some("refresh-cw"), BtnKind::Secondary, p)
                        .on_click(cx.listener(|this, _, _, cx| this.load_tokens(cx)))
                        .into_any_element(),
                ),
                p,
            )
            .into_any_element();
        }
        let mut rows = div().flex().flex_col();
        for t in self.tokens.rows.clone() {
            let (k1, k2, b2) = (t.key.clone(), t.key.clone(), t.base.clone());
            let access = t.kind == TokenKind::Access;
            rows = rows.child(
                div()
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(10.))
                    .h(s(38.))
                    .border_b_1()
                    .border_color(p.c(p.hairline))
                    .child(td(Some(76.)).child(badge(
                        kind_label(t.kind),
                        p.c(if access { p.accent } else { p.faint }),
                    )))
                    .child(td(None).child(SharedString::from(t.token_url.clone())))
                    .child(td(Some(150.)).child(SharedString::from(t.client_id.clone())))
                    .child(td(Some(130.)).child(SharedString::from(t.grant.clone())))
                    .child(
                        td(Some(130.))
                            .font_family(font::MONO)
                            .child(SharedString::from(t.masked.clone())),
                    )
                    .child(
                        td(Some(110.))
                            .text_color(p.c(if t.expired { p.err } else { p.muted }))
                            .child(SharedString::from(expiry_text(&t))),
                    )
                    .child(
                        td(Some(170.))
                            .child(
                                small_btn(
                                    SharedString::from(format!("tok-ref-{}", t.key)),
                                    "Refresh",
                                    Some("refresh-cw"),
                                    BtnKind::Secondary,
                                    p,
                                )
                                .when(!access, |d| d.opacity(0.4))
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.refresh_token(&b2, cx)),
                                ),
                            )
                            .child(
                                small_btn(
                                    SharedString::from(format!("tok-clr-{}", k2)),
                                    "Clear",
                                    Some("trash-2"),
                                    BtnKind::Ghost,
                                    p,
                                )
                                .on_click(
                                    cx.listener(move |this, _, _, cx| this.clear_token(&k1, cx)),
                                ),
                            ),
                    ),
            );
        }
        let n = self.tokens.rows.len();
        div()
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .p(s(14.))
            .gap(s(10.))
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .child(caption(&format!("{n} cached token(s)"), p))
                    .child(div().flex_1())
                    .children(note_line(&self.tokens.note, p))
                    .child(
                        small_btn("tok-reload", "Reload", Some("refresh-cw"), BtnKind::Secondary, p)
                            .on_click(cx.listener(|this, _, _, cx| this.load_tokens(cx))),
                    )
                    .child(
                        small_btn("tok-clear-all", "Clear all", Some("trash-2"), BtnKind::Danger, p)
                            .on_click(cx.listener(|this, _, _, cx| this.clear_all_tokens(cx))),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_none()
                    .gap(s(10.))
                    .pb(s(4.))
                    .child(th("Type", Some(76.), p))
                    .child(th("Token endpoint", None, p))
                    .child(th("Client", Some(150.), p))
                    .child(th("Grant", Some(130.), p))
                    .child(th("Token", Some(130.), p))
                    .child(th("Expires", Some(110.), p))
                    .child(th("", Some(170.), p)),
            )
            .child(
                div()
                    .flex_1()
                    .min_h_0()
                    .child(vscroll("tok-scroll", window, cx, rows)),
            )
            .child(
                div()
                    .text_size(s(font::S))
                    .text_color(p.c(p.faint))
                    .child("Values are never shown. Refresh drops the access token and keeps the refresh token, so the next request gets a new one."),
            )
            .into_any_element()
    }
}

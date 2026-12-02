//! Cookie manager: view, add, edit and delete cookies in the app's shared jar.
//!
//! `store` is the pure, tested jar (a reqwest `CookieStore`); this module is
//! the gpui drawer. Hosted like the Git drawer (palette: "Cookies: manage").

pub mod store;

use gpui::prelude::*;
use gpui::{
    AnyElement, Context, Entity, FontWeight, IntoElement, SharedString, Subscription, Window, div,
};
use gpui_component::input::{Input, InputEvent, InputState};

use self::store::{Cookie, SameSite};
use crate::theme::{Palette, font, pal, radius, s};
use crate::ui::{empty_state, icon_btn};

/// The add/edit form.
struct Form {
    /// The cookie being edited; `None` when adding.
    original: Option<Cookie>,
    name: Entity<InputState>,
    value: Entity<InputState>,
    domain: Entity<InputState>,
    path: Entity<InputState>,
    expires: Entity<InputState>,
    host_only: bool,
    secure: bool,
    http_only: bool,
    same_site: SameSite,
    error: Option<String>,
}

/// Cookie manager state.
pub struct CookiePanel {
    search: Entity<InputState>,
    form: Option<Form>,
    /// Two-step "clear all".
    confirm_clear: bool,
    _sub: Subscription,
}

impl CookiePanel {
    /// Create the panel.
    pub fn new(window: &mut Window, cx: &mut Context<Self>) -> Self {
        let search = cx.new(|cx| InputState::new(window, cx).placeholder("Search cookies"));
        let sub = cx.subscribe(&search, |_, _, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                cx.notify();
            }
        });
        Self {
            search,
            form: None,
            confirm_clear: false,
            _sub: sub,
        }
    }

    fn open_form(&mut self, original: Option<Cookie>, window: &mut Window, cx: &mut Context<Self>) {
        let c = original.clone().unwrap_or_else(|| Cookie::new("", "", ""));
        let mk = |ph: &'static str, v: String, window: &mut Window, cx: &mut Context<Self>| {
            cx.new(|cx| {
                let mut st = InputState::new(window, cx).placeholder(ph);
                st.set_value(v, window, cx);
                st
            })
        };
        self.form = Some(Form {
            name: mk("name", c.name.clone(), window, cx),
            value: mk("value", c.value.clone(), window, cx),
            domain: mk("example.com", c.domain.clone(), window, cx),
            path: mk("/", c.path.clone(), window, cx),
            expires: mk(
                "YYYY-MM-DD HH:MM:SS UTC (blank: session)",
                store::format_expires(c.expires),
                window,
                cx,
            ),
            host_only: c.host_only,
            secure: c.secure,
            http_only: c.http_only,
            same_site: c.same_site,
            original,
            error: None,
        });
        cx.notify();
    }

    fn save_form(&mut self, cx: &mut Context<Self>) {
        let Some(f) = self.form.as_mut() else { return };
        let get = |e: &Entity<InputState>| e.read(cx).value().to_string();
        let name = get(&f.name).trim().to_owned();
        let domain = get(&f.domain);
        if name.is_empty() || domain.trim().is_empty() {
            f.error = Some("Name and domain are required".into());
            cx.notify();
            return;
        }
        let expires = match store::parse_expires(&get(&f.expires)) {
            Ok(e) => e,
            Err(e) => {
                f.error = Some(e);
                cx.notify();
                return;
            }
        };
        let mut c = Cookie::new(&name, &get(&f.value), &domain);
        let path = get(&f.path);
        c.path = if path.trim().starts_with('/') {
            path.trim().to_owned()
        } else {
            "/".into()
        };
        c.expires = expires;
        c.host_only = f.host_only;
        c.secure = f.secure;
        c.http_only = f.http_only;
        c.same_site = f.same_site;
        let jar = store::shared();
        let now = store::now();
        match &f.original {
            Some(old) => jar.replace(old, c, now),
            None => jar.upsert(c, now),
        }
        self.form = None;
        cx.notify();
    }

    fn render_form(&mut self, p: Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let f = self.form.as_ref()?;
        let row = |label: &'static str, e: &Entity<InputState>| {
            div()
                .flex()
                .items_center()
                .gap(s(8.))
                .child(
                    div()
                        .w(s(64.))
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(label),
                )
                .child(div().flex_1().child(Input::new(e)))
        };
        let toggle = |id: &'static str, label: String, on: bool| {
            btn(
                id,
                &format!("{} {label}", if on { "[x]" } else { "[ ]" }),
                p,
                false,
            )
        };
        Some(
            div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .p(s(10.))
                .m(s(8.))
                .rounded(s(radius::L))
                .bg(p.c(p.raised))
                .border_1()
                .border_color(p.c(p.border))
                .child(
                    div()
                        .text_size(s(font::M))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.text))
                        .child(if f.original.is_some() {
                            "Edit cookie"
                        } else {
                            "Add cookie"
                        }),
                )
                .child(row("Name", &f.name))
                .child(row("Value", &f.value))
                .child(row("Domain", &f.domain))
                .child(row("Path", &f.path))
                .child(row("Expires", &f.expires))
                .child(
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(s(6.))
                        .child(toggle("ck-host", "Host only".into(), f.host_only).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(f) = this.form.as_mut() {
                                    f.host_only = !f.host_only;
                                }
                                cx.notify();
                            }),
                        ))
                        .child(toggle("ck-secure", "Secure".into(), f.secure).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(f) = this.form.as_mut() {
                                    f.secure = !f.secure;
                                }
                                cx.notify();
                            }),
                        ))
                        .child(toggle("ck-http", "HttpOnly".into(), f.http_only).on_click(
                            cx.listener(|this, _, _, cx| {
                                if let Some(f) = this.form.as_mut() {
                                    f.http_only = !f.http_only;
                                }
                                cx.notify();
                            }),
                        ))
                        .child(
                            btn(
                                "ck-samesite",
                                &format!("SameSite: {}", f.same_site.label()),
                                p,
                                false,
                            )
                            .on_click(cx.listener(|this, _, _, cx| {
                                if let Some(f) = this.form.as_mut() {
                                    f.same_site = f.same_site.next();
                                }
                                cx.notify();
                            })),
                        ),
                )
                .children(f.error.clone().map(|e| {
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.err))
                        .child(SharedString::from(e))
                }))
                .child(
                    div()
                        .flex()
                        .gap(s(6.))
                        .child(
                            btn("ck-save", "Save", p, true)
                                .on_click(cx.listener(|this, _, _, cx| this.save_form(cx))),
                        )
                        .child(btn("ck-cancel", "Cancel", p, false).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.form = None;
                                cx.notify();
                            },
                        ))),
                )
                .into_any_element(),
        )
    }
}

fn btn(id: &'static str, label: &str, p: Palette, primary: bool) -> gpui::Stateful<gpui::Div> {
    let b = div()
        .id(id)
        .flex()
        .items_center()
        .justify_center()
        .h(s(26.))
        .px(s(10.))
        .rounded(s(radius::M))
        .cursor_pointer()
        .text_size(s(font::S))
        .child(SharedString::from(label.to_owned()));
    if primary {
        b.bg(p.c(p.accent))
            .text_color(p.c(p.on_accent))
            .hover(move |h| h.bg(p.c(p.accent_hi)))
    } else {
        b.bg(p.c(p.panel))
            .text_color(p.c(p.text))
            .border_1()
            .border_color(p.c(p.border))
            .hover(move |h| h.border_color(p.c(p.accent)))
    }
}

/// Cookies matching `q` (case-insensitive over name, value and domain).
pub fn filter(all: Vec<Cookie>, q: &str) -> Vec<Cookie> {
    let q = q.trim().to_lowercase();
    if q.is_empty() {
        return all;
    }
    all.into_iter()
        .filter(|c| {
            c.name.to_lowercase().contains(&q)
                || c.value.to_lowercase().contains(&q)
                || c.domain.contains(&q)
        })
        .collect()
}

fn flags(c: &Cookie) -> String {
    let mut v = vec![format!("path {}", c.path)];
    if c.host_only {
        v.push("host-only".into());
    }
    if c.secure {
        v.push("Secure".into());
    }
    if c.http_only {
        v.push("HttpOnly".into());
    }
    if c.same_site != SameSite::Unspecified {
        v.push(format!("SameSite={}", c.same_site.label()));
    }
    v.push(match c.expires {
        Some(e) => format!("expires {}", store::format_expires(Some(e))),
        None => "session".into(),
    });
    v.join(" · ")
}

impl Render for CookiePanel {
    fn render(&mut self, _w: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let q = self.search.read(cx).value().to_string();
        let jar = store::shared();
        jar.purge_expired(store::now());
        let all = jar.list(store::now());
        let total = all.len();
        let cookies = filter(all, &q);

        let mut body: Vec<AnyElement> = Vec::new();
        let mut domain: Option<&str> = None;
        for (i, c) in cookies.iter().enumerate() {
            if domain != Some(c.domain.as_str()) {
                domain = Some(c.domain.as_str());
                let d = c.domain.clone();
                let n = cookies.iter().filter(|x| x.domain == c.domain).count();
                body.push(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .h(s(28.))
                        .px(s(12.))
                        .bg(p.c(p.chrome))
                        .child(
                            div()
                                .text_size(s(font::S))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.c(p.text))
                                .child(SharedString::from(format!("{} ({n})", c.domain))),
                        )
                        .child(
                            icon_btn(
                                ("ck-cd", i),
                                "Clear",
                                "Delete all cookies of this domain",
                                p,
                            )
                            .on_click(cx.listener(
                                move |_, _, _, cx| {
                                    store::shared().clear_domain(&d);
                                    cx.notify();
                                },
                            )),
                        )
                        .into_any_element(),
                );
            }
            let (edit, del) = (c.clone(), c.clone());
            body.push(
                div()
                    .id(("ck-row", i))
                    .flex()
                    .items_center()
                    .gap(s(6.))
                    .px(s(12.))
                    .py(s(4.))
                    .hover(move |h| h.bg(p.c(p.raised)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .overflow_hidden()
                                    .text_size(s(font::S))
                                    .font_family(font::MONO)
                                    .text_color(p.c(p.text))
                                    .child(SharedString::from(format!("{} = {}", c.name, c.value))),
                            )
                            .child(
                                div()
                                    .overflow_hidden()
                                    .text_size(s(font::XS))
                                    .text_color(p.c(p.faint))
                                    .child(SharedString::from(flags(c))),
                            ),
                    )
                    .child(icon_btn(("ck-edit", i), "Edit", "Edit cookie", p).on_click(
                        cx.listener(move |this, _, window, cx| {
                            this.open_form(Some(edit.clone()), window, cx)
                        }),
                    ))
                    .child(icon_btn(("ck-del", i), "Del", "Delete cookie", p).on_click(
                        cx.listener(move |_, _, _, cx| {
                            store::shared().remove(&del);
                            cx.notify();
                        }),
                    ))
                    .into_any_element(),
            );
        }

        let empty = body.is_empty();
        let confirm = self.confirm_clear;
        div()
            .size_full()
            .flex()
            .flex_col()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .p(s(10.))
                    .child(
                        div()
                            .text_size(s(font::L))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(p.c(p.text))
                            .child(SharedString::from(format!("Cookies ({total})"))),
                    )
                    .child(
                        div()
                            .flex()
                            .gap(s(6.))
                            .child(btn("ck-add", "Add", p, true).on_click(
                                cx.listener(|this, _, window, cx| this.open_form(None, window, cx)),
                            ))
                            .child(
                                btn(
                                    "ck-clear",
                                    if confirm {
                                        "Really clear all?"
                                    } else {
                                        "Clear all"
                                    },
                                    p,
                                    false,
                                )
                                .on_click(cx.listener(
                                    |this, _, _, cx| {
                                        if this.confirm_clear {
                                            store::shared().clear();
                                        }
                                        this.confirm_clear = !this.confirm_clear;
                                        cx.notify();
                                    },
                                )),
                            ),
                    ),
            )
            .child(div().px(s(10.)).pb(s(8.)).child(Input::new(&self.search)))
            .children(self.render_form(p, cx))
            .child(
                div()
                    .id("ck-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(body)
                    .when(empty, |d| {
                        d.child(empty_state(
                            "No cookies",
                            "Cookies set by responses appear here. Use Add to create one.",
                            p,
                        ))
                    }),
            )
    }
}

impl crate::app::AppView {
    /// Open or close the cookie manager drawer.
    pub fn toggle_cookies(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.cookie_panel.take().is_some() {
            cx.notify();
            return;
        }
        self.cookie_panel = Some(cx.new(|cx| CookiePanel::new(window, cx)));
        cx.notify();
    }

    /// The cookie manager drawer, if open.
    pub fn render_cookie_drawer(&mut self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let panel = self.cookie_panel.clone()?;
        let p = pal(cx);
        Some(
            gpui::deferred(
                div()
                    .absolute()
                    .top(s(40.))
                    .right_0()
                    .bottom(s(26.))
                    .w(s(460.))
                    .occlude()
                    .bg(p.c(p.panel))
                    .border_l_1()
                    .border_color(p.c(p.border))
                    .shadow_lg()
                    .child(panel),
            )
            .into_any_element(),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_filters() {
        let all = vec![
            Cookie::new("sid", "abc", "a.test"),
            Cookie::new("theme", "dark", "b.test"),
        ];
        assert_eq!(filter(all.clone(), "").len(), 2);
        assert_eq!(filter(all.clone(), "SID").len(), 1);
        assert_eq!(filter(all.clone(), "b.test").len(), 1);
        assert_eq!(filter(all, "zzz").len(), 0);
    }
}

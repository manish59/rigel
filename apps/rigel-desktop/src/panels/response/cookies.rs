//! Response Cookies view: parsed from `Set-Cookie` headers.

use gpui::prelude::*;
use gpui::{FontWeight, IntoElement, div};

use crate::theme::{Palette, font, s};
use crate::ui::empty_state;

/// A parsed `Set-Cookie`.
#[derive(Debug, PartialEq, Eq)]
pub struct Cookie {
    /// Cookie name.
    pub name: String,
    /// Cookie value.
    pub value: String,
    /// Remaining attributes (`Path=/`, `HttpOnly`, ...).
    pub attrs: Vec<String>,
}

/// Parse every `set-cookie` header.
pub fn parse(headers: &[(String, String)]) -> Vec<Cookie> {
    headers
        .iter()
        .filter(|(k, _)| k.eq_ignore_ascii_case("set-cookie"))
        .filter_map(|(_, v)| {
            let mut parts = v.split(';').map(str::trim);
            let (name, value) = parts.next()?.split_once('=')?;
            Some(Cookie {
                name: name.trim().to_owned(),
                value: value.trim().to_owned(),
                attrs: parts.filter(|a| !a.is_empty()).map(str::to_owned).collect(),
            })
        })
        .collect()
}

/// Render the cookies table.
pub fn view(headers: &[(String, String)], p: Palette) -> gpui::AnyElement {
    let cookies = parse(headers);
    if cookies.is_empty() {
        return empty_state("No cookies", "This response did not set any cookies.", p)
            .pt(s(24.))
            .into_any_element();
    }
    div()
        .id("resp-cookies")
        .flex()
        .flex_col()
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .py(s(6.))
        .children(cookies.into_iter().map(|c| {
            div()
                .flex()
                .flex_col()
                .gap(s(2.))
                .px(s(16.))
                .py(s(6.))
                .text_size(s(font::S + 0.5))
                .child(
                    div()
                        .flex()
                        .gap(s(10.))
                        .font_family(font::MONO)
                        .child(
                            div()
                                .font_weight(FontWeight::MEDIUM)
                                .text_color(p.c(p.tok_key))
                                .child(c.name),
                        )
                        .child(div().text_color(p.c(p.text)).child(c.value)),
                )
                .child(div().text_color(p.c(p.muted)).child(c.attrs.join("  ·  ")))
        }))
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_set_cookie() {
        let h = vec![
            ("Content-Type".into(), "x".into()),
            ("Set-Cookie".into(), "sid=abc123; Path=/; HttpOnly".into()),
            ("set-cookie".into(), "bad".into()),
        ];
        let c = parse(&h);
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].name, "sid");
        assert_eq!(c[0].attrs, ["Path=/", "HttpOnly"]);
    }
}

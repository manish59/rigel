//! Scripts sidebar modes beyond snippets: the no-code assertion builder and
//! the helpers (faker catalog, TOTP generator, auto-start capture).

use gpui::prelude::*;
use gpui::{Context, Div, Entity, FontWeight, Stateful, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_script::{FAKER_CATALOG, Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput};

use super::ScriptsPanel;
use super::Which;
use super::assertions::{self, Assertion, Check};
use crate::theme::{Palette, font, radius, s};
use crate::ui::{BtnKind, BtnSize, button, label};

/// What the right-hand sidebar shows.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Side {
    /// Ready-made snippets.
    Snippets,
    /// The no-code assertion builder.
    Assert,
    /// Faker catalog, TOTP, capture.
    Helpers,
}

/// A 32 px bordered text field around an input.
pub fn field(p: Palette, input: &Entity<InputState>) -> Div {
    div()
        .flex_none()
        .h(s(32.))
        .flex()
        .items_center()
        .px(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .text_size(s(font::S + 0.5))
        .child(
            Input::new(input)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false),
        )
}

/// A small toggle pill.
pub fn opt(id: impl Into<gpui::ElementId>, text: &str, on: bool, p: Palette) -> Stateful<Div> {
    div()
        .id(id)
        .h(s(26.))
        .px(s(8.))
        .flex()
        .items_center()
        .rounded(s(6.))
        .cursor_pointer()
        .text_size(s(font::S))
        .tab_index(0)
        .border_1()
        .border_color(gpui::Hsla::transparent_black())
        .focus(move |st| st.border_color(p.c(p.accent)))
        .when(on, |d| d.bg(p.c(p.accent)).text_color(p.c(p.on_accent)))
        .when(!on, |d| {
            d.bg(p.c(p.raised))
                .text_color(p.c(p.muted))
                .hover(move |h| h.text_color(p.c(p.text)))
        })
        .child(text.to_owned())
}

/// Which assertion the form builds.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Status,
    Time,
    Json,
    Header,
    Body,
}

const KINDS: [(Kind, &str); 5] = [
    (Kind::Status, "Status"),
    (Kind::Time, "Time"),
    (Kind::Json, "JSON"),
    (Kind::Header, "Header"),
    (Kind::Body, "Body"),
];
const JSON_OPS: [&str; 4] = ["equals", "exists", "contains", "type"];
const HEADER_OPS: [&str; 3] = ["equals", "contains", "exists"];
const BODY_OPS: [&str; 2] = ["contains", "regex"];

/// State of the assertion builder form.
pub struct AssertForm {
    kind: Kind,
    op: usize,
    primary: Entity<InputState>,
    value: Entity<InputState>,
    note: Option<String>,
}

impl AssertForm {
    pub fn new(window: &mut Window, cx: &mut Context<ScriptsPanel>) -> Self {
        Self {
            kind: Kind::Status,
            op: 0,
            primary: cx.new(|cx| InputState::new(window, cx).placeholder("200")),
            value: cx.new(|cx| InputState::new(window, cx).placeholder("expected value")),
            note: None,
        }
    }

    fn ops(&self) -> &'static [&'static str] {
        match self.kind {
            Kind::Json => &JSON_OPS,
            Kind::Header => &HEADER_OPS,
            Kind::Body => &BODY_OPS,
            _ => &[],
        }
    }

    fn primary_hint(&self) -> &'static str {
        match self.kind {
            Kind::Status => "200",
            Kind::Time => "max milliseconds, e.g. 500",
            Kind::Json => "path, e.g. data.items[0].id",
            Kind::Header => "header name, e.g. Content-Type",
            Kind::Body => "",
        }
    }

    fn needs_value(&self) -> bool {
        match self.kind {
            Kind::Json => self.op != 1,
            Kind::Header => self.op != 2,
            Kind::Body => true,
            _ => false,
        }
    }

    /// The assertion the form describes.
    fn build(&self, cx: &gpui::App) -> Result<Assertion, String> {
        let a = self.primary.read(cx).value().trim().to_owned();
        let v = self.value.read(cx).value().to_string();
        let check = |op: &str| -> Result<Check, String> {
            Ok(match op {
                "equals" => Check::Equals(assertions::parse_value(&v)),
                "contains" => Check::Contains(assertions::parse_value(&v)),
                "exists" => Check::Exists,
                _ => {
                    let t = v.trim().to_lowercase();
                    if !["string", "number", "boolean", "object", "array", "null"]
                        .contains(&t.as_str())
                    {
                        return Err(
                            "Type is one of string, number, boolean, object, array, null".into(),
                        );
                    }
                    Check::Type(t)
                }
            })
        };
        match self.kind {
            Kind::Status => a
                .parse::<u16>()
                .map(Assertion::Status)
                .map_err(|_| "Status must be a number such as 200".into()),
            Kind::Time => a
                .parse::<u32>()
                .map(Assertion::TimeBelow)
                .map_err(|_| "Time must be a number of milliseconds".into()),
            Kind::Json if a.is_empty() => Err("Enter a JSON path".into()),
            Kind::Json => Ok(Assertion::Json {
                path: assertions::normalize_path(&a),
                check: check(JSON_OPS[self.op])?,
            }),
            Kind::Header if a.is_empty() => Err("Enter a header name".into()),
            Kind::Header => Ok(Assertion::Header {
                name: a,
                check: match HEADER_OPS[self.op] {
                    "contains" => Check::Contains(assertions::parse_value(&v)),
                    "exists" => Check::Exists,
                    _ => Check::Equals(assertions::parse_value(&v)),
                },
            }),
            Kind::Body if v.is_empty() => Err("Enter the text to look for".into()),
            Kind::Body => {
                if BODY_OPS[self.op] == "regex" {
                    regex::Regex::new(&v).map_err(|e| format!("Invalid regex: {e}"))?;
                    Ok(Assertion::BodyRegex(v))
                } else {
                    Ok(Assertion::BodyContains(v))
                }
            }
        }
    }
}

/// Faker previews, TOTP input and a tick counter.
pub struct Helpers {
    previews: Vec<String>,
    seed: u64,
    totp_secret: Entity<InputState>,
    ticking: bool,
}

impl Helpers {
    pub fn new(window: &mut Window, cx: &mut Context<ScriptsPanel>) -> Self {
        let mut h = Self {
            previews: vec![],
            seed: 1,
            totp_secret: cx.new(|cx| {
                InputState::new(window, cx).placeholder("base32 secret, e.g. JBSWY3DPEHPK3PXP")
            }),
            ticking: false,
        };
        h.reroll();
        h
    }

    /// Draw a fresh sample of every faker function.
    fn reroll(&mut self) {
        self.seed = self
            .seed
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
        let mut code = String::new();
        for (i, f) in FAKER_CATALOG.iter().enumerate() {
            code.push_str(&format!(
                "try {{ pm.variables.set('v{i}', String(pm.faker.{}({}))); }} catch (e) {{ pm.variables.set('v{i}', '?'); }}\n",
                f.name, f.args
            ));
        }
        let input = ScriptInput {
            phase: Phase::PreRequest,
            variables: Default::default(),
            request: Default::default(),
            response: None,
            info: ScriptInfo {
                seed: Some(self.seed >> 12),
                ..Default::default()
            },
        };
        let out = rigel_script::js::QuickJsEngine.run(&code, &input, &Limits::default());
        self.previews = (0..FAKER_CATALOG.len())
            .map(|i| {
                out.as_ref()
                    .ok()
                    .and_then(|o| o.variables.local.get(&format!("v{i}")).cloned())
                    .unwrap_or_default()
            })
            .collect();
    }
}

/// Current TOTP code and seconds left in its 30 s window.
fn totp_now(secret: &str) -> Result<(String, u64), String> {
    let ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let code = rigel_script::otp::compute(&serde_json::json!({
        "kind": "totp", "secret": secret.trim(), "encoding": "base32",
        "digits": 6, "algorithm": "SHA1", "timestamp_ms": ms, "period": 30,
    }))?;
    Ok((code, 30 - (ms / 1000) % 30))
}

impl ScriptsPanel {
    /// Switch the sidebar mode.
    pub(super) fn set_side(&mut self, side: Side, cx: &mut Context<Self>) {
        self.side = side;
        if side == Side::Helpers && !self.helpers.ticking {
            self.helpers.ticking = true;
            // Re-render once a second so the TOTP countdown moves.
            cx.spawn(async move |this, cx| {
                loop {
                    cx.background_executor()
                        .timer(std::time::Duration::from_secs(1))
                        .await;
                    let alive = this
                        .update(cx, |t, cx| {
                            if t.side != Side::Helpers {
                                t.helpers.ticking = false;
                                return false;
                            }
                            cx.notify();
                            true
                        })
                        .unwrap_or(false);
                    if !alive {
                        break;
                    }
                }
            })
            .detach();
        }
        cx.notify();
    }

    /// Insert `code` into the script being edited.
    pub(super) fn insert_text(
        &mut self,
        code: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let input = self.input(self.which).clone();
        input.update(cx, |ed, cx| {
            let text = ed.text();
            let caret = ed.caret_byte().min(text.len());
            let caret = (0..=caret)
                .rev()
                .find(|i| text.is_char_boundary(*i))
                .unwrap_or(0);
            let ins = super::snippets::prepare(&text[..caret], &code);
            ed.replace_bytes(caret..caret, &ins, cx);
            ed.focus(window);
        });
        cx.notify();
    }

    /// Append the form's assertion to the post-response script.
    fn add_assertion(&mut self, cx: &mut Context<Self>) {
        let a = match self.assert.build(cx) {
            Ok(a) => a,
            Err(e) => {
                self.assert.note = Some(e);
                cx.notify();
                return;
            }
        };
        self.assert.note = None;
        self.which = Which::Post;
        let post = self.post.clone();
        post.update(cx, |ed, cx| {
            let text = ed.text();
            let new = assertions::append(&text, &a);
            ed.replace_bytes(0..text.len(), &new, cx);
        });
        cx.notify();
    }

    fn remove_assertion(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let post = self.post.clone();
        post.update(cx, |ed, cx| {
            let text = ed.text();
            if range.end <= text.len() {
                let new = assertions::remove(&text, range);
                ed.replace_bytes(0..text.len(), &new, cx);
            }
        });
        cx.notify();
    }

    /// The "Assert" sidebar.
    pub(super) fn assert_side(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let f = &self.assert;
        let kind = f.kind;
        let kinds = div()
            .flex()
            .flex_wrap()
            .gap(s(4.))
            .children(KINDS.iter().map(|(k, t)| {
                let k = *k;
                opt(("assert-kind", k as usize), t, kind == k, p).on_click(cx.listener(
                    move |this, _, window, cx| {
                        this.assert.kind = k;
                        this.assert.op = 0;
                        let hint = this.assert.primary_hint();
                        this.assert.primary.update(cx, |i, cx| {
                            i.set_value("", window, cx);
                            i.set_placeholder(hint, window, cx);
                        });
                        this.assert.note = None;
                        cx.notify();
                    },
                ))
            }));
        let ops = f.ops();
        let op = f.op;
        let ops_row = (!ops.is_empty()).then(|| {
            div()
                .flex()
                .flex_wrap()
                .gap(s(4.))
                .children(ops.iter().enumerate().map(|(i, t)| {
                    opt(("assert-op", i), t, op == i, p).on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.assert.op = i;
                            cx.notify();
                        },
                    ))
                }))
        });
        let show_primary = f.kind != Kind::Body;
        let show_value = f.needs_value();
        let note = f.note.clone();
        let found = assertions::parse(&self.post.read(cx).text());
        let list = found.into_iter().enumerate().map(|(i, fd)| {
            let range = fd.range.clone();
            div()
                .id(("assert-row", i))
                .flex()
                .flex_none()
                .items_center()
                .gap(s(6.))
                .h(s(28.))
                .px(s(6.))
                .rounded(s(6.))
                .text_size(s(font::S))
                .text_color(p.c(p.muted))
                .hover(move |h| h.bg(p.c(p.raised)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .child(assertions::title(&fd.assertion)),
                )
                .child(
                    div()
                        .id(("assert-del", i))
                        .px(s(6.))
                        .cursor_pointer()
                        .text_color(p.c(p.faint))
                        .hover(move |h| h.text_color(p.c(p.err)))
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.remove_assertion(range.clone(), cx)
                        }))
                        .child("Remove"),
                )
        });
        div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .child(label("Assertion builder", p))
            .child(kinds)
            .children(ops_row)
            .children(show_primary.then(|| field(p, &self.assert.primary)))
            .children(show_value.then(|| field(p, &self.assert.value)))
            .child(
                button(
                    "assert-add",
                    "Add to post-response",
                    Some("plus"),
                    BtnKind::Primary,
                    BtnSize::Lg,
                    false,
                    p,
                )
                .on_click(cx.listener(|this, _, _, cx| this.add_assertion(cx))),
            )
            .children(note.map(|n| div().text_size(s(font::S)).text_color(p.c(p.err)).child(n)))
            .child(label("In this script", p))
            .child(
                div()
                    .id("assert-list")
                    .flex()
                    .flex_col()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(list),
            )
    }

    /// The "Helpers" sidebar.
    pub(super) fn helpers_side(&mut self, p: Palette, cx: &mut Context<Self>) -> Div {
        let lang = self.lang(self.which);
        let rows = FAKER_CATALOG.iter().enumerate().map(|(i, f)| {
            let snippet = f.snippet(lang);
            let preview = self.helpers.previews.get(i).cloned().unwrap_or_default();
            div()
                .id(("faker-row", i))
                .flex()
                .flex_none()
                .items_center()
                .gap(s(6.))
                .min_h(s(28.))
                .px(s(6.))
                .rounded(s(6.))
                .cursor_pointer()
                .text_size(s(font::S))
                .hover(move |h| h.bg(p.c(p.raised)))
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.insert_text(snippet.clone(), window, cx)
                }))
                .child(
                    div()
                        .w(s(74.))
                        .flex_none()
                        .text_color(p.c(p.text))
                        .child(f.name),
                )
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_color(p.c(p.faint))
                        .child(preview),
                )
        });
        let secret = self.helpers.totp_secret.read(cx).value().to_string();
        let totp = if secret.trim().is_empty() {
            None
        } else {
            Some(totp_now(&secret))
        };
        let capture_on = crate::panels::extract::auto_capture();
        let totp_snippet = format!("pm.otp.totp(\"{}\")", secret.trim());
        div()
            .flex()
            .flex_col()
            .gap(s(6.))
            .min_h_0()
            .child(
                div()
                    .flex()
                    .items_center()
                    .child(label("Fake data", p))
                    .child(div().flex_1())
                    .child(
                        opt("faker-shuffle", "Shuffle", false, p).on_click(cx.listener(
                            |this, _, _, cx| {
                                this.helpers.reroll();
                                cx.notify();
                            },
                        )),
                    ),
            )
            .child(
                div()
                    .id("faker-list")
                    .flex()
                    .flex_col()
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .children(rows),
            )
            .child(label("TOTP generator", p))
            .child(field(p, &self.helpers.totp_secret))
            .children(totp.map(|r| {
                match r {
                    Ok((code, left)) => div()
                        .id("totp-code")
                        .flex()
                        .flex_none()
                        .items_center()
                        .gap(s(8.))
                        .child(
                            div()
                                .font_family(font::MONO)
                                .text_size(s(font::L))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(p.c(p.text))
                                .child(code),
                        )
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.faint))
                                .child(format!("{left}s left")),
                        )
                        .child(div().flex_1())
                        .child(opt("totp-insert", "Insert", false, p).on_click(cx.listener(
                            move |this, _, window, cx| {
                                this.insert_text(totp_snippet.clone(), window, cx)
                            },
                        )))
                        .into_any_element(),
                    Err(e) => div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.err))
                        .child(e)
                        .into_any_element(),
                }
            }))
            .child(label("Capture", p))
            .child(
                div()
                    .id("auto-capture")
                    .flex()
                    .flex_none()
                    .items_center()
                    .gap(s(8.))
                    .cursor_pointer()
                    .text_size(s(font::S))
                    .text_color(p.c(p.muted))
                    .on_click(cx.listener(|_, _, _, cx| {
                        crate::panels::extract::set_auto_capture(
                            !crate::panels::extract::auto_capture(),
                        );
                        cx.notify();
                    }))
                    .child(opt(
                        "auto-capture-pill",
                        if capture_on { "On" } else { "Off" },
                        capture_on,
                        p,
                    ))
                    .child("Start capture when a script uses pm.mail, pm.webhook or pm.sms"),
            )
    }

    /// Tab strip for the sidebar modes.
    pub(super) fn side_tabs(&self, p: Palette, cx: &mut Context<Self>) -> Div {
        let side = self.side;
        div().flex().flex_none().gap(s(4.)).children(
            [
                (Side::Snippets, "Snippets"),
                (Side::Assert, "Assert"),
                (Side::Helpers, "Helpers"),
            ]
            .into_iter()
            .map(|(m, t)| {
                opt(("side-tab", m as usize), t, side == m, p)
                    .on_click(cx.listener(move |this, _, _, cx| this.set_side(m, cx)))
            }),
        )
    }
}

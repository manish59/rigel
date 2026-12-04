//! Params panel: the reference panel. A key/value table with enable toggles
//! whose edits flow into the shared draft, and from there into the URL bar
//! (and back: typing in the URL bar rebuilds these rows).

use gpui::prelude::*;
use gpui::{AnyView, App, Context, Entity, IntoElement, Subscription, Window, div};
use gpui_component::input::{Input, InputEvent, InputState};
use rigel_model::KeyValue;

use super::{PanelCtx, PanelDef, count_badge};
use crate::model::{Draft, DraftEvent};
use crate::theme::{font, pal, radius, s};
use crate::ui::{KvCol, icon_btn, kv_col, kv_header, label};

/// Registration entry for this panel.
pub const DEF: PanelDef = PanelDef {
    id: "params",
    title: "Params",
    badge: |r| count_badge(r.params.iter().filter(|p| p.enabled).count()),
    build,
};

fn build(ctx: &PanelCtx, window: &mut Window, cx: &mut App) -> AnyView {
    let draft = ctx.draft.clone();
    cx.new(|cx| ParamsPanel::new(draft, window, cx)).into()
}

struct Row {
    enabled: bool,
    key: Entity<InputState>,
    value: Entity<InputState>,
    _subs: [Subscription; 2],
}

/// The Params panel entity.
pub struct ParamsPanel {
    draft: Entity<Draft>,
    rows: Vec<Row>,
    /// Set while this panel is writing to the draft, so it ignores its echo.
    writing: bool,
    _sub: Subscription,
}

impl ParamsPanel {
    fn new(draft: Entity<Draft>, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sub = cx.subscribe_in(
            &draft,
            window,
            |this: &mut Self, _, ev: &DraftEvent, window, cx| {
                if *ev == DraftEvent::ParamsChanged && !this.writing {
                    this.rebuild(window, cx);
                }
            },
        );
        let mut this = Self {
            draft,
            rows: Vec::new(),
            writing: false,
            _sub: sub,
        };
        this.rebuild(window, cx);
        this
    }

    /// Recreate rows from the draft's params.
    fn rebuild(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let params = self.draft.read(cx).request.params.clone();
        // Reuse inputs where possible so focus and caret survive URL typing.
        self.rows.truncate(params.len());
        for (i, p) in params.iter().enumerate() {
            if let Some(row) = self.rows.get_mut(i) {
                row.enabled = p.enabled;
                for (inp, text) in [(&row.key, &p.key), (&row.value, &p.value)] {
                    if inp.read(cx).value().as_ref() != text.as_str() {
                        inp.update(cx, |s, cx| s.set_value(text.clone(), window, cx));
                    }
                }
            } else {
                let row = self.make_row(p, window, cx);
                self.rows.push(row);
            }
        }
        cx.notify();
    }

    fn make_row(&self, p: &KeyValue, window: &mut Window, cx: &mut Context<Self>) -> Row {
        let mk = |ph: &'static str, text: &str, window: &mut Window, cx: &mut Context<Self>| {
            let text = text.to_owned();
            // `default_value`, not `set_value`: set_value restarts the caret
            // blink loop even for unfocused inputs (idle CPU).
            let input = cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder(ph)
                    .default_value(text)
            });
            let sub = cx.subscribe(&input, |this: &mut Self, _, ev: &InputEvent, cx| {
                if matches!(ev, InputEvent::Change) {
                    this.commit(cx);
                }
            });
            (input, sub)
        };
        let (key, s1) = mk("Key", &p.key, window, cx);
        let (value, s2) = mk("Value", &p.value, window, cx);
        crate::widgets::var_complete::attach_input(&value, window, cx);
        Row {
            enabled: p.enabled,
            key,
            value,
            _subs: [s1, s2],
        }
    }

    /// Push the table's content into the draft.
    fn commit(&mut self, cx: &mut Context<Self>) {
        let old = self.draft.read(cx).request.params.clone();
        let params: Vec<KeyValue> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let mut kv = KeyValue::new(
                    r.key.read(cx).value().to_string(),
                    r.value.read(cx).value().to_string(),
                );
                kv.enabled = r.enabled;
                kv.description = old.get(i).and_then(|o| o.description.clone());
                kv
            })
            .collect();
        if params == old {
            return;
        }
        self.writing = true;
        self.draft.update(cx, |d, cx| d.set_params(params, cx));
        self.writing = false;
    }

    fn add_row(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.make_row(&KeyValue::new("", ""), window, cx);
        let key = row.key.clone();
        self.rows.push(row);
        self.commit(cx);
        key.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    fn remove_row(&mut self, ix: usize, cx: &mut Context<Self>) {
        if ix < self.rows.len() {
            self.rows.remove(ix);
            self.commit(cx);
            cx.notify();
        }
    }

    fn toggle(&mut self, ix: usize, cx: &mut Context<Self>) {
        if let Some(r) = self.rows.get_mut(ix) {
            r.enabled = !r.enabled;
            self.commit(cx);
            cx.notify();
        }
    }
}

impl Render for ParamsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = pal(cx);
        let rows: Vec<_> = self
            .rows
            .iter()
            .enumerate()
            .map(|(i, r)| {
                let on = r.enabled;
                div()
                    .flex()
                    .items_center()
                    .gap(s(8.))
                    .h(s(34.))
                    .child(
                        div()
                            .id(("param-on", i))
                            .size(s(16.))
                            .flex_none()
                            .rounded(s(4.))
                            .border_1()
                            .border_color(if on { p.c(p.accent) } else { p.c(p.faint) })
                            .when(on, |d| d.bg(p.c(p.accent)))
                            .cursor_pointer()
                            .flex()
                            .items_center()
                            .justify_center()
                            .text_size(s(10.))
                            .text_color(p.c(p.on_accent))
                            .tab_index(0)
                            .focus(move |st| st.border_color(p.c(p.text)))
                            .on_click(cx.listener(move |this, _, _, cx| this.toggle(i, cx)))
                            .child(if on { "✓" } else { "" }),
                    )
                    .child(cell(&r.key, on, p, KvCol::Key))
                    .child(cell(&r.value, on, p, KvCol::Value))
                    .child(
                        icon_btn(("param-del", i), "✕", "Remove", p)
                            .on_click(cx.listener(move |this, _, _, cx| this.remove_row(i, cx))),
                    )
            })
            .collect();
        let add = div()
            .id("param-add")
            .flex()
            .items_center()
            .w(s(130.))
            .h(s(28.))
            .mt(s(4.))
            .px(s(10.))
            .rounded(s(radius::M))
            .border_1()
            .border_color(p.c(p.border))
            .text_size(s(font::S))
            .text_color(p.c(p.muted))
            .cursor_pointer()
            .hover(move |st| st.bg(p.c(p.raised)).text_color(p.c(p.text)))
            .focus(move |st| st.border_color(p.c(p.accent)))
            .tab_index(0)
            .on_click(cx.listener(|this, _, window, cx| this.add_row(window, cx)))
            .child("+ Add parameter");
        let scroll = crate::ui::vscroll(
            "param-scroll",
            window,
            cx,
            div().flex().flex_col().children(rows).child(add),
        );
        div()
            .flex()
            .flex_col()
            .size_full()
            .p(s(14.))
            .gap(s(6.))
            .child(label("Query parameters", p))
            .child(kv_header(
                &[(KvCol::Key, "Key"), (KvCol::Value, "Value")],
                p,
            ))
            .child(div().flex_1().min_h_0().child(scroll))
    }
}

fn cell(
    input: &Entity<InputState>,
    on: bool,
    p: crate::theme::Palette,
    col: KvCol,
) -> impl IntoElement {
    kv_col(div(), col)
        .h(s(30.))
        .px(s(8.))
        .rounded(s(radius::M))
        .bg(p.c(p.panel))
        .border_1()
        .border_color(p.c(p.border))
        .font_family(crate::theme::font::MONO)
        .text_size(s(font::S + 0.5))
        .when(!on, |d| d.opacity(0.55))
        .child(
            Input::new(input)
                .appearance(false)
                .bordered(false)
                .focus_bordered(false),
        )
}

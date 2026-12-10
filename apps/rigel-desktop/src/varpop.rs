//! `{{variable}}` chips under the request bar and their inline popover: the
//! current value, where it comes from, the value in every scope, and editing
//! in place (written to the scope you pick; secrets stay masked).

use gpui::prelude::*;
use gpui::{AnyElement, Context, Entity, FontWeight, Window, div};
use gpui_component::input::{Input, InputState};
use rigel_app_core::state::variables::VarScope;
use rigel_model::{Body, Request, Variable};

use crate::app::AppView;
use crate::model::{Segment, var_segments};
use crate::panels::env::scope::{self, Layers};
use crate::panels::env::{ops, secrets};
use crate::theme::{font, pal, radius, s};

/// The open variable popover.
pub struct VarPop {
    /// Variable name.
    pub name: String,
    /// The value editor.
    pub input: Entity<InputState>,
}

/// Distinct variable names used in the request's URL, headers, body and
/// params, in first-use order.
pub fn request_var_names(r: &Request, url: &str) -> Vec<String> {
    let mut texts: Vec<&str> = vec![url];
    for h in r.headers.iter().filter(|h| h.enabled) {
        texts.push(&h.key);
        texts.push(&h.value);
    }
    match &r.body {
        Body::Raw { text, .. } | Body::Json { text } => texts.push(text),
        Body::Graphql { query, variables } => {
            texts.push(query);
            if let Some(v) = variables {
                texts.push(v);
            }
        }
        Body::FormUrlencoded { fields } => {
            for f in fields.iter().filter(|f| f.enabled) {
                texts.push(&f.value);
            }
        }
        _ => {}
    }
    let mut out: Vec<String> = Vec::new();
    for t in texts {
        for seg in var_segments(t) {
            if let Segment::Var(_, name) = seg
                && !name.is_empty()
                && !name.starts_with('$')
                && !rigel_engine::template::looks_like_expression(&name)
                && !out.contains(&name)
            {
                out.push(name);
            }
        }
    }
    out
}

impl AppView {
    fn layers_for(&self) -> Option<Layers<'_>> {
        self.var_layers()
    }

    /// What the `{{` autocomplete lists: every variable of every scope
    /// (secrets masked) and where "Create variable" would put a new one.
    pub fn var_complete_source(&self) -> crate::widgets::var_complete::Source {
        use rigel_app_core::state::var_complete::variable_items;
        use rigel_app_core::state::variables::VarContext;
        let mut ctx = VarContext::new(Default::default());
        let mut create_in = None;
        if let Some(ws) = &self.ws {
            let env = ws.active_env.and_then(|i| ws.envs.get(i));
            if let Some(env) = env {
                ctx.add_variables(VarScope::Environment, &env.variables);
            }
            ctx.add_variables(VarScope::Local, &ws.run);
            create_in = Some(if ws.envs.is_empty() {
                "a new environment".to_owned()
            } else {
                "every environment".to_owned()
            });
        }
        crate::widgets::var_complete::Source {
            vars: variable_items(&ctx),
            create_in,
        }
    }

    /// "Create variable" from the autocomplete: open the environment editor with `name`
    /// added to every environment, the active environment's value focused.
    pub fn create_variable(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        self.open_env_editor(window, cx);
        if let Some(ed) = self.env_panel.editor.clone() {
            let name = name.to_owned();
            ed.update(cx, |ed, cx| ed.add_named_row(&name, window, cx));
        }
    }

    /// Open (or close) the popover for `name`.
    pub fn toggle_var_pop(&mut self, name: &str, window: &mut Window, cx: &mut Context<Self>) {
        if self.var_pop.as_ref().is_some_and(|v| v.name == name) {
            self.var_pop = None;
            cx.notify();
            return;
        }
        let current = self
            .layers_for()
            .and_then(|l| {
                let secret = scope::definitions(l, name)
                    .first()
                    .is_some_and(|h| h.value == rigel_app_core::state::variables::MASK);
                (!secret).then(|| {
                    scope::definitions(l, name)
                        .into_iter()
                        .next()
                        .map(|h| h.value)
                        .unwrap_or_default()
                })
            })
            .unwrap_or_default();
        let input = cx.new(|cx| InputState::new(window, cx).placeholder("Value"));
        input.update(cx, |st, cx| st.set_value(current, window, cx));
        self.var_pop = Some(VarPop {
            name: name.to_owned(),
            input,
        });
        cx.notify();
    }

    /// The declared choices of `name` (environment first) and whether several may be picked.
    pub fn choices_of_var(&self, name: &str) -> Option<(Vec<String>, bool)> {
        let ws = self.ws.as_ref()?;
        let env = ws
            .active_env
            .and_then(|i| ws.envs.get(i))
            .map(|e| e.variables.as_slice())
            .unwrap_or(&[]);
        env.iter()
            .rev()
            .find(|v| v.enabled && v.key == name && !v.choices.is_empty())
            .map(|v| (v.choices.clone(), v.multi))
    }

    /// Click on a choice in the popover: set (or toggle) the value to save.
    pub fn pick_var_choice(&mut self, choice: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(name) = self.var_pop.as_ref().map(|p| p.name.clone()) else {
            return;
        };
        let Some((all, multi)) = self.choices_of_var(&name) else {
            return;
        };
        if let Some(pop) = &self.var_pop {
            let cur = pop.input.read(cx).value().to_string();
            let now = crate::panels::env::view::toggle_choice(&cur, choice, multi, &all);
            pop.input.update(cx, |st, cx| st.set_value(now, window, cx));
        }
        cx.notify();
    }

    /// Write the popover's value to `target`, creating the variable if needed.
    fn save_var(&mut self, target: VarScope, cx: &mut Context<Self>) {
        let Some(pop) = &self.var_pop else { return };
        let name = pop.name.clone();
        let value = pop.input.read(cx).value().to_string();
        let set = |vars: &mut Vec<Variable>| {
            let prev = vars.clone();
            match vars.iter_mut().rfind(|v| v.key == name) {
                Some(v) => {
                    if !v.secret {
                        v.value = value.clone();
                    }
                }
                None => vars.push(Variable {
                    description: None,
                    key: name.clone(),
                    value: value.clone(),
                    secret: false,
                    enabled: true,
                    ..Default::default()
                }),
            }
            prev
        };
        let Some(ws) = self.ws.as_mut() else { return };
        let root = ws.root.clone();
        match target {
            VarScope::Local => {
                // In memory only: never written to a file.
                set(&mut ws.run);
                self.env_panel
                    .run_from
                    .insert(name.clone(), scope::RunFrom::Typed);
                self.toast(typed_toast(&name), cx);
            }
            _ => {
                let Some(ix) = ws.active_env else {
                    self.toast("Pick an environment first", cx);
                    return;
                };
                let Some(env) = ws.envs.get_mut(ix) else {
                    return;
                };
                let prev = set(&mut env.variables);
                let env = env.clone();
                let saved = saved_toast(&name, &env.name);
                // A new key goes into every environment, empty (ADR 0030).
                let others: Vec<rigel_model::Environment> = ws
                    .envs
                    .iter_mut()
                    .enumerate()
                    .filter(|(i, _)| *i != ix)
                    .filter_map(|(_, e)| {
                        (!e.variables.iter().any(|v| v.key == name)).then(|| {
                            e.variables.push(Variable {
                                key: name.clone(),
                                enabled: true,
                                ..Default::default()
                            });
                            e.clone()
                        })
                    })
                    .collect();
                cx.spawn(async move |this, cx| {
                    let res = crate::exec::runtime()
                        .spawn_blocking(move || {
                            let (st, sc) = secrets::store_for(&root);
                            ops::save_env(&root, &*st, &sc, &env, &prev)?;
                            for o in &others {
                                // Files only: the in-memory secrets of `o` are unchanged.
                                rigel_model::fs::save_environment(&root, o)?;
                            }
                            anyhow::Ok(())
                        })
                        .await;
                    this.update(cx, |this, cx| {
                        let msg = match res {
                            Ok(Ok(())) => saved,
                            Ok(Err(e)) => format!("Could not save: {e}"),
                            Err(e) => format!("Could not save: {e}"),
                        };
                        this.toast(msg, cx);
                    })
                    .ok();
                })
                .detach();
            }
        }
        cx.notify();
    }

    /// The chip row (and open popover) for the variables the active request
    /// uses. `None` when it uses none or no collection is open.
    pub fn render_var_bar(
        &mut self,
        names: &[String],
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if names.is_empty() {
            return None;
        }
        let p = pal(cx);
        let layers = self.layers_for()?;
        let open = self.var_pop.as_ref().map(|v| v.name.clone());
        let chips: Vec<AnyElement> = names
            .iter()
            .enumerate()
            .map(|(i, n)| {
                let defs = scope::definitions(layers, n);
                let ok = !defs.is_empty();
                let on = open.as_deref() == Some(n.as_str());
                let name = n.clone();
                crate::qa::idiv(("var-chip", i))
                    .flex()
                    .items_center()
                    .gap(s(5.))
                    .h(s(22.))
                    .px(s(8.))
                    .rounded(s(11.))
                    .cursor_pointer()
                    .border_1()
                    .border_color(if on {
                        p.c(p.accent)
                    } else if ok {
                        p.c(p.border)
                    } else {
                        p.c(p.err)
                    })
                    .bg(p.c(p.raised))
                    .font_family(font::MONO)
                    .text_size(s(font::XS))
                    .text_color(if ok { p.c(p.accent) } else { p.c(p.err) })
                    .tab_index(0)
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.toggle_var_pop(&name, window, cx)
                    }))
                    .child(format!("{{{{{n}}}}}"))
                    .child(div().text_color(p.c(p.muted)).child(match defs.first() {
                        Some(h) => {
                            let v: String = h.value.chars().take(24).collect();
                            format!("= {v}")
                        }
                        None => "unresolved".to_owned(),
                    }))
                    .into_any_element()
            })
            .collect();

        let pop = self
            .var_pop
            .as_ref()
            .map(|v| (v.name.clone(), v.input.clone()));
        let panel = pop.map(|(name, input)| {
            let defs = scope::definitions(layers, &name);
            let rows = defs.iter().map(|h| {
                div()
                    .flex()
                    .gap(s(8.))
                    .text_size(s(font::S))
                    .child(
                        div()
                            .w(s(260.))
                            .flex_none()
                            .truncate()
                            .text_color(p.c(if h.winning { p.ok } else { p.faint }))
                            .child(row_label(
                                &scope::source_label(layers, h.scope, &name),
                                h.winning,
                            )),
                    )
                    .child(
                        div()
                            .font_family(font::MONO)
                            .text_color(p.c(p.muted))
                            .child(h.value.clone()),
                    )
            });
            let env_name = self
                .ws
                .as_ref()
                .and_then(|w| w.active_env.and_then(|i| w.envs.get(i)))
                .map(|e| e.name.clone());
            let choice_chips: Vec<AnyElement> = self
                .choices_of_var(&name)
                .map(|(all, _)| {
                    let now = input.read(cx).value().to_string();
                    let picked: Vec<&str> = now.split(',').map(str::trim).collect();
                    all.iter()
                        .enumerate()
                        .map(|(ci, c)| {
                            let sel = picked.contains(&c.as_str());
                            let value = c.clone();
                            crate::qa::idiv(("var-pop-choice", ci))
                                .h(s(22.))
                                .px(s(8.))
                                .flex()
                                .items_center()
                                .rounded(s(11.))
                                .border_1()
                                .border_color(if sel { p.c(p.accent) } else { p.c(p.border) })
                                .when(sel, |d| d.bg(p.c(p.accent)).text_color(p.c(p.on_accent)))
                                .font_family(font::MONO)
                                .text_size(s(font::XS))
                                .cursor_pointer()
                                .on_click(cx.listener(move |this, _, w, cx| {
                                    this.pick_var_choice(&value, w, cx)
                                }))
                                .child(c.clone())
                                .into_any_element()
                        })
                        .collect()
                })
                .unwrap_or_default();
            let save_env = env_name.map(|env| {
                crate::qa::idiv("var-save-env")
                    .flex()
                    .flex_col()
                    .py(s(4.))
                    .px(s(10.))
                    .rounded(s(radius::M))
                    .bg(p.c(p.accent))
                    .text_color(p.c(p.on_accent))
                    .cursor_pointer()
                    .on_click(
                        cx.listener(move |this, _, _, cx| this.save_var(VarScope::Environment, cx)),
                    )
                    .child(
                        div()
                            .text_size(s(font::S))
                            .font_weight(FontWeight::SEMIBOLD)
                            .child(save_env_label(&env)),
                    )
                    .child(
                        div()
                            .text_size(s(font::XS))
                            .opacity(0.85)
                            .child(save_env_hint(&env)),
                    )
            });
            let use_typed = crate::qa::idiv("var-save-run")
                .text_size(s(font::S))
                .text_color(p.c(p.accent))
                .cursor_pointer()
                .hover(|h| h.underline())
                .on_click(cx.listener(|this, _, _, cx| this.save_var(VarScope::Local, cx)))
                .child(USE_TYPED);
            div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .p(s(10.))
                .rounded(s(radius::L))
                .bg(p.c(p.panel))
                .border_1()
                .border_color(p.c(p.border))
                .child(
                    div()
                        .font_family(font::MONO)
                        .font_weight(FontWeight::SEMIBOLD)
                        .child(format!("{{{{{name}}}}}")),
                )
                .children((defs.is_empty()).then(|| {
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.err))
                        .child(NOT_DEFINED)
                }))
                .children(rows)
                .children((!choice_chips.is_empty()).then(|| {
                    div()
                        .flex()
                        .flex_wrap()
                        .gap(s(6.))
                        .child(
                            div()
                                .text_size(s(font::S))
                                .text_color(p.c(p.faint))
                                .child("Choices"),
                        )
                        .children(choice_chips)
                }))
                .child(
                    div()
                        .h(s(30.))
                        .px(s(8.))
                        .flex()
                        .items_center()
                        .rounded(s(radius::M))
                        .bg(p.c(p.bg))
                        .border_1()
                        .border_color(p.c(p.border))
                        .font_family(font::MONO)
                        .text_size(s(font::S + 0.5))
                        .child(
                            Input::new(&input)
                                .appearance(false)
                                .bordered(false)
                                .focus_bordered(false),
                        ),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(12.))
                        .children(save_env)
                        .child(use_typed),
                )
        });
        Some(
            div()
                .flex()
                .flex_col()
                .gap(s(6.))
                .px(s(16.))
                .pb(s(6.))
                .child(div().flex().flex_wrap().gap(s(6.)).children(chips))
                .children(panel)
                .into_any_element(),
        )
    }
}

/// The secondary action of the variable popup: keep the value in memory only.
pub const USE_TYPED: &str = "Use until I close Rigel";

/// The popup's line when no source defines the name.
pub const NOT_DEFINED: &str =
    "Not defined. Type a value, then save it to the environment or use it until you close Rigel.";

/// The primary button: `Save to environment "staging"`.
pub fn save_env_label(env: &str) -> String {
    format!("Save to environment \"{env}\"")
}

/// The line under the primary button: where the value is kept.
pub fn save_env_hint(env: &str) -> String {
    format!("Kept in environments/{env}.toml; secrets are stored securely")
}

/// Toast after saving to the environment.
pub fn saved_toast(name: &str, env: &str) -> String {
    format!("Saved {name} to environment \"{env}\"")
}

/// Toast after "Use until I close Rigel".
pub fn typed_toast(name: &str) -> String {
    format!("{name}: using this value until you close Rigel")
}

/// A source row of the popup; the one that wins is marked "in use".
fn row_label(source: &str, winning: bool) -> String {
    if winning {
        format!("{source} \u{b7} in use")
    } else {
        source.to_owned()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn popup_uses_the_two_words() {
        assert_eq!(save_env_label("staging"), "Save to environment \"staging\"");
        assert_eq!(
            save_env_hint("staging"),
            "Kept in environments/staging.toml; secrets are stored securely"
        );
        assert_eq!(
            saved_toast("order_id", "staging"),
            "Saved order_id to environment \"staging\""
        );
        assert_eq!(
            typed_toast("order_id"),
            "order_id: using this value until you close Rigel"
        );
        assert_eq!(USE_TYPED, "Use until I close Rigel");
        assert_eq!(
            row_label("Environment: staging", true),
            "Environment: staging \u{b7} in use"
        );
        for text in [NOT_DEFINED, USE_TYPED] {
            for banned in ["session", "run value", "scope", "global", "runtime"] {
                assert!(!text.contains(banned), "{banned} in {text}");
            }
        }
    }
    use rigel_model::KeyValue;

    #[test]
    fn collects_names_from_url_headers_and_body_once() {
        let mut r = Request::new("r", "POST", "{{base}}/x/{{id}}");
        r.headers.push(KeyValue::new("X-T", "{{token}} {{base}}"));
        r.body = Body::Json {
            text: "{\"a\":\"{{name}}\",\"b\":\"{{$guid}}\"}".into(),
        };
        let url = r.url.clone();
        assert_eq!(
            request_var_names(&r, &url),
            vec!["base", "id", "token", "name"]
        );
    }
}

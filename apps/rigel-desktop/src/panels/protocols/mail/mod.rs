//! Email (SMTP) items: compose a message, send it through a named SMTP connection and see
//! the server's reply. The connection form lives in [`conn_form`] and is self-contained, so
//! a sidebar "New connection" flow can show it without this screen.

mod bound;
pub mod conn_form;
mod tab;

use std::path::PathBuf;

use gpui::prelude::*;
use gpui::{Context, Entity, FontWeight, Window, div};
use gpui_component::input::InputState;
use rigel_model::MailSpec;
use rigel_script::VariableScopes;

use self::conn_form::ConnForm;
use super::connections::Scope;
use super::form::{self, boxed, button, cell, field, payload_box, seg};
use super::logpane::LogPane;
use super::model::{Dir, Line, leftover_vars, unresolved_error};
use super::tab::Tone;
use crate::exec::runtime;
use crate::theme::{font, pal, radius, s};
use crate::widgets::editor::CodeEditor;
use rigel_app_core::editor::Language;

/// The Email (SMTP) view entity.
pub struct MailView {
    to: Entity<InputState>,
    cc: Entity<InputState>,
    bcc: Entity<InputState>,
    from: Entity<InputState>,
    subject: Entity<InputState>,
    body: Entity<CodeEditor>,
    /// The body is HTML.
    html: bool,
    /// Extra headers as `Name: value; Name2: value`.
    headers: Entity<InputState>,
    /// Files to attach, one project-relative path per line.
    attachments: Entity<InputState>,
    /// Name of the SMTP connection (empty: `smtp`).
    connection: Entity<InputState>,
    new_conn: ConnForm,
    /// Height of the body editor (0: default) and the window height.
    payload_h: f32,
    vh: f32,
    scopes: VariableScopes,
    scope: Scope,
    sending: bool,
    status: Option<String>,
    outcome: Option<(String, Tone)>,
    sent: Entity<LogPane>,
    /// A send waits for the typed production confirmation.
    confirming: bool,
    /// The confirmation was typed: the next send goes out (once).
    confirmed: bool,
    confirm: Entity<InputState>,
    /// The last receipt for post-response scripts: (change key, JSON, summary).
    last: Option<(u64, serde_json::Value, String)>,
    /// Sub-tab the hosting tab shows (the primary action is always Send).
    pub(in crate::panels::protocols) sub: &'static str,
    /// Response view the hosting tab should switch to (taken once).
    pub(in crate::panels::protocols) resp_goto: Option<&'static str>,
}

/// Split `"A: 1; B: 2"` into header pairs (blank and malformed parts are skipped).
pub fn headers_from_text(text: &str) -> Vec<rigel_model::KeyValue> {
    text.split([';', '\n'])
        .filter_map(|part| {
            let (k, v) = part.split_once(':')?;
            let k = k.trim();
            (!k.is_empty()).then(|| rigel_model::KeyValue::new(k, v.trim()))
        })
        .collect()
}

/// Header pairs as `A: 1; B: 2`.
pub fn headers_to_text(h: &[rigel_model::KeyValue]) -> String {
    h.iter()
        .filter(|h| h.enabled)
        .map(|h| format!("{}: {}", h.key, h.value))
        .collect::<Vec<_>>()
        .join("; ")
}

/// `spec` with `{{variables}}` filled in from `vars`.
pub fn resolve_spec(spec: &MailSpec, vars: &VariableScopes) -> MailSpec {
    let i = |t: &String| rigel_engine::interpolate(t, vars);
    let l = |v: &Vec<String>| v.iter().map(i).collect::<Vec<_>>();
    MailSpec {
        connection: i(&spec.connection),
        from: i(&spec.from),
        to: l(&spec.to),
        cc: l(&spec.cc),
        bcc: l(&spec.bcc),
        subject: i(&spec.subject),
        body: i(&spec.body),
        html: spec.html,
        headers: spec
            .headers
            .iter()
            .map(|h| {
                let mut h = h.clone();
                h.key = i(&h.key);
                h.value = i(&h.value);
                h
            })
            .collect(),
        attachments: l(&spec.attachments),
    }
}

/// Every string of `spec` that may still hold an unresolved `{{variable}}`.
fn texts_of(spec: &MailSpec) -> Vec<&str> {
    let mut t: Vec<&str> = vec![&spec.connection, &spec.from, &spec.subject, &spec.body];
    t.extend(
        spec.to
            .iter()
            .chain(&spec.cc)
            .chain(&spec.bcc)
            .map(String::as_str),
    );
    t.extend(spec.attachments.iter().map(String::as_str));
    t.extend(
        spec.headers
            .iter()
            .flat_map(|h| [h.key.as_str(), h.value.as_str()]),
    );
    t
}

impl MailView {
    /// Create an idle view.
    pub fn new(tz_offset_min: i32, window: &mut Window, cx: &mut Context<Self>) -> Self {
        let sent = cx.new(|cx| {
            LogPane::new(
                "mail-sent",
                tz_offset_min,
                (
                    "Nothing sent yet",
                    "Fill in the message and press Send. The server's reply shows up here.",
                ),
                window,
                cx,
            )
        });
        sent.update(cx, |l, _| l.set_one_way());
        MailView {
            to: form::input(window, cx, "qa@example.test, support@{{domain}}", ""),
            cc: form::input(window, cx, "cc (optional)", ""),
            bcc: form::input(window, cx, "bcc (optional)", ""),
            from: form::input(
                window,
                cx,
                "Name <sender@example.test> (or the connection's)",
                "",
            ),
            subject: form::input(window, cx, "Subject", ""),
            body: cx.new(|cx| CodeEditor::new("", Language::Text, cx)),
            html: false,
            headers: form::input(
                window,
                cx,
                "Reply-To: a@example.test; X-Run: {{run_id}}",
                "",
            ),
            attachments: form::area(window, cx, "fixtures/report.pdf", "", 3),
            connection: form::input(window, cx, "smtp", ""),
            new_conn: ConnForm::new(window, cx),
            payload_h: 0.0,
            vh: 800.0,
            scopes: VariableScopes::default(),
            scope: Scope::default(),
            sending: false,
            status: None,
            outcome: None,
            sent,
            confirming: false,
            confirmed: false,
            confirm: form::input(window, cx, "", ""),
            last: None,
            sub: "message",
            resp_goto: None,
        }
    }

    /// The collection, environment (production or not), variables and trust.
    pub fn set_scope(&mut self, scope: Scope, cx: &mut Context<Self>) {
        self.scopes = scope.scopes.clone();
        self.scope = scope;
        cx.notify();
    }

    /// The message the form describes (variables not yet resolved).
    pub fn spec(&self, cx: &gpui::App) -> MailSpec {
        let list = |e: &Entity<InputState>| rigel_model::kinds::split_addresses(&form::text(e, cx));
        MailSpec {
            connection: form::text(&self.connection, cx).trim().to_owned(),
            from: form::text(&self.from, cx).trim().to_owned(),
            to: list(&self.to),
            cc: list(&self.cc),
            bcc: list(&self.bcc),
            subject: form::text(&self.subject, cx),
            body: self.body.read(cx).text(),
            html: self.html,
            headers: headers_from_text(&form::text(&self.headers, cx)),
            attachments: form::text(&self.attachments, cx)
                .lines()
                .map(str::trim)
                .filter(|l| !l.is_empty())
                .map(str::to_owned)
                .collect(),
        }
    }

    /// Send the message.
    pub fn send(&mut self, cx: &mut Context<Self>) {
        if self.sending {
            return;
        }
        // A typed confirmation is good for one send attempt, whatever happens to it.
        let confirmed = std::mem::take(&mut self.confirmed);
        if !self.scope.trusted {
            self.fail("Restricted workspace: trust it to send mail.", cx);
            return;
        }
        let Some(root) = self.scope.root.clone() else {
            self.fail(
                "Open a project to send mail: the SMTP connection lives in it.",
                cx,
            );
            return;
        };
        let spec = resolve_spec(&self.spec(cx), &self.scopes);
        if let Some(e) = unresolved_error(&leftover_vars(&texts_of(&spec))) {
            self.fail(&e, cx);
            return;
        }
        if self.scope.production && !confirmed {
            self.confirming = true;
            self.status = Some(format!(
                "Production environment: type {} below to send",
                self.scope.env.clone().unwrap_or_default()
            ));
            cx.notify();
            return;
        }
        self.confirming = false;
        self.status = None;
        self.sending = true;
        self.outcome = Some(("Sending…".into(), Tone::Warn));
        self.resp_goto = Some("Sent");
        let summary = format!(
            "{} to {}",
            if spec.subject.is_empty() {
                "(no subject)"
            } else {
                &spec.subject
            },
            spec.to.join(", ")
        );
        self.sent.update(cx, |l, cx| {
            l.push(Line::new(Dir::Sent, spec.connection_name(), summary), cx)
        });
        let (scopes, env, production) = (
            self.scopes.clone(),
            self.scope.env.clone(),
            self.scope.production,
        );
        // Only a typed confirmation lifts the hub's production check.
        let allow_prod = production && confirmed;
        let job = runtime().spawn(send_job(root, spec, scopes, env, allow_prod, production));
        cx.spawn(async move |this, cx| {
            let r = job.await.unwrap_or_else(|e| Err(e.to_string()));
            this.update(cx, |t, cx| t.finish(r, cx)).ok();
        })
        .detach();
        cx.notify();
    }

    fn fail(&mut self, why: &str, cx: &mut Context<Self>) {
        self.status = Some(why.to_owned());
        cx.notify();
    }

    fn finish(&mut self, r: Result<serde_json::Value, String>, cx: &mut Context<Self>) {
        self.sending = false;
        let key = self.last.as_ref().map_or(1, |l| l.0 + 1);
        let line = match r {
            Ok(v) => {
                let n = v["accepted"].as_array().map_or(0, Vec::len);
                let rejected = v["rejected"].as_array().map_or(0, Vec::len);
                let text = format!(
                    "{}\nAccepted: {}\n{}Message-ID: <{}>",
                    v["reply"].as_str().unwrap_or(""),
                    v["accepted"]
                        .as_array()
                        .map(|a| a
                            .iter()
                            .filter_map(|x| x.as_str())
                            .collect::<Vec<_>>()
                            .join(", "))
                        .unwrap_or_default(),
                    if rejected > 0 {
                        format!("Rejected: {}\n", v["rejected"])
                    } else {
                        String::new()
                    },
                    v["messageId"].as_str().unwrap_or(""),
                );
                self.outcome = Some((format!("Sent to {n}"), Tone::Ok));
                let mut body = v.clone();
                body["kind"] = "mail".into();
                self.last = Some((key, body, format!("sent to {n} recipient(s)")));
                Line::info(text)
            }
            Err(e) => {
                self.outcome = Some(("Send failed".into(), Tone::Err));
                Line::error(e)
            }
        };
        self.sent.update(cx, |l, cx| l.push(line, cx));
        cx.notify();
    }

    /// The typed confirmation was accepted: send once.
    fn confirm_send(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let env = self.scope.env.clone().unwrap_or_default();
        if !super::connections::confirm_matches(&form::text(&self.confirm, cx), &env) {
            return;
        }
        form::set_text(&self.confirm, "", window, cx);
        self.confirming = false;
        self.confirmed = true;
        self.status = None;
        self.send(cx);
    }

    /// Type the production confirmation (tests).
    pub fn type_confirmation(&mut self, text: &str, window: &mut Window, cx: &mut Context<Self>) {
        form::set_text(&self.confirm, text, window, cx);
        self.confirm_send(window, cx);
    }

    /// The Sent log (tests and demos).
    pub fn sent_pane(&self) -> &Entity<LogPane> {
        &self.sent
    }

    fn confirm_box(&mut self, cx: &mut Context<Self>) -> Option<gpui::Div> {
        if !self.confirming {
            return None;
        }
        let p = pal(cx);
        let env = self.scope.env.clone().unwrap_or_default();
        let ok = super::connections::confirm_matches(&form::text(&self.confirm, cx), &env);
        Some(
            div()
                .flex()
                .flex_col()
                .gap(s(8.))
                .p(s(12.))
                .rounded(s(radius::M))
                .border_1()
                .border_color(p.c(p.err))
                .child(
                    div()
                        .text_size(s(font::M))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(p.c(p.err))
                        .child("Send mail from a production environment"),
                )
                .child(
                    div()
                        .text_size(s(font::S))
                        .text_color(p.c(p.muted))
                        .child(format!(
                            "This sends a real e-mail through {env}'s mail server. Type {env} to confirm."
                        )),
                )
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(s(8.))
                        .child(div().w(s(240.)).child(boxed(&self.confirm, p)))
                        .child(
                            button("mail-confirm-send", "Send", ok, p)
                                .when(!ok, |d| d.opacity(0.45))
                                .on_click(cx.listener(|t, _, w, cx| t.confirm_send(w, cx))),
                        )
                        .child(button("mail-confirm-cancel", "Cancel", false, p).on_click(
                            cx.listener(|t, _, _, cx| {
                                t.confirming = false;
                                t.status = None;
                                cx.notify();
                            }),
                        )),
                ),
        )
    }

    /// The Message sub-tab.
    fn message_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let confirm = self.confirm_box(cx);
        div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .children(confirm)
            .child(
                div()
                    .flex()
                    .gap(s(12.))
                    .child(cell("From", None, boxed(&self.from, p), p))
                    .child(cell("Cc", None, boxed(&self.cc, p), p))
                    .child(cell("Bcc", None, boxed(&self.bcc, p), p)),
            )
            .child(
                div()
                    .flex()
                    .gap(s(12.))
                    .child(cell("Subject", None, boxed(&self.subject, p), p))
                    .child(cell(
                        "Body",
                        Some(200.),
                        seg(
                            "mail-format",
                            &["Text", "HTML"],
                            usize::from(self.html),
                            p,
                            cx,
                            |t: &mut Self, ix, cx| {
                                t.html = ix == 1;
                                let lang = if t.html {
                                    Language::Html
                                } else {
                                    Language::Text
                                };
                                t.body.update(cx, |e, cx| e.set_language(lang, cx));
                                cx.notify();
                            },
                        ),
                        p,
                    )),
            )
            .child(field(
                "Message",
                payload_box(
                    "mail-body",
                    &self.body,
                    self.payload_h,
                    self.vh,
                    p,
                    cx,
                    |v: &mut Self, h| v.payload_h = h,
                ),
                p,
            ))
            .child(field("Headers", boxed(&self.headers, p), p))
            .child(field(
                "Attachments (one project path per line)",
                boxed(&self.attachments, p),
                p,
            ))
    }

    /// The Connection sub-tab: which saved connection to use, and a form for a new one.
    fn connection_tab(&mut self, cx: &mut Context<Self>) -> gpui::Div {
        let p = pal(cx);
        let root = self.scope.root.clone();
        let saved = root
            .as_deref()
            .map(conn_form::saved_smtp_connections)
            .unwrap_or_default();
        let mut names = div().flex().flex_wrap().gap(s(6.));
        for (ix, name) in saved.iter().enumerate() {
            let n = name.clone();
            names = names.child(
                button(("mail-conn", ix), name, false, p).on_click(cx.listener(
                    move |t, _, w, cx| {
                        form::set_text(&t.connection, &n, w, cx);
                    },
                )),
            );
        }
        let help = |t: &'static str| {
            div()
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(t)
        };
        let form = self.new_conn.view(p, cx);
        div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .child(field("Connection", boxed(&self.connection, p), p))
            .child(help(
                "The SMTP connection this message goes through (default: smtp). Its values come from the project; environments differ through {{variables}}.",
            ))
            .when(!saved.is_empty(), |d| {
                d.child(field("Saved SMTP connections", names, p))
            })
            .child(form)
    }

    /// Save the New connection form (`Save connection`).
    fn save_connection(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(root) = self.scope.root.clone() else {
            self.fail("Open a project first: connections are saved in it.", cx);
            return;
        };
        match self.new_conn.save(&root, window, cx) {
            Ok(name) => {
                form::set_text(&self.connection, &name, window, cx);
                self.status = Some(format!("Saved SMTP connection {name}."));
            }
            Err(e) => self.status = Some(e),
        }
        cx.notify();
    }
}

impl gpui::Render for MailView {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui::IntoElement {
        self.message_tab(cx)
    }
}

/// Build the sender (hub) for one send and run it. The password never leaves the hub.
async fn send_job(
    root: PathBuf,
    spec: MailSpec,
    scopes: VariableScopes,
    env: Option<String>,
    allow_prod_publish: bool,
    production: bool,
) -> Result<serde_json::Value, String> {
    use rigel_script::MessageService as _;
    let arg = rigel_engine::protocol::mail_arg(&spec, &root).await?;
    let (_, scope) = rigel_hubs::project_of(&root);
    // The same policy and `[hosts]` aliases a run applies (this screen only sends in a trusted
    // project).
    let loaded = crate::panels::safety::policy::effective(&root, true)
        .map_err(|e| format!("Policy error, mail not sent: {e}"))?;
    let aliases = {
        let (root, env) = (root.clone(), env.clone());
        tokio::task::spawn_blocking(move || {
            let ctx = rigel_model::project::context_for(&root).ok()?;
            let env = env?;
            let (e, _) = rigel_model::fs::environment_files(&ctx.env_dir)
                .ok()?
                .into_iter()
                .find(|(e, _)| e.name == env)?;
            Some(ctx.with_overlay(&e).unwrap_or(e).host_aliases())
        })
        .await
        .ok()
        .flatten()
        .unwrap_or_default()
    };
    let collection = root.file_name().map(|n| n.to_string_lossy().into_owned());
    let guard = (!loaded.policy.is_empty()).then(|| {
        crate::panels::safety::policy::guard(loaded.policy, env.clone(), collection, false)
    });
    let hub = rigel_hubs::MessageHub::new(root);
    if let Some(g) = guard {
        hub.set_guard(g);
    }
    hub.set_context(rigel_hubs::HubContext {
        vars: scopes,
        env_name: env,
        scope,
        store: Some(crate::panels::env::secrets::default_store()),
        production,
        // True only when the production confirmation was typed for this send.
        allow_prod_publish,
        aliases,
    });
    // The hub's own calls block on its runtime handle: run them on a blocking thread.
    tokio::task::spawn_blocking(move || hub.call(arg, std::time::Duration::from_secs(60)))
        .await
        .map_err(|e| e.to_string())?
}

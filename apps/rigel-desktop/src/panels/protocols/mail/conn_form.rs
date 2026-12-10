//! The "New SMTP connection" form: host, port, security, user name and the NAME of the
//! secret that holds the password. Self-contained so a connection picker (the sidebar's
//! "+ New connection" flow) can show [`ConnForm::view`] for the Mail kind without the Email
//! screen; [`smtp_table`] and [`save_smtp_connection`] are the pure parts (no UI).
//!
//! A connection has ONE set of values (project scope); environments differ through
//! `{{variables}}` in `host` and the like. The password is never typed here: the form takes
//! a secret name (`SMTP_PASSWORD`, read from the vault or `RIGEL_SECRET_SMTP_PASSWORD`) or a
//! `{{variable}}`, so the file can go to git.

use std::path::Path;

use gpui::prelude::*;
use gpui::{App, Context, Entity, Window, div};
use gpui_component::input::InputState;
use rigel_model::connection::{Family, valid_name};

use super::MailView;
use crate::panels::protocols::form::{self, boxed, button, cell, heading, seg_sized};
use crate::theme::{Palette, font, s};

/// What the form holds.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SmtpFields {
    /// File name of the connection (`smtp`, `staging-mail`).
    pub name: String,
    /// Server host (may be a `{{variable}}`).
    pub host: String,
    /// Port text; empty picks the usual one for the security.
    pub port: String,
    /// 0 none, 1 STARTTLS, 2 TLS.
    pub security: usize,
    /// Login name (empty: no login).
    pub username: String,
    /// Secret name or `{{variable}}` holding the password (empty: no password).
    pub password_secret: String,
}

/// The security choices, in the order of [`SmtpFields::security`].
pub const SECURITY: [(&str, &str); 3] =
    [("None", "none"), ("STARTTLS", "starttls"), ("TLS", "tls")];

fn is_secret_name(v: &str) -> bool {
    let mut cs = v.chars();
    matches!(cs.next(), Some(c) if c.is_ascii_uppercase())
        && cs.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// The connection file for `f`, or why it cannot be saved.
pub fn smtp_table(f: &SmtpFields) -> Result<toml::Table, String> {
    let host = f.host.trim();
    if host.is_empty() {
        return Err("Enter the mail server's host.".into());
    }
    let mut t = toml::Table::new();
    t.insert("kind".into(), "smtp".into());
    t.insert("host".into(), host.into());
    let port = f.port.trim();
    if !port.is_empty() {
        let p: u16 = port
            .parse()
            .ok()
            .filter(|p| *p > 0)
            .ok_or("The port must be a number from 1 to 65535.")?;
        t.insert("port".into(), i64::from(p).into());
    }
    let security = SECURITY.get(f.security).map_or("none", |s| s.1);
    t.insert("security".into(), security.into());
    let user = f.username.trim();
    if !user.is_empty() {
        t.insert("username".into(), user.into());
    }
    let secret = f.password_secret.trim();
    if !secret.is_empty() {
        if secret.starts_with("{{") && secret.ends_with("}}") {
            t.insert("password".into(), secret.into());
        } else if is_secret_name(secret) {
            t.insert("password_var".into(), secret.into());
        } else {
            return Err(
                "Enter the NAME of the secret that holds the password (for example \
                 SMTP_PASSWORD), not the password itself. Rigel never saves passwords in files."
                    .into(),
            );
        }
    }
    rigel_model::connection::check_save(&t)?;
    Ok(t)
}

/// Write `connections/messaging/<name>.toml` of the project at `root` (refuses an existing
/// name, a bad name and credentials). Returns the connection name.
pub fn save_smtp_connection(root: &Path, f: &SmtpFields) -> Result<String, String> {
    let name = if f.name.trim().is_empty() {
        "smtp"
    } else {
        f.name.trim()
    };
    if !valid_name(name) {
        return Err("The connection name may not contain / \\ : or start with a dot.".into());
    }
    let t = smtp_table(f)?;
    let (dir, _) = rigel_hubs::project_of(root);
    rigel_model::connection::save(&dir, Family::Messaging, name, &t, true)?;
    Ok(name.to_owned())
}

/// Names of the project's saved SMTP connections.
pub fn saved_smtp_connections(root: &Path) -> Vec<String> {
    let (dir, _) = rigel_hubs::project_of(root);
    rigel_model::connection::list(&dir, Family::Messaging)
        .into_iter()
        .filter(|c| c.kind == "smtp")
        .map(|c| c.name)
        .collect()
}

/// The form's inputs.
pub struct ConnForm {
    name: Entity<InputState>,
    host: Entity<InputState>,
    port: Entity<InputState>,
    username: Entity<InputState>,
    password_secret: Entity<InputState>,
    security: usize,
}

impl ConnForm {
    /// An empty form.
    pub fn new<V: 'static>(window: &mut Window, cx: &mut Context<V>) -> Self {
        Self {
            name: form::input(window, cx, "smtp", ""),
            host: form::input(window, cx, "smtp.example.test or {{smtp_host}}", ""),
            port: form::input(window, cx, "587", ""),
            username: form::input(window, cx, "login (optional)", ""),
            password_secret: form::input(window, cx, "SMTP_PASSWORD", ""),
            security: 1,
        }
    }

    /// What is typed now.
    pub fn fields(&self, cx: &App) -> SmtpFields {
        SmtpFields {
            name: form::text(&self.name, cx),
            host: form::text(&self.host, cx),
            port: form::text(&self.port, cx),
            security: self.security,
            username: form::text(&self.username, cx),
            password_secret: form::text(&self.password_secret, cx),
        }
    }

    /// Save into the project and clear the form; returns the connection name.
    pub fn save(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<String, String> {
        let name = save_smtp_connection(root, &self.fields(cx))?;
        for e in [
            &self.name,
            &self.host,
            &self.port,
            &self.username,
            &self.password_secret,
        ] {
            form::set_text(e, "", window, cx);
        }
        Ok(name)
    }

    /// The form, laid out for a vertical page. Clicks call back into the Email screen.
    pub fn view(&self, p: Palette, cx: &mut Context<MailView>) -> gpui::Div {
        let help = |t: &'static str| {
            div()
                .text_size(s(font::XS))
                .text_color(p.c(p.faint))
                .child(t)
        };
        div()
            .flex()
            .flex_col()
            .gap(s(10.))
            .mt(s(8.))
            .pt(s(12.))
            .border_t_1()
            .border_color(p.c(p.border))
            .child(heading("New SMTP connection", p))
            .child(
                div()
                    .flex()
                    .gap(s(12.))
                    .child(cell("Name", Some(180.), boxed(&self.name, p), p))
                    .child(cell("Host", None, boxed(&self.host, p), p))
                    .child(cell("Port", Some(90.), boxed(&self.port, p), p)),
            )
            .child(
                div()
                    .flex()
                    .gap(s(12.))
                    .child(cell(
                        "Security",
                        Some(260.),
                        seg_sized(
                            "mail-security",
                            &SECURITY.map(|s| s.0),
                            self.security,
                            form::CTRL_H - 2.0,
                            p,
                            cx,
                            |t: &mut MailView, ix, cx| {
                                t.new_conn.security = ix;
                                cx.notify();
                            },
                        ),
                        p,
                    ))
                    .child(cell("User name", None, boxed(&self.username, p), p))
                    .child(cell(
                        "Password secret",
                        None,
                        boxed(&self.password_secret, p),
                        p,
                    )),
            )
            .child(help(
                "Port left empty: 25, 587 (STARTTLS) or 465 (TLS). The password is read from the secret with that name (the project's secrets, or RIGEL_SECRET_<NAME>); it is never written to the file.",
            ))
            .child(div().flex().child(
                button("mail-save-conn", "Save connection", true, p)
                    .on_click(cx.listener(|t, _, w, cx| t.save_connection(w, cx))),
            ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fields() -> SmtpFields {
        SmtpFields {
            host: "{{smtp_host}}".into(),
            security: 1,
            username: "mailer".into(),
            password_secret: "SMTP_PASSWORD".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_secret_name_becomes_password_var_and_a_variable_stays_a_reference() {
        let t = smtp_table(&fields()).unwrap();
        assert_eq!(t["kind"].as_str(), Some("smtp"));
        assert_eq!(t["security"].as_str(), Some("starttls"));
        assert_eq!(t["password_var"].as_str(), Some("SMTP_PASSWORD"));
        assert!(!t.contains_key("password") && !t.contains_key("port"));
        let mut f = fields();
        f.password_secret = "{{SMTP_PASSWORD}}".into();
        f.port = "2525".into();
        let t = smtp_table(&f).unwrap();
        assert_eq!(t["password"].as_str(), Some("{{SMTP_PASSWORD}}"));
        assert_eq!(t["port"].as_integer(), Some(2525));
    }

    #[test]
    fn a_typed_password_is_refused_not_saved() {
        for typed in ["hunter2", "my password", "p@ss", "Secret1"] {
            let mut f = fields();
            f.password_secret = typed.into();
            let e = smtp_table(&f).unwrap_err();
            assert!(e.contains("NAME of the secret"), "{typed}: {e}");
            assert!(!e.contains(typed), "the error must not echo it: {e}");
        }
    }

    #[test]
    fn bad_ports_and_missing_hosts_are_explained() {
        let mut f = fields();
        f.port = "99999".into();
        assert!(smtp_table(&f).unwrap_err().contains("65535"));
        f.port = String::new();
        f.host = "  ".into();
        assert!(smtp_table(&f).unwrap_err().contains("host"));
    }

    #[test]
    fn saving_writes_the_project_file_once_and_never_a_password() {
        let dir = tempfile::tempdir().unwrap();
        let name = save_smtp_connection(dir.path(), &fields()).unwrap();
        assert_eq!(name, "smtp");
        let text =
            std::fs::read_to_string(dir.path().join("connections/messaging/smtp.toml")).unwrap();
        assert!(text.contains("password_var = \"SMTP_PASSWORD\""), "{text}");
        assert!(text.contains("host = \"{{smtp_host}}\""), "{text}");
        assert!(!text.contains("[env."), "one set of values: {text}");
        assert_eq!(saved_smtp_connections(dir.path()), vec!["smtp".to_owned()]);
        let again = save_smtp_connection(dir.path(), &fields()).unwrap_err();
        assert!(again.contains("already exists"), "{again}");
        let mut f = fields();
        f.name = "../x".into();
        assert!(save_smtp_connection(dir.path(), &f).is_err());
    }
}

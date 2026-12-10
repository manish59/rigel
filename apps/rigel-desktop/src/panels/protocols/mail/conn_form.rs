//! The "New SMTP connection" form: host, port, security, user name and the NAME of the
//! secret that holds the password. Self-contained so a connection picker (the sidebar's
//! "+ New connection" flow) can show [`ConnForm::view`] for the Mail kind without the Email
//! screen; [`smtp_table`] and [`save_smtp_connection`] are the pure parts (no UI).
//!
//! A connection has ONE set of values (project scope); environments differ through
//! `{{variables}}` in `host` and the like. The password is a hidden field: what is typed goes
//! to the project vault under `SMTP_<CONNECTION>_PASSWORD` and the file only gets
//! `password_var = "<that name>"`, so the file can go to git. A `{{variable}}` typed instead
//! is written as it is.

use std::path::Path;

use gpui::prelude::*;
use gpui::{App, Context, Entity, Window, div};
use gpui_component::input::InputState;
use rigel_model::connection::{Family, valid_name};
use rigel_secrets::{SecretKey, SecretStore};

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
    /// The password to keep in the vault, or a `{{variable}}` (empty: no password).
    pub password: String,
}

/// The security choices, in the order of [`SmtpFields::security`].
pub const SECURITY: [(&str, &str); 3] =
    [("None", "none"), ("STARTTLS", "starttls"), ("TLS", "tls")];

fn is_reference(v: &str) -> bool {
    v.starts_with("{{") && v.ends_with("}}")
}

/// The vault name for the password of connection `name`: `SMTP_<NAME>_PASSWORD`.
pub fn password_secret_name(name: &str) -> String {
    let n: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() {
                c.to_ascii_uppercase()
            } else {
                '_'
            }
        })
        .collect();
    format!("SMTP_{n}_PASSWORD")
}

fn connection_name(f: &SmtpFields) -> &str {
    if f.name.trim().is_empty() {
        "smtp"
    } else {
        f.name.trim()
    }
}

/// The password to put in the vault (not a `{{variable}}`), if one was typed.
fn typed_password(f: &SmtpFields) -> Option<&str> {
    Some(f.password.as_str()).filter(|p| !p.is_empty() && !is_reference(p.trim()))
}

/// The connection file for `f`, or why it cannot be saved. A typed password appears only as
/// `password_var` (the vault name); its value is never in the table.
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
    if typed_password(f).is_some() {
        t.insert(
            "password_var".into(),
            password_secret_name(connection_name(f)).into(),
        );
    } else if is_reference(f.password.trim()) {
        t.insert("password".into(), f.password.trim().into());
    }
    rigel_model::connection::check_save(&t)?;
    Ok(t)
}

/// Write `connections/messaging/<name>.toml` of the project at `root` (refuses an existing
/// name and a bad name) and keep a typed password in the vault. Returns the connection name.
pub fn save_smtp_connection(
    root: &Path,
    f: &SmtpFields,
    store: &dyn SecretStore,
) -> Result<String, String> {
    let name = connection_name(f);
    if !valid_name(name) {
        return Err("The connection name may not contain / \\ : or start with a dot.".into());
    }
    let t = smtp_table(f)?;
    let (dir, scope) = rigel_hubs::project_of(root);
    if rigel_model::connection::list(&dir, Family::Messaging)
        .iter()
        .any(|c| c.name == name)
    {
        return Err(format!("A connection named `{name}` already exists"));
    }
    let key =
        typed_password(f).map(|pw| (SecretKey::new(&scope, None, password_secret_name(name)), pw));
    if let Some((key, pw)) = &key {
        store
            .set(key, pw)
            .map_err(|e| format!("could not save the password: {e}"))?;
    }
    match rigel_model::connection::save(&dir, Family::Messaging, name, &t, true) {
        Ok(_) => Ok(name.to_owned()),
        Err(e) => {
            if let Some((key, _)) = &key {
                let _ = store.delete(key);
            }
            Err(e)
        }
    }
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
    password: Entity<InputState>,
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
            password: form::secret(window, cx, "password (kept in the project vault)"),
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
            password: form::text(&self.password, cx),
        }
    }

    /// Save into the project and clear the form; returns the connection name.
    pub fn save(
        &mut self,
        root: &Path,
        window: &mut Window,
        cx: &mut App,
    ) -> Result<String, String> {
        let store = crate::panels::env::secrets::default_store();
        let name = save_smtp_connection(root, &self.fields(cx), store.as_ref())?;
        for e in [
            &self.name,
            &self.host,
            &self.port,
            &self.username,
            &self.password,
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
                        "Password",
                        None,
                        boxed(&self.password, p),
                        p,
                    )),
            )
            .child(help(
                "Port left empty: 25, 587 (STARTTLS) or 465 (TLS). The password is kept in the project vault (as SMTP_<NAME>_PASSWORD) and never written to the file; type {{variable}} to use a variable instead.",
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
            password: "hunter2".into(),
            ..Default::default()
        }
    }

    #[test]
    fn a_typed_password_goes_to_the_vault_name_and_a_variable_stays_a_reference() {
        let t = smtp_table(&fields()).unwrap();
        assert_eq!(t["kind"].as_str(), Some("smtp"));
        assert_eq!(t["security"].as_str(), Some("starttls"));
        assert_eq!(t["password_var"].as_str(), Some("SMTP_SMTP_PASSWORD"));
        assert!(!t.contains_key("password") && !t.contains_key("port"));
        assert!(!format!("{t:?}").contains("hunter2"));
        let mut f = fields();
        f.password = "{{SMTP_PASSWORD}}".into();
        f.port = "2525".into();
        let t = smtp_table(&f).unwrap();
        assert_eq!(t["password"].as_str(), Some("{{SMTP_PASSWORD}}"));
        assert_eq!(t["port"].as_integer(), Some(2525));
        assert_eq!(
            password_secret_name("staging-mail"),
            "SMTP_STAGING_MAIL_PASSWORD"
        );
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
    fn saving_keeps_the_password_in_the_vault_and_never_in_the_file() {
        let dir = tempfile::tempdir().unwrap();
        let store = rigel_secrets::MemoryStore::new();
        let mut f = fields();
        f.name = "staging-mail".into();
        let name = save_smtp_connection(dir.path(), &f, &store).unwrap();
        assert_eq!(name, "staging-mail");
        let text =
            std::fs::read_to_string(dir.path().join("connections/messaging/staging-mail.toml"))
                .unwrap();
        assert!(
            text.contains("password_var = \"SMTP_STAGING_MAIL_PASSWORD\""),
            "{text}"
        );
        assert!(!text.contains("hunter2"), "{text}");
        assert!(text.contains("host = \"{{smtp_host}}\""), "{text}");
        assert!(!text.contains("[env."), "one set of values: {text}");
        let (_, scope) = rigel_hubs::project_of(dir.path());
        let key = SecretKey::new(&scope, None, "SMTP_STAGING_MAIL_PASSWORD");
        assert_eq!(store.get(&key).unwrap().as_deref(), Some("hunter2"));
        assert_eq!(
            saved_smtp_connections(dir.path()),
            vec!["staging-mail".to_owned()]
        );
        // A second save under the same name is refused and leaves the vault alone.
        let mut g = f.clone();
        g.password = "other".into();
        let again = save_smtp_connection(dir.path(), &g, &store).unwrap_err();
        assert!(
            again.contains("already exists") && !again.contains("other"),
            "{again}"
        );
        assert_eq!(store.get(&key).unwrap().as_deref(), Some("hunter2"));
        f.name = "../x".into();
        assert!(save_smtp_connection(dir.path(), &f, &store).is_err());
    }
}

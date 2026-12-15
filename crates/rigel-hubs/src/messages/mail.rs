//! `pm.mail.send` and `[mail]` items: send one e-mail through a named SMTP connection
//! (`messaging/<name>.toml`, `kind = "smtp"`).
//!
//! ```toml
//! # connections/messaging/smtp.toml
//! kind = "smtp"
//! host = "{{smtp_host}}"
//! port = 587
//! security = "starttls"        # none | starttls | tls
//! username = "mailer"
//! password_var = "SMTP_PASSWORD"   # or password = "{{SMTP_PASSWORD}}"
//! from = "Rigel <rigel@example.test>"   # optional default sender
//! ```
//!
//! The same rules as publishing apply: a production environment refuses to send unless the
//! run allows it, every send goes through the policy guard, and `allow_publish = false`
//! turns sending off for the connection. Passwords never appear in a result or an error.

use std::time::Duration;

use anyhow::{Context, Result, anyhow, bail};
use base64::Engine as _;
use rigel_messaging::smtp::{self, Attachment, Email, Security, SmtpConfig};
use serde_json::{Value, json};

use rigel_model::kinds::split_addresses;

use super::MessageHub;

fn addresses(arg: &Value, key: &str) -> Vec<String> {
    match arg.get(key) {
        Some(Value::String(s)) => split_addresses(s),
        Some(Value::Array(a)) => a
            .iter()
            .filter_map(Value::as_str)
            .flat_map(split_addresses)
            .collect(),
        _ => vec![],
    }
}

fn text(arg: &Value, key: &str) -> Option<String> {
    arg.get(key).and_then(Value::as_str).map(str::to_owned)
}

fn headers(arg: &Value) -> Vec<(String, String)> {
    let one = |v: &Value| match v {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    match arg.get("headers") {
        Some(Value::Object(m)) => m.iter().map(|(k, v)| (k.clone(), one(v))).collect(),
        // `[{key, value, enabled}]`, as saved on an item.
        Some(Value::Array(a)) => a
            .iter()
            .filter(|h| h.get("enabled").and_then(Value::as_bool).unwrap_or(true))
            .filter_map(|h| {
                let k = h.get("key").and_then(Value::as_str)?;
                (!k.is_empty()).then(|| (k.to_owned(), h.get("value").map(one).unwrap_or_default()))
            })
            .collect(),
        _ => vec![],
    }
}

/// `{filename, contentType?, content? | base64?}` entries, as the item runner and scripts send.
fn attachments(arg: &Value) -> Result<Vec<Attachment>> {
    let Some(Value::Array(list)) = arg.get("attachments") else {
        return Ok(vec![]);
    };
    list.iter()
        .map(|a| {
            let filename = a
                .get("filename")
                .and_then(Value::as_str)
                .filter(|f| !f.trim().is_empty())
                .context("each attachment needs a `filename`")?
                .to_owned();
            let data = match (a.get("base64"), a.get("content")) {
                (Some(Value::String(b)), _) => base64::engine::general_purpose::STANDARD
                    .decode(b.trim())
                    .map_err(|_| {
                        anyhow!("attachment `{filename}`: `base64` is not valid base64")
                    })?,
                (_, Some(Value::String(c))) => c.clone().into_bytes(),
                (_, Some(other)) if !other.is_null() => other.to_string().into_bytes(),
                _ => bail!("attachment `{filename}` has no `content` or `base64`"),
            };
            Ok(Attachment {
                filename,
                content_type: text(a, "contentType").unwrap_or_default(),
                data,
            })
        })
        .collect()
}

impl MessageHub {
    /// Run `{op: "mail", connection?, from?, to, cc?, bcc?, subject, text?, html?, headers?,
    /// attachments?}` within `remaining`.
    pub(super) async fn send_mail(&self, arg: &Value, remaining: Duration) -> Result<Value> {
        let name = text(arg, "connection")
            .filter(|c| !c.is_empty())
            .or_else(|| text(arg, "profile").filter(|c| !c.is_empty()))
            .unwrap_or_else(|| "smtp".to_owned());
        let (conn, t) = self.settings("smtp", &name, arg).await?;
        if t.get("allow_publish").and_then(toml::Value::as_bool) == Some(false) {
            bail!(
                "sending is not allowed on the `{name}` connection (`allow_publish = false`); \
                 remove that line to let tests send mail"
            );
        }
        // A `{{` left after filling in variables means a variable is unset. Only the raw file
        // value is checked, so a real password that contains `{{` (from `password_var`) is
        // fine, and the message never prints a value (it may be a secret).
        let value = |k: &str| {
            let v = super::s(&t, k).unwrap_or_default();
            let raw = conn
                .table
                .get(k)
                .and_then(toml::Value::as_str)
                .unwrap_or("");
            if raw.contains("{{") && v.contains("{{") {
                Err(anyhow!(
                    "connection `{name}`: `{k}` uses a variable that is not set"
                ))
            } else {
                Ok(v)
            }
        };
        let host = value("host")?;
        if host.trim().is_empty() {
            bail!("connection `{name}` has no `host`");
        }
        let security_text = value("security")?;
        let security = Security::parse(&security_text).with_context(|| {
            format!("connection `{name}`: security `{security_text}` must be none, starttls or tls")
        })?;
        let port = t
            .get("port")
            .and_then(toml::Value::as_integer)
            .and_then(|p| u16::try_from(p).ok())
            .unwrap_or(match security {
                Security::Tls => 465,
                Security::StartTls => 587,
                Security::None => 25,
            });
        let username = Some(value("username")?).filter(|u| !u.is_empty());
        // `password_var` fills `password`; `password = "{{VAR}}"` was interpolated above.
        let password = Some(value("password")?).filter(|p| !p.is_empty());

        let connect_host = self
            .context()
            .aliases
            .lookup(&host)
            .map(|ip| ip.to_string());
        let mut cfg = SmtpConfig::new(host, port);
        cfg.connect_host = connect_host;
        cfg.security = security;
        cfg.username = username;
        cfg.password = password;
        cfg.tls.insecure = t.get("insecure").and_then(toml::Value::as_bool) == Some(true);
        cfg.timeout = remaining
            .min(Duration::from_secs(30))
            .max(Duration::from_secs(1));
        if let Some(h) = Some(value("helo")?).filter(|h| !h.is_empty()) {
            cfg.helo = h;
        }

        let email = Email {
            from: text(arg, "from")
                .filter(|f| !f.trim().is_empty())
                .or_else(|| super::s(&t, "from"))
                .unwrap_or_default(),
            to: addresses(arg, "to"),
            cc: addresses(arg, "cc"),
            bcc: addresses(arg, "bcc"),
            subject: text(arg, "subject").unwrap_or_default(),
            text: text(arg, "text"),
            html: text(arg, "html"),
            headers: headers(arg),
            attachments: attachments(arg)?,
        };
        if email.from.trim().is_empty() {
            bail!("the message has no sender: set `from` (or `from` in the `{name}` connection)");
        }
        // Validate before anything leaves the machine (and before asking about production).
        email.build().map_err(|e| anyhow!("{e}"))?;

        self.check_production(&conn)?;
        if let Some(g) = self.guard.get() {
            let url = format!("smtp://{}:{}/", cfg.host, cfg.port);
            g.check_op("publish", &url)
                .map_err(|e| anyhow!("sending mail refused by policy: {e}"))?;
        }
        let receipt = tokio::time::timeout(remaining, smtp::send(&cfg, &email))
            .await
            .map_err(|_| anyhow!("sending mail through `{name}` timed out"))?
            .map_err(|e| anyhow!("mail via `{name}` ({}:{}): {e}", cfg.host, cfg.port))?;
        Ok(json!({
            "accepted": receipt.accepted,
            "rejected": receipt.rejected.iter()
                .map(|(a, r)| json!({"address": a, "reply": r}))
                .collect::<Vec<_>>(),
            "messageId": receipt.message_id,
            "reply": receipt.reply,
            "size": receipt.size,
            "connection": name,
        }))
    }
}

#[cfg(test)]
mod tests;

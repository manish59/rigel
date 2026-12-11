//! Which actions change data: the classification behind the agent-write approval.
//!
//! An agent's data-changing action needs a person's OK (MCP elicitation, or the
//! `--allow-agent-writes` flag a person sets). This module only decides *what counts as a
//! write*; it reads the resolved request, never a body or a secret.

use rigel_model::{Request, RequestKind};

use crate::policy::is_mutating;

/// One data-changing action, described for the approval prompt (no body, no query string,
/// no credentials).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WriteAction {
    /// What will happen, e.g. `POST api.example.com/orders`.
    pub what: String,
}

/// `METHOD host/path` for an absolute URL: user info, query and fragment are dropped.
pub fn describe_http(method: &str, url: &str) -> String {
    let method = method.trim().to_ascii_uppercase();
    match url::Url::parse(url) {
        Ok(u) => {
            let host = u.host_str().unwrap_or("(unknown host)");
            let port = u.port().map(|p| format!(":{p}")).unwrap_or_default();
            format!("{method} {host}{port}{}", u.path())
        }
        Err(_) => format!("{method} (unparsable URL)"),
    }
}

/// True when an HTTP method changes data (anything but GET, HEAD, OPTIONS; empty is GET).
pub fn http_is_write(method: &str) -> bool {
    let m = method.trim();
    !m.is_empty() && is_mutating(m)
}

/// Does a send reported to the run guard change data? The guard sees HTTP methods, the
/// pseudo-method `PUBLISH` (message and mail publishes) and the item kind name for non-HTTP
/// items (`DB`, `KAFKA`, ...); those items are classified up front (see [`write_of`]), so
/// here only HTTP writes and publishes count (a script's own sends included).
pub fn guard_send_is_write(method: &str) -> bool {
    const KINDS: [&str; 10] = [
        "DB",
        "MESSAGE",
        "KAFKA",
        "MAIL",
        "GRPC",
        "WEBSOCKET",
        "SOCKETIO",
        "SSE",
        "GRAPHQL-WS",
        "MANUAL",
    ];
    let m = method.trim().to_ascii_uppercase();
    !KINDS.contains(&m.as_str()) && http_is_write(&m)
}

/// The write `req` would perform, if any. `method` and `url` are the item's resolved HTTP
/// method and URL (ignored for other kinds). Unknown shapes count as writes (fail closed).
pub fn write_of(req: &Request, method: &str, url: &str) -> Option<WriteAction> {
    let what = match req.kind {
        RequestKind::Http | RequestKind::Graphql => {
            http_is_write(method).then(|| describe_http(method, url))?
        }
        RequestKind::Db => {
            let d = req.db.as_ref()?;
            let write = rigel_db::classify(&d.sql, rigel_db::Dialect::Generic).is_write();
            write.then(|| {
                format!(
                    "database write on connection `{}`",
                    if d.connection.is_empty() {
                        "(default)"
                    } else {
                        &d.connection
                    }
                )
            })?
        }
        RequestKind::Message => {
            let m = req.message.as_ref()?;
            m.publish
                .is_some()
                .then(|| format!("publish a message to {}", m.source))?
        }
        RequestKind::Kafka => {
            let k = req.kafka.as_ref()?;
            k.consume
                .is_none()
                .then(|| format!("produce a Kafka record to topic `{}`", k.topic))?
        }
        RequestKind::Mail => "send an e-mail".to_owned(),
        RequestKind::Grpc => "gRPC call".to_owned(),
        RequestKind::Websocket | RequestKind::Socketio => "send WebSocket messages".to_owned(),
        RequestKind::Sse | RequestKind::GraphqlWs | RequestKind::Manual => return None,
    };
    Some(WriteAction { what })
}

/// The approval prompt for a set of writes: counts, up to five distinct actions, the
/// environment and who asked. Never a body or secret.
pub fn prompt(actions: &[WriteAction], env: Option<&str>, client: &str, scope: &str) -> String {
    let mut distinct: Vec<(&str, usize)> = Vec::new();
    for a in actions {
        match distinct.iter_mut().find(|(w, _)| *w == a.what) {
            Some((_, n)) => *n += 1,
            None => distinct.push((&a.what, 1)),
        }
    }
    let shown: Vec<String> = distinct
        .iter()
        .take(5)
        .map(|(w, n)| {
            if *n > 1 {
                format!("{w} (x{n})")
            } else {
                (*w).to_owned()
            }
        })
        .collect();
    let more = distinct.len().saturating_sub(5);
    let list = shown.join("; ");
    let more = if more > 0 {
        format!("; and {more} more")
    } else {
        String::new()
    };
    format!(
        "Allow the agent ({client}) to change data in environment `{}`? {scope} contains {} \
         write action(s): {list}{more}. Nothing is sent until you approve.",
        env.unwrap_or("none"),
        actions.len()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn http_methods_classified() {
        assert!(!http_is_write("get"));
        assert!(!http_is_write(""));
        assert!(!http_is_write("OPTIONS"));
        assert!(http_is_write("post"));
        assert!(http_is_write("DELETE"));
    }

    #[test]
    fn description_has_no_query_or_userinfo() {
        let d = describe_http(
            "post",
            "https://u:p@api.example.com:8443/orders?token=abc#x",
        );
        assert_eq!(d, "POST api.example.com:8443/orders");
    }

    #[test]
    fn read_only_http_is_not_a_write() {
        let r = Request::new("a", "GET", "http://h/x");
        assert!(write_of(&r, "GET", "http://h/x").is_none());
        let r = Request::new("a", "POST", "http://h/x");
        assert_eq!(write_of(&r, "POST", "http://h/x").unwrap().what, "POST h/x");
    }
}

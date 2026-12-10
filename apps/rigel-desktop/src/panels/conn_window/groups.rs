//! The groups of the Connections window, by what a test uses a connection for: their
//! plain-English wording and the short script example each one shows.

use rigel_model::connection::Family;

use super::list::{Folder, Row};

/// What a connection is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Group {
    /// `databases/`.
    Databases,
    /// `messaging/`.
    Messaging,
    /// `storage/`.
    Storage,
    /// `observability/`.
    Logs,
    /// `browser.toml`.
    Browser,
}

impl Group {
    /// The groups, in window order.
    pub const ALL: [Group; 5] = [
        Group::Databases,
        Group::Messaging,
        Group::Storage,
        Group::Logs,
        Group::Browser,
    ];

    /// The group of a grid row's folder.
    pub fn of(folder: Folder) -> Group {
        match folder {
            Folder::Databases => Group::Databases,
            Folder::Service(Family::Messaging) => Group::Messaging,
            Folder::Service(Family::Storage) => Group::Storage,
            Folder::Service(Family::Observability) => Group::Logs,
        }
    }

    /// Short key used in element ids (`conn-new-<key>`).
    pub fn key(self) -> &'static str {
        match self {
            Group::Databases => "db",
            Group::Messaging => "msg",
            Group::Storage => "s",
            Group::Logs => "o",
            Group::Browser => "b",
        }
    }

    /// Section title.
    pub fn title(self) -> &'static str {
        match self {
            Group::Databases => "Databases",
            Group::Messaging => "Messaging",
            Group::Storage => "Storage",
            Group::Logs => "Logs & traces",
            Group::Browser => "Browser",
        }
    }

    /// The icon of the kind's card.
    pub fn icon(self) -> &'static str {
        match self {
            Group::Databases => "database",
            Group::Messaging => "radio",
            Group::Storage => "package",
            Group::Logs => "list-tree",
            Group::Browser => "globe",
        }
    }

    /// One short line for the compact picker.
    pub fn short(self) -> &'static str {
        match self {
            Group::Databases => "Query what your app saved",
            Group::Messaging => "Send or wait for messages",
            Group::Storage => "Check the files your app uploads",
            Group::Logs => "Check logs and traces from a test",
            Group::Browser => "Drive a browser as a test step",
        }
    }

    /// One plain line: what a test uses it for, then the products it covers.
    pub fn purpose(self) -> &'static str {
        match self {
            Group::Databases => {
                "Check what your app saved: query its database after a request. PostgreSQL, \
                 MySQL, SQL Server, SQLite, MongoDB, Redis or DynamoDB."
            }
            Group::Messaging => {
                "Send or wait for the messages your app publishes. Kafka, RabbitMQ (AMQP), \
                 MQTT, NATS or Redis."
            }
            Group::Storage => {
                "Check the files your app uploads. S3, MinIO, R2 or Google Cloud Storage."
            }
            Group::Logs => {
                "Check what your app logged or traced during a test. Loki, Elasticsearch, \
                 OpenSearch, Jaeger or Tempo."
            }
            Group::Browser => {
                "Drive a browser as a step in a test: open a page, click, type, check."
            }
        }
    }
}

/// The short script a test uses `group` with, naming its first connection in `rows` (or a
/// placeholder). Only `pm.*` calls that exist in the script API; `None` for groups without
/// an example here (databases and messaging have their own windows' examples).
pub fn snippet(group: Group, rows: &[Row]) -> Option<String> {
    let first = |pred: &dyn Fn(&Row) -> bool| {
        rows.iter()
            .find(|r| Group::of(r.folder) == group && r.problem.is_none() && pred(r))
    };
    Some(match group {
        Group::Databases | Group::Messaging => return None,
        Group::Storage => {
            let name = first(&|_| true).map_or("files", |r| r.name.as_str());
            format!(
                "const file = await pm.storage.get(\"{name}\", \"uploads\", \"avatars/42.png\");\n\
                 pm.expect(file.size).to.be.above(0);"
            )
        }
        Group::Logs => {
            let logs =
                first(&|r| matches!(r.kind.as_str(), "loki" | "elasticsearch" | "opensearch"));
            let traces = first(&|r| matches!(r.kind.as_str(), "jaeger" | "tempo"));
            let log_name = logs.map_or("logs", |r| r.name.as_str());
            // Loki needs a LogQL selector; the others search every line.
            let log_line = if logs.is_none_or(|r| r.kind == "loki") {
                format!(
                    "await pm.logs.expectLine(\"{log_name}\", {{ query: '{{app=\"api\"}}', contains: \"order created\" }});"
                )
            } else {
                format!(
                    "await pm.logs.expectLine(\"{log_name}\", {{ contains: \"order created\" }});"
                )
            };
            let trace_name = traces.map_or("traces", |r| r.name.as_str());
            format!(
                "{log_line}\nawait pm.traces.expectSpan(\"{trace_name}\", {{ service: \"api\", traceId: \"current\" }});"
            )
        }
        Group::Browser => "await pm.browser.open(\"http://localhost:3000/login\");\n\
                           await pm.browser.fill(\"#email\", \"test@example.com\");\n\
                           await pm.browser.click(\"button[type=submit]\");\n\
                           await pm.browser.waitFor(\"/dashboard\");"
            .to_owned(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(folder: Folder, name: &str, kind: &str) -> Row {
        Row {
            name: name.into(),
            folder,
            kind: kind.into(),
            endpoint: String::new(),
            cells: Vec::new(),
            problem: None,
        }
    }

    /// Every `pm.<area>.<method>(` an example uses exists in the script API.
    #[test]
    fn examples_use_only_real_script_methods() {
        let api = include_str!("../../../../../crates/rigel-script/src/extras.js");
        let sets = [
            vec![],
            vec![
                row(Folder::Service(Family::Storage), "uploads-s3", "s3"),
                row(
                    Folder::Service(Family::Observability),
                    "es",
                    "elasticsearch",
                ),
                row(Folder::Service(Family::Observability), "jg", "jaeger"),
            ],
        ];
        for rows in &sets {
            for g in [Group::Storage, Group::Logs, Group::Browser] {
                let text = snippet(g, rows).unwrap();
                let mut calls = 0;
                for part in text.split("pm.").skip(1) {
                    let call: String = part
                        .chars()
                        .take_while(|c| c.is_alphanumeric() || *c == '.')
                        .collect();
                    let Some((area, method)) = call.split_once('.') else {
                        continue;
                    };
                    if area == "expect" {
                        continue;
                    }
                    calls += 1;
                    assert!(
                        api.contains(&format!("const {area} = {{")),
                        "pm.{area} in {text}"
                    );
                    assert!(
                        api.contains(&format!("    {method}: (")),
                        "pm.{area}.{method} in {text}"
                    );
                }
                assert!(calls > 0, "{text}");
            }
        }
        // The examples name the group's own connections.
        let s = snippet(Group::Storage, &sets[1]).unwrap();
        assert!(s.contains("\"uploads-s3\""), "{s}");
        let o = snippet(Group::Logs, &sets[1]).unwrap();
        assert!(
            o.contains("expectLine(\"es\"") && o.contains("expectSpan(\"jg\""),
            "{o}"
        );
        // Loki needs a LogQL selector; Elasticsearch does not.
        assert!(!o.contains("query:"), "{o}");
        assert!(
            snippet(Group::Logs, &[])
                .unwrap()
                .contains("query: '{app=\"api\"}'")
        );
        assert!(snippet(Group::Databases, &sets[1]).is_none());
    }

    #[test]
    fn rows_fall_in_the_group_of_their_folder() {
        assert_eq!(Group::of(Folder::Databases), Group::Databases);
        assert_eq!(
            Group::of(Folder::Service(Family::Observability)),
            Group::Logs
        );
        let keys: Vec<_> = Group::ALL.iter().map(|g| g.key()).collect();
        assert_eq!(keys, ["db", "msg", "s", "o", "b"]);
    }
}

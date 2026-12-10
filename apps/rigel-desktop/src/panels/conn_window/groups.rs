//! The groups of the Connections sidebar, by what a test uses a connection for: their
//! plain-English wording.

use rigel_model::connection::Family;

use super::list::Folder;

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
    /// The groups, in sidebar order.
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

#[cfg(test)]
mod tests {
    use super::*;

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

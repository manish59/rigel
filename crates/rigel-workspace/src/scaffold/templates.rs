//! Starter templates: one small, documented collection per kind of testing.
//!
//! The files live in `templates/<id>/` at the repository root and are embedded into
//! the binaries at build time (see `build.rs`); [`STARTERS`] adds the name, the
//! one-line description and the icon the CLI and the desktop picker show.

include!(concat!(env!("OUT_DIR"), "/templates.rs"));

/// A starter template: what the picker and `rigel new --list-templates` show.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Starter {
    /// Id used on the command line (`rigel new --template <id>`) and as the folder
    /// name under `templates/`.
    pub id: &'static str,
    /// Display name.
    pub name: &'static str,
    /// One-line description.
    pub description: &'static str,
    /// Icon name (desktop picker; an icon of `apps/rigel-desktop/assets/icons`).
    pub icon: &'static str,
    /// The service it needs beyond Rigel's own mock, or `None` when it runs offline
    /// out of the box (against `rigel mock --from api.yaml`).
    pub needs: Option<&'static str>,
}

/// Every starter template, in picker order.
pub const STARTERS: &[Starter] = &[
    Starter {
        id: "api-checks",
        name: "API checks",
        description: "Status, headers, JSON fields, response time and a JSON Schema",
        icon: "circle-check",
        needs: None,
    },
    Starter {
        id: "auth",
        name: "Auth flows",
        description: "Bearer token, API key, OAuth2 client credentials, token reuse",
        icon: "key",
        needs: None,
    },
    Starter {
        id: "crud-flow",
        name: "Chained CRUD flow",
        description: "Create, read, update, delete, passing the id between requests",
        icon: "link",
        needs: None,
    },
    Starter {
        id: "data-driven",
        name: "Data-driven",
        description: "One iteration per row of a CSV or JSON data file",
        icon: "rows-2",
        needs: None,
    },
    Starter {
        id: "contract",
        name: "Contract / OpenAPI",
        description: "Validate every request and response against api.yaml",
        icon: "shield-check",
        needs: None,
    },
    Starter {
        id: "graphql",
        name: "GraphQL",
        description: "Queries, mutations, variables and GraphQL error handling",
        icon: "braces",
        needs: None,
    },
    Starter {
        id: "realtime",
        name: "Realtime",
        description: "Server-Sent Events, WebSocket and gRPC calls with tests",
        icon: "radio",
        needs: Some("a WebSocket and a gRPC server"),
    },
    Starter {
        id: "database",
        name: "Database checks",
        description: "The API result matches the rows in Postgres",
        icon: "database",
        needs: Some("Postgres"),
    },
    Starter {
        id: "messaging",
        name: "Messaging",
        description: "Publish and wait for messages on Kafka and Amazon SQS",
        icon: "send",
        needs: Some("Kafka and Amazon SQS or LocalStack"),
    },
    Starter {
        id: "e2e",
        name: "Full-stack end-to-end",
        description: "Sign-up: API call, database row, welcome mail and event",
        icon: "waypoints",
        needs: Some("your app, Postgres and Kafka"),
    },
    Starter {
        id: "load",
        name: "Load / performance",
        description: "A small load profile with latency and error-rate thresholds",
        icon: "zap",
        needs: None,
    },
    Starter {
        id: "mock",
        name: "Mock server",
        description: "A mock from an OpenAPI spec, and tests that run against it",
        icon: "server",
        needs: None,
    },
];

/// The starter with this id.
pub fn starter(id: &str) -> Option<&'static Starter> {
    STARTERS.iter().find(|s| s.id == id)
}

/// The embedded files of template `id`: `(relative path, contents)`, `/`-separated.
pub fn files(id: &str) -> Option<&'static [(&'static str, &'static str)]> {
    FILES.iter().find(|(t, _)| *t == id).map(|(_, f)| *f)
}

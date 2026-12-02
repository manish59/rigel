//! Body mode switching that keeps every mode's content.

use rigel_model::{Body, KeyValue, MultipartPart};
use serde::{Deserialize, Serialize};

/// Language of a raw body; drives highlighting and Content-Type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
pub enum RawLanguage {
    /// `application/json` (stored as `Body::Json`).
    #[default]
    Json,
    /// `application/xml`.
    Xml,
    /// `text/plain`.
    Text,
    /// `text/html`.
    Html,
    /// `application/javascript`.
    JavaScript,
    /// `application/yaml`.
    Yaml,
    /// `text/csv`.
    Csv,
    /// Any other content type, typed by the user (kept in the body).
    Custom,
}

impl RawLanguage {
    /// Every language the GUI offers, in menu order.
    pub const ALL: [RawLanguage; 8] = [
        Self::Text,
        Self::Json,
        Self::Xml,
        Self::Html,
        Self::JavaScript,
        Self::Yaml,
        Self::Csv,
        Self::Custom,
    ];

    /// Menu label.
    pub fn label(self) -> &'static str {
        match self {
            Self::Json => "JSON",
            Self::Xml => "XML",
            Self::Text => "Text",
            Self::Html => "HTML",
            Self::JavaScript => "JavaScript",
            Self::Yaml => "YAML",
            Self::Csv => "CSV",
            Self::Custom => "Custom",
        }
    }
}

impl RawLanguage {
    /// Content-Type implied by this language.
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Json => "application/json",
            Self::Xml => "application/xml",
            Self::Text => "text/plain",
            Self::Html => "text/html",
            Self::JavaScript => "application/javascript",
            Self::Yaml => "application/yaml",
            Self::Csv => "text/csv",
            Self::Custom => "",
        }
    }

    /// Guess the language from a Content-Type value.
    pub fn from_content_type(ct: &str) -> Self {
        let ct = ct.to_ascii_lowercase();
        if ct.trim().is_empty() {
            Self::Custom
        } else if ct.contains("json") {
            Self::Json
        } else if ct.contains("xml") {
            Self::Xml
        } else if ct.contains("html") {
            Self::Html
        } else if ct.contains("javascript") || ct.contains("ecmascript") {
            Self::JavaScript
        } else if ct.contains("yaml") || ct.contains("yml") {
            Self::Yaml
        } else if ct.contains("csv") {
            Self::Csv
        } else if ct.starts_with("text/plain") {
            Self::Text
        } else {
            Self::Custom
        }
    }
}

/// The body kinds the GUI offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum BodyMode {
    /// No body.
    None,
    /// Raw text in the given language.
    Raw(RawLanguage),
    /// `application/x-www-form-urlencoded` table.
    FormUrlencoded,
    /// `multipart/form-data` table.
    Multipart,
    /// GraphQL query plus variables.
    Graphql,
    /// File as body.
    Binary,
}

impl BodyMode {
    /// The mode a model body is in.
    pub fn of(body: &Body) -> Self {
        match body {
            Body::None => Self::None,
            Body::Json { .. } => Self::Raw(RawLanguage::Json),
            Body::Raw { content_type, .. } => Self::Raw(
                content_type
                    .as_deref()
                    .map(RawLanguage::from_content_type)
                    .unwrap_or(RawLanguage::Text),
            ),
            Body::FormUrlencoded { .. } => Self::FormUrlencoded,
            Body::Multipart { .. } => Self::Multipart,
            Body::Graphql { .. } => Self::Graphql,
            Body::Binary { .. } => Self::Binary,
        }
    }
}

/// Content of the modes that are not currently active. Switching modes moves
/// content in and out, so raw -> form -> raw loses nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BodyStore {
    /// Shared by every raw language, so changing language keeps the text.
    pub raw_text: Option<String>,
    /// Form-urlencoded fields.
    pub form: Option<Vec<KeyValue>>,
    /// Multipart parts.
    pub multipart: Option<Vec<MultipartPart>>,
    /// GraphQL `(query, variables)`.
    pub graphql: Option<(String, Option<String>)>,
    /// Binary file path.
    pub binary: Option<String>,
    /// Binary body content type.
    #[serde(default)]
    pub binary_type: Option<String>,
}

impl BodyStore {
    /// Move the content of `body` into the store, leaving `Body::None`.
    fn stash(&mut self, body: Body) {
        match body {
            Body::None => {}
            Body::Raw { text, .. } | Body::Json { text } => self.raw_text = Some(text),
            Body::FormUrlencoded { fields } => self.form = Some(fields),
            Body::Multipart { parts } => self.multipart = Some(parts),
            Body::Graphql { query, variables } => self.graphql = Some((query, variables)),
            Body::Binary { path, content_type } => {
                self.binary = Some(path);
                self.binary_type = content_type;
            }
        }
    }

    /// Build the body for `mode`, taking its stored content (or empty).
    fn take(&mut self, mode: BodyMode) -> Body {
        match mode {
            BodyMode::None => Body::None,
            BodyMode::Raw(lang) => raw_body(lang, self.raw_text.take().unwrap_or_default()),
            BodyMode::FormUrlencoded => Body::FormUrlencoded {
                fields: self.form.take().unwrap_or_default(),
            },
            BodyMode::Multipart => Body::Multipart {
                parts: self.multipart.take().unwrap_or_default(),
            },
            BodyMode::Graphql => {
                let (query, variables) = self.graphql.take().unwrap_or_default();
                Body::Graphql { query, variables }
            }
            BodyMode::Binary => Body::Binary {
                path: self.binary.take().unwrap_or_default(),
                content_type: self.binary_type.take(),
            },
        }
    }
}

/// Build the model body for a raw language.
pub fn raw_body(lang: RawLanguage, text: String) -> Body {
    match lang {
        RawLanguage::Json => Body::Json { text },
        RawLanguage::Text => Body::Raw {
            text,
            content_type: None,
        },
        other => Body::Raw {
            text,
            content_type: Some(other.content_type().to_owned()),
        },
    }
}

/// Switch `body` to `mode`, stashing the old content in `store`.
/// Switching to the current mode is a no-op.
pub fn switch_mode(body: &mut Body, store: &mut BodyStore, mode: BodyMode) {
    if BodyMode::of(body) == mode {
        return;
    }
    // Raw -> raw keeps the text and only changes the language.
    if let (BodyMode::Raw(_), BodyMode::Raw(lang)) = (BodyMode::of(body), mode) {
        let text = match std::mem::take(body) {
            Body::Raw { text, .. } | Body::Json { text } => text,
            _ => String::new(),
        };
        *body = raw_body(lang, text);
        return;
    }
    let old = std::mem::take(body);
    store.stash(old);
    *body = store.take(mode);
}

/// Change the language of a raw body (no-op for other modes).
pub fn set_raw_language(body: &mut Body, lang: RawLanguage) {
    if BodyMode::of(body) == BodyMode::Raw(lang) {
        return;
    }
    if matches!(body, Body::Raw { .. } | Body::Json { .. }) {
        let text = match std::mem::take(body) {
            Body::Raw { text, .. } | Body::Json { text } => text,
            _ => String::new(),
        };
        *body = raw_body(lang, text);
    }
}

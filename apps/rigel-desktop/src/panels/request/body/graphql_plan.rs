//! Pure helpers behind the GraphQL body mode (no gpui): status text,
//! diagnostic positions, explorer rows and insertion spacing.

use rigel_engine::graphql::{Diagnostic, FieldDef, Schema, TypeDef};

/// Where the schema came from.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// Introspected from the endpoint.
    Introspection,
    /// Parsed from an SDL file (its name).
    Sdl(String),
    /// Reused from the in-memory cache.
    Cached,
}

/// The schema status chip's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Status {
    /// Nothing loaded.
    Missing,
    /// A fetch is running.
    Fetching,
    /// A schema is loaded.
    Ready {
        /// User-visible type count.
        types: usize,
        /// Where it came from.
        source: Source,
    },
    /// The last fetch failed.
    Failed(String),
}

/// Short chip text for a status.
pub fn status_text(s: &Status) -> String {
    match s {
        Status::Missing => "No schema".to_owned(),
        Status::Fetching => "Fetching schema…".to_owned(),
        Status::Ready { types, source } => match source {
            Source::Introspection => format!("Schema · {types} types"),
            Source::Cached => format!("Schema · {types} types · cached"),
            Source::Sdl(name) => format!("Schema · {types} types · {name}"),
        },
        Status::Failed(_) => "Schema failed".to_owned(),
    }
}

/// 1-based `(line, column)` of a byte offset.
pub fn line_col(text: &str, byte: usize) -> (usize, usize) {
    let mut at = byte.min(text.len());
    while !text.is_char_boundary(at) {
        at -= 1;
    }
    let before = &text[..at];
    let line = before.matches('\n').count() + 1;
    let col = before.rsplit('\n').next().map_or(0, |l| l.chars().count()) + 1;
    (line, col)
}

/// One diagnostic as a list row: `line:col message`.
pub fn diagnostic_row(text: &str, d: &Diagnostic) -> String {
    let (l, c) = line_col(text, d.range.start);
    format!("{l}:{c}  {}", d.message)
}

/// Text to insert at `caret` so `snippet` does not glue onto the previous
/// word.
pub fn insertion_text(text: &str, caret: usize, snippet: &str) -> String {
    let prev = text[..caret.min(text.len())].chars().next_back();
    match prev {
        Some(c) if !c.is_whitespace() && !matches!(c, '{' | '(') => format!(" {snippet}"),
        _ => snippet.to_owned(),
    }
}

/// A field row in the explorer.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldRow {
    /// Field name.
    pub name: String,
    /// `(arg: Type, ...)` or empty.
    pub args: String,
    /// Return type text.
    pub ty: String,
    /// Named return type (to navigate to).
    pub target: String,
    /// What a click inserts.
    pub snippet: String,
    /// Deprecated.
    pub deprecated: bool,
}

/// Rows for the fields of `t` (or its enum values / input fields).
pub fn field_rows(t: &TypeDef) -> Vec<FieldRow> {
    let from_field = |f: &FieldDef| FieldRow {
        name: f.name.clone(),
        args: if f.args.is_empty() {
            String::new()
        } else {
            format!(
                "({})",
                f.args
                    .iter()
                    .map(|a| format!("{}: {}", a.name, a.ty))
                    .collect::<Vec<_>>()
                    .join(", ")
            )
        },
        ty: f.ty.to_string(),
        target: f.ty.named().to_owned(),
        snippet: Schema::field_snippet(f),
        deprecated: f.deprecated.is_some(),
    };
    let mut rows: Vec<FieldRow> = t.fields.iter().map(from_field).collect();
    rows.extend(t.input_fields.iter().map(|i| FieldRow {
        name: i.name.clone(),
        args: String::new(),
        ty: i.ty.to_string(),
        target: i.ty.named().to_owned(),
        snippet: format!("{}: ", i.name),
        deprecated: false,
    }));
    rows.extend(t.enum_values.iter().map(|v| FieldRow {
        name: v.name.clone(),
        args: String::new(),
        ty: String::new(),
        target: String::new(),
        snippet: v.name.clone(),
        deprecated: v.deprecated.is_some(),
    }));
    rows.extend(t.possible_types.iter().map(|n| FieldRow {
        name: n.clone(),
        args: String::new(),
        ty: String::new(),
        target: n.clone(),
        snippet: format!("... on {n} {{ }}"),
        deprecated: false,
    }));
    rows
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema() -> Schema {
        Schema::from_sdl(
            "type Query { human(id: ID!, unit: Int): Human old: Int @deprecated }
             type Human { name: String! }
             enum E { A B }
             union U = Human",
        )
        .unwrap()
    }

    #[test]
    fn status_text_covers_states() {
        assert_eq!(status_text(&Status::Missing), "No schema");
        assert_eq!(
            status_text(&Status::Ready {
                types: 12,
                source: Source::Sdl("a.graphql".into())
            }),
            "Schema · 12 types · a.graphql"
        );
        assert!(
            status_text(&Status::Ready {
                types: 1,
                source: Source::Cached
            })
            .ends_with("cached")
        );
        assert_eq!(status_text(&Status::Failed("x".into())), "Schema failed");
    }

    #[test]
    fn line_col_counts_chars() {
        let t = "{\n  héro\n}";
        assert_eq!(line_col(t, 0), (1, 1));
        assert_eq!(line_col(t, t.find('r').unwrap()), (2, 5));
        assert_eq!(line_col(t, 999), (3, 2));
    }

    #[test]
    fn insertion_spacing() {
        assert_eq!(insertion_text("{ ", 2, "id"), "id");
        assert_eq!(insertion_text("{ name", 6, "id"), " id");
        assert_eq!(insertion_text("{", 1, "id"), "id");
        assert_eq!(insertion_text("", 0, "id"), "id");
    }

    #[test]
    fn rows_for_fields_enums_and_unions() {
        let s = schema();
        let rows = field_rows(s.get("Query").unwrap());
        assert_eq!(rows[0].args, "(id: ID!, unit: Int)");
        assert_eq!(rows[0].snippet, "human(id: )");
        assert_eq!(rows[0].target, "Human");
        assert!(rows[1].deprecated);
        let e = field_rows(s.get("E").unwrap());
        assert_eq!(
            e.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["A", "B"]
        );
        let u = field_rows(s.get("U").unwrap());
        assert_eq!(u[0].snippet, "... on Human { }");
    }

    #[test]
    fn diagnostic_row_has_position() {
        let d = Diagnostic {
            range: 4..7,
            message: "bad".into(),
        };
        assert_eq!(diagnostic_row("{\n  abc }", &d), "2:3  bad");
    }
}

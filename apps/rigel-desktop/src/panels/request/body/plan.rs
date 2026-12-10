//! Pure helpers behind the Body panel (no gpui): language mapping, multipart
//! part edits, file placement and GraphQL variable handling.

use std::path::{Path, PathBuf};

use rigel_app_core::editor::{FormatError, Language};
use rigel_app_core::state::RawLanguage;
use rigel_model::{Body, MultipartPart};

use crate::widgets::file_pick::{self, Placement, Plan};

/// Editor language for a raw body language.
pub fn editor_language(l: RawLanguage) -> Language {
    match l {
        RawLanguage::Json => Language::Json,
        RawLanguage::Xml => Language::Xml,
        RawLanguage::Html => Language::Html,
        RawLanguage::JavaScript => Language::JavaScript,
        RawLanguage::Yaml => Language::Yaml,
        RawLanguage::Text | RawLanguage::Csv | RawLanguage::Custom => Language::Text,
    }
}

/// Short label of a raw language.
pub fn language_label(l: RawLanguage) -> &'static str {
    l.label()
}

/// Raw languages the picker offers, in order.
pub const RAW_LANGUAGES: [RawLanguage; 8] = RawLanguage::ALL;

/// Whether beautify works for this language.
pub fn can_beautify(l: RawLanguage) -> bool {
    matches!(l, RawLanguage::Json | RawLanguage::Xml | RawLanguage::Html)
}

/// Largest text the live validity check runs on.
const VALIDATE_LIMIT: usize = 2 * 1024 * 1024;

/// The check behind both the validity line and the editor's red mark: `None` when
/// the language cannot be checked (or the text is empty, too big or a block
/// template), else the formatter's verdict. `{{var}}` spans are masked first.
fn check_raw(lang: RawLanguage, text: &str) -> Option<(&'static str, Result<(), FormatError>)> {
    let (l, name) = match lang {
        RawLanguage::Json => (Language::Json, "JSON"),
        RawLanguage::Xml => (Language::Xml, "XML"),
        RawLanguage::Html => (Language::Html, "HTML"),
        _ => return None,
    };
    if text.trim().is_empty() || text.len() > VALIDATE_LIMIT {
        return None;
    }
    let masked;
    let text = if lang == RawLanguage::Json && text.contains("{{") {
        if text.contains("{%") {
            // A block template: its JSON shape is only known once rendered.
            return None;
        }
        masked = mask_json_templates(text);
        masked.as_str()
    } else {
        text
    };
    let r = rigel_app_core::editor::format::beautify(
        l,
        text,
        rigel_app_core::editor::Indent::Spaces(2),
    );
    Some((name, r.map(|_| ())))
}

/// Validity line for a raw body: `Some((ok, message))` for languages that can
/// be checked, `None` when there is nothing to say (other languages, empty).
pub fn validate_raw(lang: RawLanguage, text: &str) -> Option<(bool, String)> {
    let (name, r) = check_raw(lang, text)?;
    Some(match r {
        Ok(()) => (true, format!("Valid {name}")),
        Err(e) => (false, format!("Invalid {name} at {e}")),
    })
}

/// The positioned error of a raw body, `None` when it is valid or cannot be checked.
pub fn raw_error(lang: RawLanguage, text: &str) -> Option<FormatError> {
    check_raw(lang, text)?.1.err()
}

/// `text` with every `{{ }}` span replaced by a JSON-neutral stand-in of the
/// same length (so error positions stay put): inside a string, `x`s; elsewhere
/// a `0` padded with spaces (a span there yields a value, e.g. `tojson`).
fn mask_json_templates(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut in_string = false;
    let mut escaped = false;
    let mut at = 0;
    fn scan(s: &str, in_string: &mut bool, escaped: &mut bool) {
        for b in s.bytes() {
            if *escaped {
                *escaped = false;
            } else if *in_string && b == b'\\' {
                *escaped = true;
            } else if b == b'"' {
                *in_string = !*in_string;
            }
        }
    }
    for span in rigel_app_core::state::variables::find_spans(text) {
        let before = &text[at..span.start];
        scan(before, &mut in_string, &mut escaped);
        out.push_str(before);
        let mut first = true;
        for c in text[span.start..span.end].chars() {
            out.push(if in_string {
                'x'
            } else if c == '\n' {
                '\n'
            } else if first {
                '0'
            } else {
                ' '
            });
            first = false;
        }
        at = span.end;
    }
    out.push_str(&text[at..]);
    out
}

/// Replace the text of a raw body in place, keeping its content type.
/// Returns `false` when the body is not raw.
pub fn set_raw_text(body: &mut Body, new: String) -> bool {
    match body {
        Body::Raw { text, .. } | Body::Json { text } => {
            *text = new;
            true
        }
        _ => false,
    }
}

/// GraphQL variables as stored: blank means none.
pub fn graphql_variables(text: &str) -> Option<String> {
    (!text.trim().is_empty()).then(|| text.to_owned())
}

/// Where a picked file ended up relative to the collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placed {
    /// Inside the collection: store this relative path.
    Relative(String),
    /// Outside: ask the user (copy into the collection or use it in place).
    Ask(PathBuf),
    /// No collection folder is open: only using it in place is possible.
    Absolute(PathBuf),
}

/// Classify a picked file against the collection root.
pub fn place_file(root: Option<&Path>, picked: &Path) -> Placed {
    match root {
        None => Placed::Absolute(picked.to_owned()),
        Some(r) => match file_pick::plan(r, picked) {
            Plan::Inside(rel) => Placed::Relative(rel),
            Plan::NeedsChoice(p) => Placed::Ask(p),
        },
    }
}

/// Apply the user's choice for an outside file. Returns the stored path and
/// whether it is used in place. "Use from where it is" records the file as
/// allowed for this collection on this computer (`outside_files.rs`), so sends
/// read exactly that file. Does file I/O.
pub fn finish_outside(
    root: &Path,
    picked: &Path,
    how: Placement,
) -> Result<(String, bool), String> {
    let r = file_pick::resolve(root, picked, how)?;
    if r.needs_opt_in {
        crate::outside_files::allow(root, picked)?;
    }
    Ok((r.stored, r.needs_opt_in))
}

/// The first file `body` reads that lies outside `base` (the collection root, or the
/// scratch folder when none is open) and that this user has not allowed: sending it
/// would be refused. Missing files are skipped (the send reports them). Does file I/O.
pub fn blocked_file(body: &Body, base: &Path) -> Option<PathBuf> {
    let files: Vec<&str> = match body {
        Body::Binary { path, .. } => vec![path.as_str()],
        Body::Multipart { parts } => parts
            .iter()
            .filter(|p| p.enabled)
            .flat_map(|p| p.all_files().map(String::as_str))
            .collect(),
        _ => return None,
    };
    let canon_base = std::fs::canonicalize(base).unwrap_or_else(|_| base.to_owned());
    files
        .into_iter()
        .filter(|f| !f.is_empty() && !f.contains("{{"))
        .filter_map(|f| std::fs::canonicalize(base.join(f)).ok())
        .find(|c| !c.starts_with(&canon_base) && !crate::outside_files::is_allowed(base, c))
}

/// Number of enabled parts whose file is missing or unset (sending would fail).
pub fn unresolved_files(parts: &[MultipartPart], root: Option<&Path>) -> usize {
    parts
        .iter()
        .filter(|p| p.enabled)
        .flat_map(|p| p.all_files())
        .filter(|f| f.is_empty() || file_pick::file_size_label(root, f).is_none())
        .count()
}

/// A multipart table row's files as the model stores them: the first in
/// `file` (`Some("")` when it is a file row with nothing chosen yet), the
/// rest in `more_files`.
pub fn split_files(is_file: bool, files: &[String]) -> (Option<String>, Vec<String>) {
    match files.split_first() {
        Some((first, rest)) => (Some(first.clone()), rest.to_vec()),
        None if is_file => (Some(String::new()), Vec::new()),
        None => (None, Vec::new()),
    }
}

/// The inverse of [`split_files`]: the files of a part, without the empty
/// "not chosen yet" placeholder.
pub fn part_files(part: &MultipartPart) -> Vec<String> {
    part.all_files()
        .filter(|f| !f.is_empty())
        .cloned()
        .collect()
}

/// Add `file` to a row's files unless it is already there.
pub fn add_file(files: &mut Vec<String>, file: String) {
    if !files.contains(&file) {
        files.push(file);
    }
}

/// `name` of a stored path (last component).
pub fn base_name(path: &str) -> &str {
    path.rsplit(['/', '\\']).next().unwrap_or(path)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_app_core::state::body::{BodyMode, BodyStore, switch_mode};
    use rigel_model::KeyValue;

    fn part(k: &str, v: &str) -> MultipartPart {
        MultipartPart::text(k, v)
    }

    #[test]
    fn file_splitting_round_trips() {
        let files = vec!["a.png".to_owned(), "b.png".to_owned()];
        let (first, rest) = split_files(true, &files);
        assert_eq!(first.as_deref(), Some("a.png"));
        assert_eq!(rest, ["b.png"]);
        assert_eq!(split_files(true, &[]), (Some(String::new()), vec![]));
        assert_eq!(split_files(false, &[]), (None, vec![]));
        let mut p = MultipartPart::file("k", "a.png");
        p.more_files = vec!["b.png".into()];
        assert_eq!(part_files(&p), files);
        assert!(part_files(&MultipartPart::file("k", "")).is_empty());
        let mut v = vec!["a".to_owned()];
        add_file(&mut v, "a".into());
        add_file(&mut v, "b".into());
        assert_eq!(v, ["a", "b"]);
        assert_eq!(base_name("x/y\\z.png"), "z.png");
    }

    #[test]
    fn raw_validation_reports_position() {
        assert_eq!(validate_raw(RawLanguage::Text, "x"), None);
        assert_eq!(validate_raw(RawLanguage::Json, "  "), None);
        assert_eq!(
            validate_raw(RawLanguage::Json, r#"{"a": 1}"#),
            Some((true, "Valid JSON".into()))
        );
        let (ok, msg) = validate_raw(RawLanguage::Json, "{\n\"a\": }").unwrap();
        assert!(!ok && msg.starts_with("Invalid JSON at 2:"), "{msg}");
        assert!(validate_raw(RawLanguage::Xml, "<a><b></a>").is_some_and(|(ok, _)| !ok));
    }

    #[test]
    fn templated_json_bodies_are_valid() {
        // FINDINGS #6: these send correctly and must not read "Invalid JSON".
        for body in [
            r#"{"customer": {{customer|tojson}}}"#,
            r#"{"page": {{ page|default(1) }}, "n": {{ 1 + 2 }}}"#,
            r#"{"id": "{{$guid}}", "name": "{{ "a" ~ name }}", "tags": [{{a}}, {{b}}]}"#,
            "{\n  \"q\": \"x\\\"{{v}}\",\n  \"r\": {{r}}\n}",
        ] {
            assert_eq!(
                validate_raw(RawLanguage::Json, body),
                Some((true, "Valid JSON".into())),
                "{body}"
            );
        }
        // Real errors still show, at the same place.
        let (ok, msg) = validate_raw(RawLanguage::Json, "{\"a\": {{x}},\n\"b\": }").unwrap();
        assert!(!ok && msg.starts_with("Invalid JSON at 2:"), "{msg}");
        // Block templates are not checked.
        assert_eq!(
            validate_raw(
                RawLanguage::Json,
                "[{% for i in range(2) %}{{i}}{% endfor %}]"
            ),
            None
        );
    }

    #[test]
    fn every_raw_language_has_an_editor_language_and_label() {
        for l in RAW_LANGUAGES {
            let _ = editor_language(l);
            assert!(!language_label(l).is_empty());
        }
        assert!(can_beautify(RawLanguage::Json) && !can_beautify(RawLanguage::Csv));
    }

    #[test]
    fn mode_switching_keeps_every_mode_data() {
        let mut body = Body::Json {
            text: "{\"a\":1}".into(),
        };
        let mut store = BodyStore::default();
        switch_mode(&mut body, &mut store, BodyMode::FormUrlencoded);
        let Body::FormUrlencoded { fields } = &mut body else {
            panic!("not form")
        };
        fields.push(KeyValue::new("k", "v"));
        switch_mode(&mut body, &mut store, BodyMode::Multipart);
        let Body::Multipart { parts } = &mut body else {
            panic!("not multipart")
        };
        parts.push(part("p", "1"));
        switch_mode(&mut body, &mut store, BodyMode::Graphql);
        switch_mode(&mut body, &mut store, BodyMode::None);
        assert!(body.is_none());
        switch_mode(&mut body, &mut store, BodyMode::Raw(RawLanguage::Json));
        assert_eq!(
            body,
            Body::Json {
                text: "{\"a\":1}".into()
            }
        );
        switch_mode(&mut body, &mut store, BodyMode::FormUrlencoded);
        assert!(matches!(&body, Body::FormUrlencoded { fields } if fields[0].key == "k"));
        switch_mode(&mut body, &mut store, BodyMode::Multipart);
        assert!(matches!(&body, Body::Multipart { parts } if parts[0].key == "p"));
    }

    #[test]
    fn raw_language_change_keeps_text_and_content_type_edits_in_place() {
        let mut body = Body::Raw {
            text: "a".into(),
            content_type: Some("text/csv".into()),
        };
        assert!(set_raw_text(&mut body, "b".into()));
        assert_eq!(
            body,
            Body::Raw {
                text: "b".into(),
                content_type: Some("text/csv".into())
            }
        );
        assert!(!set_raw_text(&mut Body::None, "x".into()));
        rigel_app_core::state::body::set_raw_language(&mut body, RawLanguage::Xml);
        assert!(matches!(&body, Body::Raw { text, content_type }
            if text == "b" && content_type.as_deref() == Some("application/xml")));
    }

    #[test]
    fn language_mapping() {
        assert_eq!(editor_language(RawLanguage::Json), Language::Json);
        assert_eq!(editor_language(RawLanguage::Text), Language::Text);
        assert!(can_beautify(RawLanguage::Xml));
        assert!(!can_beautify(RawLanguage::Text));
        assert_eq!(RAW_LANGUAGES.len(), 8);
        assert_eq!(language_label(RawLanguage::JavaScript), "JavaScript");
    }

    #[test]
    fn graphql_variables_blank_is_none() {
        assert_eq!(graphql_variables("  \n"), None);
        assert_eq!(graphql_variables("{\"a\":1}"), Some("{\"a\":1}".into()));
    }

    #[test]
    fn multipart_file_planning() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(root.path().join("data")).unwrap();
        std::fs::write(root.path().join("data/in.csv"), b"a,b").unwrap();
        std::fs::write(other.path().join("out.png"), b"png").unwrap();

        // Inside the collection: relative, no question asked.
        assert_eq!(
            place_file(Some(root.path()), &root.path().join("data/in.csv")),
            Placed::Relative("data/in.csv".into())
        );
        // Outside: ask, then copy in (portable) or reference (opt-in).
        let outside = other.path().join("out.png");
        assert_eq!(
            place_file(Some(root.path()), &outside),
            Placed::Ask(outside.clone())
        );
        let (stored, opt_in) =
            finish_outside(root.path(), &outside, Placement::CopyIntoCollection).unwrap();
        assert_eq!(stored, "files/out.png");
        assert!(!opt_in);
        assert!(root.path().join("files/out.png").exists());
        let (abs, opt_in) =
            finish_outside(root.path(), &outside, Placement::AbsoluteReference).unwrap();
        assert!(opt_in);
        assert_eq!(abs, outside.to_string_lossy());
        // No collection open: only absolute is possible.
        assert!(matches!(place_file(None, &outside), Placed::Absolute(_)));

        let mut parts = vec![part("a", "1"), part("up", "")];
        parts[1].file = Some("files/out.png".into());
        assert_eq!(unresolved_files(&parts, Some(root.path())), 0);
        parts[1].file = Some("files/gone.png".into());
        assert_eq!(unresolved_files(&parts, Some(root.path())), 1);
        parts[1].enabled = false;
        assert_eq!(unresolved_files(&parts, Some(root.path())), 0);
    }
}

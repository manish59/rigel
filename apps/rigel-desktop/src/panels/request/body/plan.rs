//! Pure helpers behind the Body panel (no gpui): language mapping, multipart
//! part edits, file placement and GraphQL variable handling.

use std::path::{Path, PathBuf};

use rigel_app_core::editor::Language;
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
        RawLanguage::Text => Language::Text,
    }
}

/// Short label of a raw language.
pub fn language_label(l: RawLanguage) -> &'static str {
    match l {
        RawLanguage::Json => "JSON",
        RawLanguage::Xml => "XML",
        RawLanguage::Html => "HTML",
        RawLanguage::JavaScript => "JavaScript",
        RawLanguage::Text => "Text",
    }
}

/// Raw languages the picker offers, in order.
pub const RAW_LANGUAGES: [RawLanguage; 5] = [
    RawLanguage::Json,
    RawLanguage::Xml,
    RawLanguage::Html,
    RawLanguage::JavaScript,
    RawLanguage::Text,
];

/// Whether beautify works for this language.
pub fn can_beautify(l: RawLanguage) -> bool {
    matches!(l, RawLanguage::Json | RawLanguage::Xml | RawLanguage::Html)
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

/// Turn a multipart part into a file part (`true`) or back to a text part.
/// The text value is kept so toggling back loses nothing.
pub fn set_part_kind(part: &mut MultipartPart, file: bool) {
    match (file, part.file.is_some()) {
        (true, false) => part.file = Some(String::new()),
        (false, true) => part.file = None,
        _ => {}
    }
}

/// Where a picked file ended up relative to the collection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Placed {
    /// Inside the collection: store this relative path.
    Relative(String),
    /// Outside: ask the user (copy into the collection or reference).
    Ask(PathBuf),
    /// No collection folder is open: only an absolute reference is possible.
    Absolute(String),
}

/// Classify a picked file against the collection root.
pub fn place_file(root: Option<&Path>, picked: &Path) -> Placed {
    match root {
        None => Placed::Absolute(picked.to_string_lossy().into_owned()),
        Some(r) => match file_pick::plan(r, picked) {
            Plan::Inside(rel) => Placed::Relative(rel),
            Plan::NeedsChoice(p) => Placed::Ask(p),
        },
    }
}

/// Apply the user's choice for an outside file. Returns the stored path and
/// whether sending it needs the outside-files opt-in. Does file I/O.
pub fn finish_outside(
    root: &Path,
    picked: &Path,
    how: Placement,
) -> Result<(String, bool), String> {
    let r = file_pick::resolve(root, picked, how)?;
    Ok((r.stored, r.needs_opt_in))
}

/// Number of enabled parts whose file is missing or unset (sending would fail).
pub fn unresolved_files(parts: &[MultipartPart], root: Option<&Path>) -> usize {
    parts
        .iter()
        .filter(|p| p.enabled)
        .filter_map(|p| p.file.as_deref())
        .filter(|f| f.is_empty() || file_pick::file_size_label(root, f).is_none())
        .count()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_app_core::state::body::{BodyMode, BodyStore, switch_mode};
    use rigel_model::KeyValue;

    fn part(k: &str, v: &str) -> MultipartPart {
        MultipartPart {
            key: k.into(),
            value: v.into(),
            file: None,
            enabled: true,
            ..MultipartPart::text("", "")
        }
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
        assert_eq!(RAW_LANGUAGES.len(), 5);
        assert_eq!(language_label(RawLanguage::JavaScript), "JavaScript");
    }

    #[test]
    fn part_kind_toggle_keeps_text() {
        let mut p = part("f", "hello");
        set_part_kind(&mut p, true);
        assert_eq!(p.file.as_deref(), Some(""));
        p.file = Some("a.png".into());
        set_part_kind(&mut p, true);
        assert_eq!(p.file.as_deref(), Some("a.png"));
        set_part_kind(&mut p, false);
        assert_eq!(p.file, None);
        assert_eq!(p.value, "hello");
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

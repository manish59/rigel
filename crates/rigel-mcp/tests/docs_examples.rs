//! Every TOML example in the agent-facing docs parses with the real loader, so the guides
//! cannot drift from the file format (a request body is `[body] text = ...`, not `content`).
//!
//! A fence marked ```` ```toml partial ```` is intentionally incomplete (one table of a
//! bigger file) and is only checked as TOML plus, when it has a `[body]` table, as a body.

use rigel_mcp::{authoring, guide};
use serde::Deserialize;

/// One fenced TOML block: where it came from, its text and whether it is marked partial.
struct Snippet {
    source: String,
    text: String,
    partial: bool,
}

/// The ```toml fences of a markdown text.
fn fences(source: &str, md: &str) -> Vec<Snippet> {
    let mut out = Vec::new();
    let mut cur: Option<(String, bool, usize)> = None;
    for (i, line) in md.lines().enumerate() {
        let t = line.trim_start();
        match &mut cur {
            None => {
                if let Some(info) = t.strip_prefix("```") {
                    let mut words = info.split_whitespace();
                    if words.next() == Some("toml") {
                        let partial = words.any(|w| w == "partial");
                        cur = Some((String::new(), partial, i + 1));
                    } else {
                        // Not TOML: skip to its end.
                        cur = Some((String::from("\0skip"), false, i + 1));
                    }
                }
            }
            Some((text, partial, start)) => {
                if t.starts_with("```") {
                    if text != "\0skip" {
                        out.push(Snippet {
                            source: format!("{source}:{start}"),
                            text: std::mem::take(text),
                            partial: *partial,
                        });
                    }
                    cur = None;
                } else if text != "\0skip" {
                    text.push_str(line);
                    text.push('\n');
                }
            }
        }
    }
    out
}

/// Check one snippet; returns the number of items/requirements parsed with the real loader.
fn check(s: &Snippet) -> usize {
    let table: toml::Table = s
        .text
        .parse()
        .unwrap_or_else(|e| panic!("{}: not valid TOML: {e}\n{}", s.source, s.text));
    if let Some(body) = table.get("body") {
        rigel_model::Body::deserialize(body.clone())
            .unwrap_or_else(|e| panic!("{}: bad [body]: {e}\n{}", s.source, s.text));
    }
    // Folder fixtures (ADR 0048) parse with the runner's own parser (unknown keys refused).
    if table.contains_key("fixtures") {
        let f = rigel_assure::fixtures::parse(&s.text)
            .unwrap_or_else(|e| panic!("{}: bad [[fixtures]]: {e}\n{}", s.source, s.text));
        assert!(!f.is_empty(), "{}", s.source);
    }
    if s.partial {
        return 0;
    }
    let dir = tempfile::tempdir().unwrap();
    if table.contains_key("requirement") {
        let p = dir.path().join("requirements.toml");
        rigel_model::validation::parse_requirements(&p, &s.text)
            .unwrap_or_else(|e| panic!("{}: requirements do not load: {e}\n{}", s.source, s.text));
        return 1;
    }
    let is_item = table.contains_key("name")
        && [
            "method", "url", "kind", "db", "message", "kafka", "mail", "grpc",
        ]
        .iter()
        .any(|k| table.contains_key(*k));
    if is_item {
        let manual = table.get("kind").and_then(toml::Value::as_str) == Some("manual");
        let file = if manual {
            "step.manual.toml"
        } else {
            "step.req.toml"
        };
        rigel_model::project::save_project(
            dir.path(),
            &rigel_model::project::ProjectMeta {
                name: "docs".into(),
                id: "docs-test".into(),
                ..Default::default()
            },
        )
        .unwrap();
        std::fs::write(dir.path().join("rigel.toml"), "name = \"docs\"\n").unwrap();
        std::fs::write(dir.path().join(file), &s.text).unwrap();
        rigel_model::fs::load_collection(dir.path())
            .unwrap_or_else(|e| panic!("{}: item does not load: {e}\n{}", s.source, s.text));
        return 1;
    }
    0
}

fn all_snippets() -> Vec<Snippet> {
    let mut v = Vec::new();
    for p in guide::PLATFORMS {
        let text = guide::validation_guide(p, None).unwrap();
        v.extend(fences(&format!("validation_guide({p})"), &text));
    }
    v.extend(fences("rigel://docs/file-format", authoring::GUIDE));
    v.extend(fences("rigel://docs/validation", guide::VALIDATION_DOC));
    v.extend(fences("docs/ai.md", include_str!("../../../docs/ai.md")));
    v.extend(fences(
        "site/src/validation/ai-assistant.md",
        include_str!("../../../site/src/validation/ai-assistant.md"),
    ));
    v
}

#[test]
fn every_toml_example_in_the_agent_docs_loads() {
    let snippets = all_snippets();
    assert!(snippets.len() > 20, "found only {}", snippets.len());
    let loaded: usize = snippets.iter().map(check).sum();
    // The guides really contain request and requirement examples.
    assert!(
        loaded >= 10,
        "only {loaded} item/requirement snippets loaded"
    );
}

#[test]
fn a_body_with_content_instead_of_text_is_caught() {
    let bad = Snippet {
        source: "bad".into(),
        text: "name = \"x\"\nmethod = \"POST\"\nurl = \"http://h\"\n\n[body]\ntype = \"json\"\ncontent = \"{}\"\n"
            .into(),
        partial: false,
    };
    let r = std::panic::catch_unwind(|| check(&bad));
    assert!(r.is_err(), "`[body] content` must not load");
}

#[test]
fn the_guides_say_the_body_field_is_text() {
    assert!(authoring::GUIDE.contains("text = "));
    let g = guide::validation_guide("postgres", None).unwrap();
    assert!(g.contains("`text`"), "{g}");
}

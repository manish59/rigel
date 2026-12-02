//! Beautify / minify.

use rigel_app_core::editor::format::{beautify, minify};
use rigel_app_core::editor::*;

const I2: Indent = Indent::Spaces(2);

#[test]
fn json_beautify_preserves_order_and_number_text() {
    let src = r#"{"z":1.0,"a":[1e10,-0.50,12345678901234567890,true,null],"m":{"k":"v\tq\"x"}}"#;
    let out = beautify(Language::Json, src, I2).unwrap();
    let expect = "{\n  \"z\": 1.0,\n  \"a\": [\n    1e10,\n    -0.50,\n    12345678901234567890,\n    true,\n    null\n  ],\n  \"m\": {\n    \"k\": \"v\\tq\\\"x\"\n  }\n}";
    assert_eq!(out, expect);
    // minify is the exact inverse of whitespace.
    assert_eq!(minify(Language::Json, &out).unwrap(), src);
}

#[test]
fn json_indent_options_and_empty_containers() {
    let src = r#"{"a":{},"b":[],"c":[{}]}"#;
    assert_eq!(
        beautify(Language::Json, src, Indent::Spaces(4)).unwrap(),
        "{\n    \"a\": {},\n    \"b\": [],\n    \"c\": [\n        {}\n    ]\n}"
    );
    assert_eq!(
        beautify(Language::Json, "[1]", Indent::Tab).unwrap(),
        "[\n\t1\n]"
    );
}

#[test]
fn json_placeholders_survive() {
    let src = r#"{"id": {{id}}, "name":"{{name}}","list":[{{a}},{{b}}],"n":{{ user.count }}, "x": {{x}}}"#;
    let out = beautify(Language::Json, src, I2).unwrap();
    let squash = |s: &str| s.split_whitespace().collect::<String>();
    assert_eq!(squash(&out), squash(src));
    assert!(out.contains("\"id\": {{id}}"));
    assert!(out.contains("{{ user.count }}"));
    // Idempotent.
    assert_eq!(beautify(Language::Json, &out, I2).unwrap(), out);
}

#[test]
fn json_errors_are_positioned_and_text_untouched() {
    let e = beautify(Language::Json, "{\n  \"a\": 1,\n  \"b\": ,\n}", I2).unwrap_err();
    assert_eq!((e.line, e.column), (3, 8));
    let e = beautify(Language::Json, "[1, 2", I2).unwrap_err();
    assert_eq!(e.line, 1);
    assert!(beautify(Language::Json, "{\"a\" 1}", I2).is_err());
    assert!(beautify(Language::Json, "{'a':1}", I2).is_err());
    assert!(beautify(Language::Json, "[01]", I2).is_err());
    assert!(beautify(Language::Json, "", I2).is_err());
    assert!(beautify(Language::Json, "{} {}", I2).is_err());
    assert!(beautify(Language::Json, "\"abc", I2).is_err());

    // Through a Document: untouched on error, one undo step on success.
    let mut d = Document::new("{\"a\":}");
    assert!(d.beautify(Language::Json, I2).is_err());
    assert_eq!(d.buffer().to_text(), "{\"a\":}");
    assert_eq!(d.history().undo_len(), 0);
    let mut d = Document::new("{\"a\":1}");
    d.beautify(Language::Json, I2).unwrap();
    assert_eq!(d.buffer().to_text(), "{\n  \"a\": 1\n}");
    d.undo();
    assert_eq!(d.buffer().to_text(), "{\"a\":1}");
}

#[test]
fn xml_beautify_and_minify() {
    let src = r#"<?xml version="1.0"?><root a="1"><item id="x">text</item><empty/><!-- c --><p><b>bold</b></p></root>"#;
    let out = beautify(Language::Xml, src, I2).unwrap();
    let expect = "<?xml version=\"1.0\"?>\n<root a=\"1\">\n  <item id=\"x\">text</item>\n  <empty/>\n  <!-- c -->\n  <p>\n    <b>bold</b>\n  </p>\n</root>";
    assert_eq!(out, expect);
    assert_eq!(
        minify(Language::Xml, &out).unwrap(),
        r#"<?xml version="1.0"?><root a="1"><item id="x">text</item><empty/><!-- c --><p><b>bold</b></p></root>"#
    );
}

#[test]
fn xml_errors_are_positioned() {
    let e = beautify(Language::Xml, "<a>\n<b></a>", I2).unwrap_err();
    assert_eq!(e.line, 2);
    let e = beautify(Language::Xml, "<a><b>", I2).unwrap_err();
    assert!(e.message.contains("unclosed") || e.message.contains("b"));
}

#[test]
fn html_void_elements_and_scripts() {
    let src = "<html><body><p>hi<br><img src=\"a.png\"></p><script>if (a<b) { x(); }</script></body></html>";
    let out = beautify(Language::Html, src, I2).unwrap();
    assert!(out.contains("<br>"));
    assert!(out.contains("<script>if (a<b) { x(); }</script>"));
    assert!(out.lines().any(|l| l == "      <img src=\"a.png\">"));
}

#[test]
fn graphql_beautify() {
    let src = "query Q($id: ID!, $n: Int = 3) { user(id: $id, filter: {a: 1, b: [1,2]}) { id name ...F friends(first: $n) @include(if: true) { edges { node { id } } } ... on Admin { level } } }\nfragment F on User { email }";
    let out = beautify(Language::GraphQl, src, I2).unwrap();
    let expect = "query Q($id: ID!, $n: Int = 3) {\n  user(id: $id, filter: { a: 1, b: [1, 2] }) {\n    id\n    name\n    ...F\n    friends(first: $n) @include(if: true) {\n      edges {\n        node {\n          id\n        }\n      }\n    }\n    ... on Admin {\n      level\n    }\n  }\n}\n\nfragment F on User {\n  email\n}";
    assert_eq!(out, expect);
    // Idempotent.
    assert_eq!(beautify(Language::GraphQl, &out, I2).unwrap(), out);
    assert_eq!(
        minify(Language::GraphQl, "{ a  b(x: 1) # c\n }").unwrap(),
        "{a b(x:1)}"
    );
}

#[test]
fn graphql_errors() {
    let e = beautify(Language::GraphQl, "{ a {\n b }", I2).unwrap_err();
    assert_eq!((e.line, e.column), (1, 1));
    assert!(beautify(Language::GraphQl, "{ a }}", I2).is_err());
    assert!(beautify(Language::GraphQl, "{ a(x: \"abc) }", I2).is_err());
}

#[test]
fn text_language_is_rejected() {
    assert!(beautify(Language::Text, "x", I2).is_err());
    assert!(beautify(Language::JavaScript, "x", I2).is_err());
}

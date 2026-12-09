//! Highlighting, folding and JSONPath.

use TokenClass::{Attr, Comment, Error, Key, Keyword, Literal, Number, Punct, Tag, Variable};
use rigel_app_core::editor::jsonpath::{filter, path_at_str};
use rigel_app_core::editor::*;
#[allow(non_upper_case_globals)]
const Str: TokenClass = TokenClass::String;

fn toks(lang: Language, src: &str) -> Vec<Vec<(String, TokenClass)>> {
    let b = Buffer::from_str(src);
    let mut h = Highlighter::new(lang);
    (0..b.len_lines())
        .map(|l| {
            let line = b.line_text(l).to_string();
            h.tokens_for_line(&b, l)
                .into_iter()
                .map(|t| (line[t.start..t.end].to_string(), t.class))
                .collect()
        })
        .collect()
}

fn has(line: &[(String, TokenClass)], s: &str, c: TokenClass) -> bool {
    line.iter().any(|(t, k)| t == s && *k == c)
}

#[test]
fn json_tokens() {
    let t = toks(
        Language::Json,
        "{\"a\": \"x{{host}}y\", \"n\": -1.5e3, \"b\": true, \"c\": null, \"d\": {{id}}}",
    );
    let l = &t[0];
    assert!(has(l, "\"a\"", Key));
    assert!(has(l, "\"x", Str));
    assert!(has(l, "{{host}}", Variable));
    assert!(has(l, "y\"", Str));
    assert!(has(l, "-1.5e3", Number));
    assert!(has(l, "true", Literal));
    assert!(has(l, "null", Literal));
    assert!(has(l, "{{id}}", Variable));
    assert!(has(l, "{", Punct));
    assert!(!l.iter().any(|(_, k)| *k == Error));
    let bad = toks(Language::Json, "{\"a\": nope, \"b\": \"unterminated");
    assert!(has(&bad[0], "nope", Error));
    assert!(bad[0].iter().any(|(_, k)| *k == Error));
}

#[test]
fn xml_tokens_with_multiline_state() {
    let t = toks(
        Language::Xml,
        "<a href=\"u\" b='c'>\n<!-- multi\nline -->\n<![CDATA[ x\n]]>text {{v}}</a>",
    );
    assert!(has(&t[0], "a", Tag));
    assert!(has(&t[0], "href", Attr));
    assert!(has(&t[0], "\"u\"", Str));
    assert!(has(&t[1], "<!-- multi", Comment));
    assert!(has(&t[2], "line -->", Comment));
    assert!(has(&t[3], "<![CDATA[ x", Str));
    assert!(has(&t[4], "]]>", Str));
    assert!(has(&t[4], "{{v}}", Variable));
    assert!(has(&t[4], "a", Tag));
}

#[test]
fn js_tokens_templates_regex_comments() {
    let src = "const x = `a ${ {k: 1}.k + `in${2}` } b`; // done\n/* c1\nc2 */ let r = /ab+[/]c/gi; y = a / b / c;\nif (x) return null";
    let t = toks(Language::JavaScript, src);
    assert!(has(&t[0], "const", Keyword));
    assert!(has(&t[0], "`a ", Str));
    assert!(has(&t[0], "${", Punct));
    assert!(has(&t[0], "1", Number));
    assert!(has(&t[0], "// done", Comment));
    assert!(has(&t[0], " b`", Str));
    assert!(has(&t[1], "/* c1", Comment));
    assert!(has(&t[2], "c2 */", Comment));
    assert!(has(&t[2], "/ab+[/]c/gi", Str));
    // Division, not regex.
    assert!(!t[2].iter().any(|(s, k)| s.starts_with("/ b") && *k == Str));
    assert!(has(&t[3], "return", Keyword));
    assert!(has(&t[3], "null", Literal));
}

#[test]
fn js_variable_only_inside_strings() {
    let t = toks(Language::JavaScript, "pm.x = \"{{a}}\"; let o = {{k: 1}};");
    assert!(has(&t[0], "{{a}}", Variable));
    assert!(!has(&t[0], "{{k: 1}}", Variable));
}

#[test]
fn graphql_tokens() {
    let t = toks(
        Language::GraphQl,
        "query Q($id: ID!) { user(id: $id) { name } } # c\n\"\"\"doc\nmore\"\"\"",
    );
    assert!(has(&t[0], "query", Keyword));
    assert!(has(&t[0], "$id", Attr));
    assert!(has(&t[0], "id", Key));
    assert!(has(&t[0], "# c", Comment));
    assert!(has(&t[1], "\"\"\"doc", Str));
    assert!(has(&t[2], "more\"\"\"", Str));
}

#[test]
fn state_is_resumable_and_invalidated_by_edits() {
    let mut d = Document::new("/* a\nb\nc */ x\ny");
    let mut h = Highlighter::new(Language::JavaScript);
    // Jump straight to line 3 without asking for earlier lines.
    let l3 = h.tokens_for_line(d.buffer(), 3);
    assert!(l3.is_empty());
    let l2 = h.tokens_for_line(d.buffer(), 2);
    assert_eq!(l2[0].class, Comment);
    // Close the comment on line 0: line 1 is no longer inside a comment.
    d.drain_changes();
    d.set_selections(Selections::single(Selection::caret(4)));
    d.insert("*/");
    for c in d.drain_changes() {
        h.apply_change(&c);
    }
    assert_eq!(h.cached_lines(), 0);
    let l1 = h.tokens_for_line(d.buffer(), 1);
    assert!(l1.iter().all(|t| t.class != Comment));
}

#[test]
fn only_requested_lines_are_lexed_for_json() {
    let big = "{\"k\": 1}\n".repeat(100_000);
    let b = Buffer::from_str(&big);
    let mut h = Highlighter::new(Language::Json);
    let r = h.tokenize_range(&b, 50_000..50_060);
    assert_eq!(r.len(), 60);
    assert_eq!(h.cached_lines(), 0, "JSON needs no prefix scan");
}

#[test]
fn very_long_lines_are_capped() {
    let line = format!("[{}]", "1,".repeat(100_000));
    let b = Buffer::from_str(&line);
    let mut h = Highlighter::new(Language::Json);
    let t = h.tokens_for_line(&b, 0);
    assert!(t.last().unwrap().end <= highlight::MAX_TOKENIZED_LINE);
}

// ---- folding --------------------------------------------------------------

#[test]
fn json_folds_and_row_mapping() {
    let src =
        "{\n  \"a\": [\n    1,\n    2\n  ],\n  \"s\": \"}{\",\n  \"o\": {\n    \"x\": 1\n  }\n}";
    let b = Buffer::from_str(src);
    let idx = FoldIndex::build(&b, Language::Json);
    let r: Vec<_> = idx
        .all()
        .iter()
        .map(|r| (r.start_line, r.end_line))
        .collect();
    assert_eq!(r, vec![(0, 9), (1, 4), (6, 8)]);
    assert_eq!(idx.fold_ranges(1..7).len(), 2);
    assert_eq!(idx.fold_ranges(2..6).len(), 0);

    let mut f = FoldState::new();
    assert!(f.toggle(&idx, 1));
    assert!(f.toggle(&idx, 6));
    assert!(!f.toggle(&idx, 2));
    assert_eq!(f.visible_rows(10), 10 - 3 - 2);
    // Rows: 0:{ 1:"a"[ (fold) 2:"s" 3:"o"{ (fold) 4:}
    assert_eq!(f.row_to_line(0), 0);
    assert_eq!(f.row_to_line(2), 5);
    assert_eq!(f.row_to_line(3), 6);
    assert_eq!(f.row_to_line(4), 9);
    assert_eq!(f.line_to_row(5), 2);
    assert_eq!(f.line_to_row(3), 1); // hidden line maps to its fold row
    assert_eq!(f.line_to_row(9), 4);
    assert!(f.is_hidden(2) && !f.is_hidden(1));
    // Collapsing the outer fold absorbs inner ones.
    f.collapse(idx.range_at(0).unwrap());
    assert_eq!(f.collapsed().len(), 1);
    assert_eq!(f.visible_rows(10), 1);
}

#[test]
fn xml_and_js_folds() {
    let x = Buffer::from_str("<a>\n  <b>\n    <c/>\n  </b>\n  <br>\n</a>");
    let idx = FoldIndex::build(&x, Language::Xml);
    let r: Vec<_> = idx
        .all()
        .iter()
        .map(|r| (r.start_line, r.end_line))
        .collect();
    assert_eq!(r, vec![(0, 5), (1, 3)]);

    let j = Buffer::from_str(
        "function f(a,\n  b) {\n  if (x) {\n    y();\n  }\n}\n// }\nconst s = \"{\";",
    );
    let idx = FoldIndex::build(&j, Language::JavaScript);
    let r: Vec<_> = idx
        .all()
        .iter()
        .map(|r| (r.start_line, r.end_line))
        .collect();
    assert_eq!(r, vec![(0, 1), (1, 5), (2, 4)]);
}

#[test]
fn fold_ranges_shift_on_edits() {
    let mut d = Document::new("{\n  \"a\": {\n    \"b\": 1\n  }\n}");
    let mut idx = FoldIndex::build(d.buffer(), Language::Json);
    let mut st = FoldState::new();
    st.toggle(&idx, 1);
    d.drain_changes();
    d.set_selections(Selections::single(Selection::caret(2)));
    d.insert("\n\n"); // two new lines before the fold
    for c in d.drain_changes() {
        idx.apply_change(&c);
        st.apply_change(&c);
    }
    assert!(!idx.is_stale());
    assert_eq!(
        st.collapsed()[0],
        FoldRange {
            start_line: 3,
            end_line: 5
        }
    );
    d.insert("{");
    for c in d.drain_changes() {
        idx.apply_change(&c);
    }
    assert!(idx.is_stale());
}

// ---- JSONPath -------------------------------------------------------------

#[test]
fn path_at_cursor() {
    let src = "{\n  \"items\": [\n    {\"id\": 7, \"na me\": \"x\"},\n    {\"id\": 8}\n  ],\n  \"k\": 1\n}";
    let at = |needle: &str, off: usize| {
        let p = src.find(needle).unwrap() + off;
        path_at(&Buffer::from_str(src), p)
    };
    assert_eq!(at("7", 1), "$.items[0].id");
    assert_eq!(at("\"id\": 8", 7), "$.items[1].id");
    assert_eq!(at("\"na me\"", 3), "$.items[0]['na me']");
    assert_eq!(at("\"x\"", 2), "$.items[0]['na me']");
    assert_eq!(at("\"k\"", 0), "$");
    assert_eq!(at("1\n}", 1), "$.k");
    assert_eq!(path_at_str(""), "$");
    let b = Buffer::from_str(src);
    assert_eq!(path_at(&b, src.find('7').unwrap() + 1), "$.items[0].id");
}

const STORE: &str = r#"{"store":{"book":[
 {"title":"A","price":8.95,"cat":"ref","tags":["x"]},
 {"title":"B","price":12.99,"cat":"fic"},
 {"title":"C","price":8.99,"cat":"fic","tags":[]},
 {"title":"D","price":22.99,"cat":"fic"}],
 "bicycle":{"color":"red","price":19.95}},"n":1.50}"#;

fn run(path: &str) -> Vec<String> {
    let out = filter(STORE, path).unwrap();
    let v: serde_json::Value = serde_json::from_str(&out.text).unwrap();
    assert_eq!(v.as_array().unwrap().len(), out.count);
    v.as_array()
        .unwrap()
        .iter()
        .map(|x| x.to_string())
        .collect()
}

#[test]
fn jsonpath_selectors() {
    assert_eq!(
        run("$.store.book[*].title"),
        ["\"A\"", "\"B\"", "\"C\"", "\"D\""]
    );
    assert_eq!(run("$.store.book[0].title"), ["\"A\""]);
    assert_eq!(run("$.store.book[-1].title"), ["\"D\""]);
    assert_eq!(run("$['store']['bicycle']['color']"), ["\"red\""]);
    assert_eq!(run("$.store.book[1:3].title"), ["\"B\"", "\"C\""]);
    assert_eq!(run("$.store.book[::2].title"), ["\"A\"", "\"C\""]);
    assert_eq!(run("$.store.book[0,3].title"), ["\"A\"", "\"D\""]);
    assert_eq!(run("$..price").len(), 5);
    assert_eq!(run("$.store.*.length").len(), 0);
    assert_eq!(run("$.nope"), Vec::<String>::new());
    assert_eq!(run("store.bicycle.color"), ["\"red\""]);
}

#[test]
fn jsonpath_filters() {
    assert_eq!(
        run("$.store.book[?(@.price < 10)].title"),
        ["\"A\"", "\"C\""]
    );
    assert_eq!(
        run("$.store.book[?(@.cat == 'fic' && @.price > 10)].title"),
        ["\"B\"", "\"D\""]
    );
    assert_eq!(run("$.store.book[?(@.tags)].title"), ["\"A\"", "\"C\""]);
    assert_eq!(run("$.store.book[?(!@.tags)].title"), ["\"B\"", "\"D\""]);
    assert_eq!(
        run("$.store.book[?(@.title == 'A' || @.title == 'D')].price"),
        ["8.95", "22.99"]
    );
    assert_eq!(
        run("$.store.book[?(@.title =~ /^[ab]$/i)].title"),
        ["\"A\"", "\"B\""]
    );
    assert_eq!(run("$.store.book[?@.price >= 22.99].title"), ["\"D\""]);
}

#[test]
fn jsonpath_keeps_source_text() {
    let out = filter(STORE, "$.n").unwrap();
    assert!(out.text.contains("1.50"));
    let doc = jsonpath::filter_document(&Buffer::from_str(STORE), "$.n").unwrap();
    assert!(doc.is_read_only());
}

#[test]
fn jsonpath_errors() {
    assert!(filter(STORE, "$.store.book[").is_err());
    assert!(filter(STORE, "$.store.book[?(@.x <)]").is_err());
    assert!(filter("{\"a\":", "$.a").is_err());
    let e = filter(STORE, "$.a..").unwrap_err();
    assert_eq!(e.line, 1);
}

#[test]
fn python_tokens_strings_fstrings_decorators() {
    let src = "@pytest.fixture\ndef check(resp):  # look\n    x = f\"id={resp['id']:>4} {{lit}}\"\n    pm.test(\"ok\", lambda: pm.expect(0x1F + 1.5e3).to.be.above(None))\ns = r'''raw\nstill \\n''' + b\"{{host}}\"\nif True and not x: return self";
    let t = toks(Language::Python, src);
    assert!(has(&t[0], "@pytest.fixture", Attr));
    assert!(has(&t[1], "def", Keyword));
    assert!(has(&t[1], "check", Tag));
    assert!(has(&t[1], "# look", Comment));
    // f-string: text segments are strings, the replacement field is code.
    assert!(has(&t[2], "f\"id=", Str));
    assert!(has(&t[2], "{", Punct));
    assert!(has(&t[2], "'id'", Str));
    assert!(has(&t[2], "4", Number));
    assert!(has(&t[3], "pm", Key));
    assert!(has(&t[3], "lambda", Keyword));
    assert!(has(&t[3], "\"ok\"", Str));
    assert!(has(&t[3], "0x1F", Number));
    assert!(has(&t[3], "1.5e3", Number));
    assert!(has(&t[3], "None", Literal));
    // A triple-quoted raw string spans lines.
    assert!(has(&t[4], "r'''raw", Str));
    assert!(has(&t[5], "still \\n'''", Str));
    assert!(has(&t[5], "{{host}}", Variable));
    assert!(has(&t[6], "if", Keyword));
    assert!(has(&t[6], "True", Literal));
    assert!(has(&t[6], "not", Keyword));
    assert!(has(&t[6], "self", Key));
    // `{{...}}` outside strings is code, not a variable.
    let code = toks(Language::Python, "d = {{1: 2}}");
    assert!(!code[0].iter().any(|(_, k)| *k == Variable));
}

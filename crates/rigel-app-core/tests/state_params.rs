use rigel_app_core::state::RequestDraft;
use rigel_app_core::state::bulk::{from_bulk, to_bulk};
use rigel_app_core::state::draft::Table;
use rigel_app_core::state::encoding::{decode_wire, normalize_wire};
use rigel_app_core::state::params::*;
use rigel_model::{KeyValue, Request};

/// Tiny deterministic RNG (xorshift) for property-style tests.
struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn below(&mut self, n: usize) -> usize {
        (self.next() % n as u64) as usize
    }
    fn pick<'a>(&mut self, items: &[&'a str]) -> &'a str {
        items[self.below(items.len())]
    }
    fn word(&mut self, alphabet: &[&str], max: usize) -> String {
        let n = self.below(max + 1);
        (0..n).map(|_| self.pick(alphabet)).collect()
    }
}

const WIRE: &[&str] = &[
    "a", "b", "z", "0", "-", "_", ".", "%20", "%2F", "+", "~", "{{v}}",
];
const ANY: &[&str] = &[
    "a", " ", "&", "=", "#", "%", "%4", "%41", "é", "{{x}}", "{{", "}}", "/", "?", ":", "+", "\"",
    "<",
];

fn kv(k: &str, v: &str, enabled: bool) -> KeyValue {
    KeyValue {
        key: k.into(),
        value: v.into(),
        enabled,
        description: None,
    }
}

#[test]
fn split_url_basics() {
    let p = split_url("https://h/p?a=1&b=2#frag");
    assert_eq!(p.base, "https://h/p");
    assert_eq!(p.query.as_deref(), Some("a=1&b=2"));
    assert_eq!(p.fragment.as_deref(), Some("frag"));
    let p = split_url("https://h/p#x?not=query");
    assert_eq!(p.query, None);
    assert_eq!(p.fragment.as_deref(), Some("x?not=query"));
    // `?` inside a variable is not a query separator.
    let p = split_url("{{base?x}}/p?a=1");
    assert_eq!(p.base, "{{base?x}}/p");
    assert_eq!(p.query.as_deref(), Some("a=1"));
}

#[test]
fn parse_query_keeps_duplicates_order_and_empties() {
    let q = parse_query("a=1&a=2&&b&c=&=v&d=x=y");
    let want: Vec<(String, String)> = [
        ("a", "1"),
        ("a", "2"),
        ("b", ""),
        ("c", ""),
        ("", "v"),
        ("d", "x=y"),
    ]
    .iter()
    .map(|(k, v)| (k.to_string(), v.to_string()))
    .collect();
    assert_eq!(q, want);
}

#[test]
fn wire_encoding_is_preserved_verbatim_from_url() {
    let mut d = RequestDraft::new(Request::new("r", "GET", "https://h/p"));
    d.set_url_text("https://h/p?q=a%20b&r=%E2%9C%93&s=a+b&t={{v}}");
    let p = &d.request().params;
    assert_eq!(p[0].value, "a%20b");
    assert_eq!(p[1].value, "%E2%9C%93");
    assert_eq!(p[2].value, "a+b");
    assert_eq!(p[3].value, "{{v}}");
    assert_eq!(d.request().url, "https://h/p");
    assert_eq!(
        d.url_text(),
        "https://h/p?q=a%20b&r=%E2%9C%93&s=a+b&t={{v}}"
    );
}

#[test]
fn table_edit_normalizes_and_regenerates_url() {
    let mut d = RequestDraft::new(Request::new("r", "GET", "https://h/p"));
    d.add_row(Table::Params, "q", "a b&c=d");
    d.add_row(Table::Params, "n", "é");
    assert_eq!(d.request().params[0].value, "a%20b%26c%3Dd");
    assert_eq!(d.url_text(), "https://h/p?q=a%20b%26c%3Dd&n=%C3%A9");
    assert_eq!(decode_wire(&d.request().params[1].value), "é");
}

#[test]
fn disabled_and_blank_rows_survive_url_edits_in_place() {
    let mut r = Request::new("r", "GET", "https://h/p");
    r.params = vec![
        kv("a", "1", true),
        kv("off", "x", false),
        kv("b", "2", true),
        kv("", "", true),
    ];
    let mut d = RequestDraft::new(r);
    assert_eq!(d.url_text(), "https://h/p?a=1&b=2");
    // User appends a param in the URL.
    d.set_url_text("https://h/p?a=1&b=2&c=3");
    let keys: Vec<_> = d.request().params.iter().map(|p| p.key.as_str()).collect();
    assert_eq!(
        keys,
        ["a", "off", "b", "c", ""]
            .map(String::from)
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>()
    );
    assert!(!d.request().params[1].enabled);
    // User removes the whole query: only non-URL rows remain.
    d.set_url_text("https://h/p");
    let keys: Vec<_> = d.request().params.iter().map(|p| p.key.clone()).collect();
    assert_eq!(keys, vec!["off", ""]);
}

#[test]
fn disabling_a_row_removes_it_from_url_and_back() {
    let mut d = RequestDraft::new(Request::new("r", "GET", "https://h/p?a=1&b=2"));
    d.set_url_text("https://h/p?a=1&b=2");
    d.set_row_enabled(Table::Params, 0, false);
    assert_eq!(d.url_text(), "https://h/p?b=2");
    d.set_row_enabled(Table::Params, 0, true);
    assert_eq!(d.url_text(), "https://h/p?a=1&b=2");
}

#[test]
fn url_edit_keeps_descriptions() {
    let mut d = RequestDraft::new(Request::new("r", "GET", "https://h/p"));
    d.set_url_text("https://h/p?a=1&b=2");
    d.edit_request(|r| r.params[1].description = Some("bee".into()));
    d.set_url_text("https://h/p?b=2&a=1&b=9");
    let b: Vec<_> = d
        .request()
        .params
        .iter()
        .filter(|p| p.key == "b")
        .map(|p| p.description.clone())
        .collect();
    assert_eq!(b[0].as_deref(), Some("bee"));
}

#[test]
fn fragment_is_not_stored_but_kept_in_url_text() {
    let mut d = RequestDraft::new(Request::new("r", "GET", ""));
    d.set_url_text("https://h/p?a=1#top");
    assert_eq!(d.request().url, "https://h/p");
    d.add_row(Table::Params, "b", "2");
    assert_eq!(d.url_text(), "https://h/p?a=1&b=2#top");
}

#[test]
fn path_variables_sync_and_keep_values() {
    assert_eq!(
        extract_path_vars("https://h:8080/users/:id/posts/:postId"),
        ["id", "postId"]
    );
    assert!(extract_path_vars("https://h:8080").is_empty());
    assert!(extract_path_vars("localhost:3000/x").is_empty());
    assert_eq!(extract_path_vars("{{base}}/a/:x/:x"), ["x"]);
    let mut d = RequestDraft::new(Request::new("r", "GET", ""));
    d.set_url_text("https://h/users/:id?a=1");
    assert_eq!(d.path_vars().len(), 1);
    d.set_path_var(0, "42");
    d.set_url_text("https://h/users/:id/x/:other?a=1&b=2");
    assert_eq!(d.path_vars()[0].value, "42");
    assert_eq!(d.path_vars()[1].key, "other");
    assert_eq!(d.url_with_path_vars(), "https://h/users/42/x/:other");
    // Editing params never touches path vars.
    d.add_row(Table::Params, "c", "3");
    assert_eq!(d.path_vars()[0].value, "42");
    // Removing the variable from the URL drops it.
    d.set_url_text("https://h/users");
    assert!(d.path_vars().is_empty());
}

#[test]
fn normalize_is_idempotent_and_decode_inverts_it() {
    let mut rng = Rng(0x9E3779B97F4A7C15);
    for _ in 0..2000 {
        let s = rng.word(ANY, 12);
        let n = normalize_wire(&s);
        assert_eq!(normalize_wire(&n), n, "idempotent for {s:?}");
        if !s.contains("{{") {
            assert!(!n.contains(' ') && !n.contains('&') && !n.contains('#'));
        }
        if !s.contains('%') {
            assert_eq!(decode_wire(&n), s, "decode inverts for {s:?}");
        }
    }
}

#[test]
fn property_url_to_params_to_url_is_identity() {
    let mut rng = Rng(42);
    for _ in 0..1500 {
        let n = rng.below(6);
        let mut url = String::from("https://h/p");
        if n > 0 {
            url.push('?');
        }
        for i in 0..n {
            if i > 0 {
                url.push('&');
            }
            let k = rng.word(WIRE, 4);
            let v = rng.word(WIRE, 4);
            // Skip fully-empty segments, which the model drops.
            let k = if k.is_empty() && v.is_empty() {
                "k".to_owned()
            } else {
                k
            };
            url.push_str(&k);
            if !v.is_empty() || rng.below(2) == 0 && !k.is_empty() {
                url.push('=');
                url.push_str(&v);
            }
        }
        let mut d = RequestDraft::new(Request::new("r", "GET", ""));
        d.set_url_text(&url);
        // Regenerating the URL from the table gives the same enabled rows.
        let mut d2 = RequestDraft::new(Request::new("r", "GET", "https://h/p"));
        d2.apply_bulk(Table::Params, &d.bulk_text(Table::Params));
        let again = d2.url_text().to_owned();
        let mut d3 = RequestDraft::new(Request::new("r", "GET", ""));
        d3.set_url_text(&again);
        let strip = |ps: &[KeyValue]| -> Vec<(String, String)> {
            ps.iter()
                .map(|p| (p.key.clone(), p.value.clone()))
                .collect()
        };
        assert_eq!(
            strip(&d3.request().params),
            strip(&d.request().params),
            "url={url} again={again}"
        );
    }
}

#[test]
fn property_random_table_edits_keep_url_and_table_consistent() {
    let mut rng = Rng(7);
    for _ in 0..300 {
        let mut d = RequestDraft::new(Request::new("r", "GET", "https://h/p"));
        for _ in 0..20 {
            let len = d.request().params.len();
            match rng.below(5) {
                0 => {
                    let (k, v) = (rng.word(ANY, 3), rng.word(ANY, 3));
                    d.add_row(Table::Params, &k, &v);
                }
                1 if len > 0 => {
                    let i = rng.below(len);
                    let (k, v) = (rng.word(ANY, 3), rng.word(ANY, 3));
                    d.set_row(Table::Params, i, &k, &v);
                }
                2 if len > 0 => {
                    let i = rng.below(len);
                    let on = rng.below(2) == 0;
                    d.set_row_enabled(Table::Params, i, on);
                }
                3 if len > 0 => {
                    d.remove_row(Table::Params, rng.below(len));
                }
                _ if len > 1 => {
                    d.move_row(Table::Params, rng.below(len), rng.below(len));
                }
                _ => {}
            }
            // Re-parsing the displayed URL reproduces the URL rows exactly,
            // and keeps the non-URL rows in place.
            let before: Vec<KeyValue> = d.request().params.clone();
            let text = d.url_text().to_owned();
            let mut probe = RequestDraft::new(d.request().clone());
            probe.set_url_text(&text);
            assert_eq!(probe.request().params, before, "text={text}");
        }
    }
}

#[test]
fn bulk_round_trip_with_disabled_rows() {
    let rows = vec![
        kv("Accept", "application/json", true),
        kv("X-Off", "1", false),
        kv("Empty", "", true),
        kv("Spaced", "  two  ", true),
        kv("Url", "http://x:80/y", true),
    ];
    let text = to_bulk(&rows);
    assert!(text.contains("// X-Off: 1"));
    assert_eq!(from_bulk(&text, &[]), rows);
}

#[test]
fn bulk_parsing_is_lenient() {
    let rows = from_bulk("a:1\r\n\r\n  // b : 2\nplain\n", &[]);
    assert_eq!(rows.len(), 3);
    assert_eq!((rows[0].key.as_str(), rows[0].value.as_str()), ("a", "1"));
    assert!(!rows[1].enabled);
    assert_eq!((rows[1].key.as_str(), rows[1].value.as_str()), ("b", "2"));
    assert_eq!(
        (rows[2].key.as_str(), rows[2].value.as_str()),
        ("plain", "")
    );
}

#[test]
fn property_bulk_round_trip() {
    let mut rng = Rng(99);
    let keyset = ["a", "B", "-", "x1", "_", "Y"];
    let valset = ["a", " ", "1", ":", "/", "//", "é", "{{v}}", "  "];
    for _ in 0..1000 {
        let n = rng.below(6);
        let rows: Vec<KeyValue> = (0..n)
            .map(|_| {
                let key = format!("k{}", rng.word(&keyset, 4));
                // A leading space in a value is kept (only one space after `:` is stripped).
                KeyValue {
                    key,
                    value: rng.word(&valset, 5),
                    enabled: rng.below(3) != 0,
                    description: None,
                }
            })
            .collect();
        assert_eq!(from_bulk(&to_bulk(&rows), &[]), rows);
    }
}

#[test]
fn bulk_edit_through_draft_syncs_url_and_keeps_descriptions() {
    let mut d = RequestDraft::new(Request::new("r", "GET", "https://h/p"));
    d.edit_request(|r| {
        r.params = vec![KeyValue {
            description: Some("d".into()),
            ..kv("a", "1", true)
        }]
    });
    d.apply_bulk(Table::Params, "a: 1\n// off: x\nb: two words");
    assert_eq!(d.url_text(), "https://h/p?a=1&b=two%20words");
    assert_eq!(d.request().params[0].description.as_deref(), Some("d"));
    assert!(!d.request().params[1].enabled);
    assert_eq!(
        d.bulk_text(Table::Params),
        "a: 1\n// off: x\nb: two%20words"
    );
}

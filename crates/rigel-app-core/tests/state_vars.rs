use rigel_app_core::state::variables::{MASK, completion_prefix, find_spans};
use rigel_app_core::state::{VarContext, VarScope};
use rigel_engine::interpolate;
use rigel_model::Variable;
use rigel_script::VariableScopes;

fn var(k: &str, v: &str, secret: bool) -> Variable {
    Variable {
        description: Default::default(),
        key: k.into(),
        value: v.into(),
        secret,
        enabled: true,
        ..Default::default()
    }
}

fn ctx() -> VarContext {
    let mut c = VarContext::default();
    c.add_variables(
        VarScope::Global,
        &[var("host", "global.example", false), var("g", "1", false)],
    );
    c.add_variables(
        VarScope::Collection,
        &[
            var("host", "coll.example", false),
            var("token", "tk-secret", true),
        ],
    );
    c.add_variables(
        VarScope::Environment,
        &[
            var("host", "env.example", false),
            var("base", "https://{{host}}/v1", false),
            var("pw", "hunter2", true),
            Variable {
                enabled: false,
                ..var("off", "x", false)
            },
        ],
    );
    c.add_variables(VarScope::Local, &[var("id", "42", false)]);
    c
}

#[test]
fn spans_match_the_engine_parser() {
    let cases = [
        "{{a}} and {{ b }} and {{c",
        "{{{{id}}}}",
        "{{}} {{ }} {{a}}",
        "x{{a}}{{b}}y",
        "{{a}",
        "{{a{{b}}",
        "ünï {{ü}} ok",
    ];
    for text in cases {
        let spans = find_spans(text);
        // Engine view: replace exactly the spans we found with "<N>" and nothing else
        // should change when interpolating a scope that defines every name.
        let mut scopes = VariableScopes::default();
        for s in &spans {
            scopes.local.insert(s.name.clone(), "<N>".into());
        }
        let mut expected = String::new();
        let mut last = 0;
        for s in &spans {
            expected.push_str(&text[last..s.start]);
            expected.push_str("<N>");
            last = s.end;
        }
        expected.push_str(&text[last..]);
        assert_eq!(interpolate(text, &scopes), expected, "text={text:?}");
    }
    let spans = find_spans("a {{ b }} c");
    assert_eq!(
        (spans[0].start, spans[0].end, spans[0].name.as_str()),
        (2, 9, "b")
    );
}

#[test]
fn resolves_with_engine_precedence_and_reports_scope() {
    let c = ctx();
    let r = c.resolve_spans("{{host}} {{id}} {{g}} {{base}}");
    assert_eq!(r[0].scope, Some(VarScope::Environment));
    assert_eq!(r[0].value.as_deref(), Some("env.example"));
    assert_eq!(r[1].scope, Some(VarScope::Local));
    assert_eq!(r[2].scope, Some(VarScope::Global));
    assert_eq!(
        r[3].value.as_deref(),
        Some("https://env.example/v1"),
        "nested vars resolve"
    );
    // Agrees with the engine's own resolve().
    for name in ["host", "id", "g", "token", "missing"] {
        assert_eq!(c.resolve_name(name).map(|x| x.1), c.scopes().resolve(name));
    }
}

#[test]
fn data_scope_beats_environment() {
    let mut c = ctx();
    c.add_variables(VarScope::Data, &[var("host", "data.example", false)]);
    let r = &c.resolve_spans("{{host}}")[0];
    assert_eq!(r.scope, Some(VarScope::Data));
}

#[test]
fn unresolved_spans_are_flagged() {
    let c = ctx();
    let un = c.unresolved("{{host}}/{{nope}}/{{ off }}/{{$bogus}}/{{$guid}}");
    let names: Vec<_> = un.iter().map(|s| s.name.as_str()).collect();
    assert_eq!(
        names,
        ["nope", "off", "$bogus"],
        "disabled vars are not defined"
    );
}

#[test]
fn dynamic_variables_resolve() {
    let c = ctx();
    let r = &c.resolve_spans("{{$guid}}")[0];
    assert_eq!(r.scope, Some(VarScope::Dynamic));
    assert_eq!(r.value.as_ref().map(String::len), Some(36));
}

#[test]
fn secrets_are_masked_everywhere() {
    let mut c = ctx();
    let r = &c.resolve_spans("{{token}}")[0];
    assert!(r.secret);
    assert_eq!(r.value.as_deref(), Some(MASK));
    // A non-secret variable that references a secret does not leak it.
    c.add_variables(
        VarScope::Environment,
        &[var("auth", "Bearer {{pw}}", false)],
    );
    let r = &c.resolve_spans("{{auth}}")[0];
    assert_eq!(r.value.as_deref(), Some(format!("Bearer {MASK}").as_str()));
    for cand in c.complete("") {
        assert!(!cand.preview.contains("hunter2") && !cand.preview.contains("tk-secret"));
    }
    assert!(c.is_secret("pw") && !c.is_secret("host"));
}

#[test]
fn a_secret_loses_to_a_higher_precedence_plain_value() {
    let mut c = ctx();
    c.add_variables(VarScope::Local, &[var("token", "plain", false)]);
    let r = &c.resolve_spans("{{token}}")[0];
    assert!(!r.secret);
    assert_eq!(r.value.as_deref(), Some("plain"));
}

#[test]
fn autocomplete_ranks_prefix_before_substring() {
    let c = ctx();
    let names = |p: &str| {
        c.complete(p)
            .into_iter()
            .map(|c| c.name)
            .collect::<Vec<_>>()
    };
    assert_eq!(names("ho"), ["host"]);
    assert_eq!(
        names("o"),
        ["host", "token"],
        "substring matches follow, shorter first"
    );
    let all = names("");
    assert!(all.contains(&"$guid".to_owned()) && all.contains(&"base".to_owned()));
    assert!(!all.contains(&"off".to_owned()));
    // Each name once, with the winning scope.
    assert_eq!(all.iter().filter(|n| *n == "host").count(), 1);
    assert_eq!(c.complete("host")[0].scope, VarScope::Environment);
    let dollars = names("$ra");
    assert!(!dollars.is_empty() && dollars.iter().all(|n| n.starts_with("$ra")));
    assert!(names("zzz").is_empty());
    assert_eq!(names("HO"), ["host"], "case-insensitive");
}

#[test]
fn completion_context_detects_open_braces() {
    assert_eq!(completion_prefix("https://{{ho", 12), Some((10, "ho")));
    assert_eq!(completion_prefix("https://{{ho", 10), Some((10, "")));
    assert_eq!(completion_prefix("{{a}} x", 7), None);
    assert_eq!(completion_prefix("no braces", 3), None);
    assert_eq!(completion_prefix("{{a}} {{b", 9), Some((8, "b")));
    assert_eq!(completion_prefix("é{{x", 1), None, "not a char boundary");
}

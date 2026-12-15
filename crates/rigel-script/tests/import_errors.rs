//! What a script sees when it uses `import` or an unavailable `require()` module.

use rigel_script::js::QuickJsEngine;
use rigel_script::{
    Limits, Phase, ScriptEngine, ScriptInfo, ScriptInput, ScriptRequest, VariableScopes,
};

fn run(code: &str) -> rigel_script::ScriptOutput {
    let input = ScriptInput {
        phase: Phase::PreRequest,
        variables: VariableScopes::default(),
        request: ScriptRequest {
            method: "GET".into(),
            url: "http://api.test/".into(),
            headers: vec![],
            body: None,
        },
        response: None,
        info: ScriptInfo::default(),
    };
    QuickJsEngine.run(code, &input, &Limits::default()).unwrap()
}

fn error_of(code: &str) -> String {
    run(code).error.unwrap_or_default()
}

fn assert_actionable(err: &str) {
    assert!(
        err.contains("ES `import` is not supported") || err.contains("is not available"),
        "{err}"
    );
    for lib in [
        "lodash",
        "moment",
        "crypto-js",
        "uuid",
        "chai",
        "ajv",
        "tv4",
        "xml2js",
        "csv-parse",
        "cheerio",
    ] {
        assert!(err.contains(lib), "{lib} missing from: {err}");
    }
    assert!(err.contains("Math.random()"), "{err}");
    assert!(
        err.contains("{{$randomInt}}") && err.contains("{{$guid}}"),
        "{err}"
    );
    assert!(err.contains("rigel.faker"), "{err}");
}

#[test]
fn es_imports_explain_themselves() {
    for code in [
        "import random from 'random';",
        "import x from 'y'",
        "import random",
        "import { v4 } from 'uuid'; await 1;",
        "  import * as r from 'random';",
        "const m = await import('uuid');",
        "import('uuid').then(() => 1);",
    ] {
        let err = error_of(code);
        assert!(
            err.contains("ES `import` is not supported in request scripts"),
            "{code}: {err}"
        );
        assert_actionable(&err);
    }
}

#[test]
fn unavailable_require_lists_libraries() {
    for name in ["random", "string", "fs"] {
        let err = error_of(&format!("require('{name}')"));
        assert!(
            err.contains(&format!("module '{name}' is not available")),
            "{err}"
        );
        assert_actionable(&err);
    }
}

#[test]
fn other_syntax_errors_are_untouched() {
    let err = error_of("const x = ;");
    assert!(err.starts_with("SyntaxError"), "{err}");
    assert!(!err.contains("ES `import`"), "{err}");
    for code in [
        "/*\nimport x\n*/ const y = ;",
        "const t = `\nimport x\n`; const y = ;",
        "// import x\nconst y = ;",
    ] {
        let err = error_of(code);
        assert!(err.starts_with("SyntaxError"), "{code}: {err}");
        assert!(!err.contains("ES `import`"), "{code}: {err}");
    }
    // A string that merely mentions import is not a hint trigger.
    let err = error_of("const s = 'import x'; const y = ;");
    assert!(!err.contains("ES `import`"), "{err}");
}

#[test]
fn listed_libraries_and_random_helpers_work() {
    let out = run(r#"const u = require('uuid'); const _ = require('lodash');
           rigel.environment.set('id', typeof u.v4());
           rigel.environment.set('s', rigel.faker.string(6).length);
           rigel.environment.set('d', rigel.faker.digits(12).length);
           rigel.environment.set('r', typeof Math.random());"#);
    assert_eq!(out.error, None);
    assert_eq!(out.variables.environment["s"], "6");
    assert_eq!(out.variables.environment["d"], "12");
}

//! Ready-made script snippets for the sidebar.

/// Which phase a snippet suits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Phase {
    /// Pre-request script.
    Pre,
    /// Post-response (test) script.
    Post,
    /// Either.
    Any,
}

/// One snippet.
#[derive(Debug, Clone, Copy)]
pub struct Snippet {
    /// Sidebar title.
    pub title: &'static str,
    /// Code inserted at the cursor.
    pub code: &'static str,
    /// Where it makes sense.
    pub phase: Phase,
}

const fn sn(title: &'static str, phase: Phase, code: &'static str) -> Snippet {
    Snippet { title, code, phase }
}

/// All snippets.
#[rustfmt::skip]
pub const SNIPPETS: &[Snippet] = &[
    sn("Status is 200", Phase::Post, "pm.test(\"Status is 200\", () => {\n  pm.response.to.have.status(200);\n});"),
    sn("Response time under 500 ms", Phase::Post, "pm.test(\"Response time is under 500 ms\", () => {\n  pm.expect(pm.response.responseTime).to.be.below(500);\n});"),
    sn("Body has JSON field", Phase::Post, "pm.test(\"Body has id\", () => {\n  const body = pm.response.json();\n  pm.expect(body).to.have.property(\"id\");\n});"),
    sn("Header is present", Phase::Post, "pm.test(\"Content-Type is JSON\", () => {\n  pm.expect(pm.response.headers.get(\"Content-Type\")).to.include(\"application/json\");\n});"),
    sn("Set env var from JSON", Phase::Post, "const json = pm.response.json();\npm.environment.set(\"token\", json.token);"),
    sn("Validate JSON schema", Phase::Post, "const Ajv = require(\"ajv\");\nconst ajv = new Ajv();\nconst schema = { type: \"object\", required: [\"id\"] };\npm.test(\"Schema is valid\", () => {\n  pm.expect(ajv.validate(schema, pm.response.json())).to.be.true;\n});"),
    sn("Set a timestamp variable", Phase::Pre, "pm.variables.set(\"timestamp\", new Date().toISOString());"),
    sn("Add a request header", Phase::Pre, "pm.request.headers.upsert({ key: \"X-Request-Id\", value: require(\"uuid\").v4() });"),
    sn("Send a request first", Phase::Pre, "pm.sendRequest(\"{{base_url}}/health\", (err, res) => {\n  if (err) { console.error(err); return; }\n  pm.environment.set(\"health\", res.code);\n});"),
    sn("Skip this request", Phase::Pre, "if (!pm.environment.get(\"token\")) {\n  pm.execution.skipRequest();\n}"),
    sn("Log a value", Phase::Any, "console.log(pm.response.json());"),
];

/// Snippets to list for a phase (phase-specific first, then `Any`).
pub fn for_phase(phase: Phase) -> Vec<&'static Snippet> {
    SNIPPETS
        .iter()
        .filter(|s| s.phase == phase)
        .chain(SNIPPETS.iter().filter(|s| s.phase == Phase::Any))
        .collect()
}

/// Shape snippet `code` for insertion after `before` (the text preceding the
/// cursor): start on a fresh line and end with a newline.
pub fn prepare(before: &str, code: &str) -> String {
    let mut out = String::with_capacity(code.len() + 2);
    if !before.is_empty() && !before.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(code);
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepare_adds_newlines_only_when_needed() {
        assert_eq!(prepare("", "x();"), "x();\n");
        assert_eq!(prepare("a;\n", "x();"), "x();\n");
        assert_eq!(prepare("a;", "x();"), "\nx();\n");
    }

    #[test]
    fn insertion_into_text() {
        let text = "a;\nb;";
        let cursor = 2; // after "a;"
        let ins = prepare(&text[..cursor], SNIPPETS[0].code);
        let out = format!("{}{}{}", &text[..cursor], ins, &text[cursor..]);
        assert!(out.starts_with("a;\npm.test(\"Status is 200\""));
        assert!(out.ends_with("});\n\nb;"));
    }

    #[test]
    fn phase_filtering() {
        let pre = for_phase(Phase::Pre);
        assert!(pre.iter().all(|s| s.phase != Phase::Post));
        assert!(pre.iter().any(|s| s.title == "Skip this request"));
        let post = for_phase(Phase::Post);
        assert!(post.iter().any(|s| s.title == "Set env var from JSON"));
        assert!(post.iter().all(|s| s.phase != Phase::Pre));
    }

    #[test]
    fn titles_unique_and_code_nonempty() {
        let mut seen = std::collections::HashSet::new();
        for s in SNIPPETS {
            assert!(seen.insert(s.title));
            assert!(!s.code.trim().is_empty());
        }
    }
}

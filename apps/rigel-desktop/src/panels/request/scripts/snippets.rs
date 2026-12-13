//! Ready-made script snippets for the sidebar (JavaScript and Python).

use rigel_model::ScriptLang;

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
    /// Language the code is written in.
    pub lang: ScriptLang,
}

const fn sn(title: &'static str, phase: Phase, code: &'static str) -> Snippet {
    Snippet {
        title,
        code,
        phase,
        lang: ScriptLang::Js,
    }
}

const fn py(title: &'static str, phase: Phase, code: &'static str) -> Snippet {
    Snippet {
        title,
        code,
        phase,
        lang: ScriptLang::Python,
    }
}

/// All snippets.
#[rustfmt::skip]
pub const SNIPPETS: &[Snippet] = &[
    sn("Status is 200", Phase::Post, "rigel.test(\"Status is 200\", () => {\n  rigel.response.to.have.status(200);\n});"),
    sn("Response time under 500 ms", Phase::Post, "rigel.test(\"Response time is under 500 ms\", () => {\n  rigel.expect(rigel.response.responseTime).to.be.below(500);\n});"),
    sn("Body has JSON field", Phase::Post, "rigel.test(\"Body has id\", () => {\n  const body = rigel.response.json();\n  rigel.expect(body).to.have.property(\"id\");\n});"),
    sn("Header is present", Phase::Post, "rigel.test(\"Content-Type is JSON\", () => {\n  rigel.expect(rigel.response.headers.get(\"Content-Type\")).to.include(\"application/json\");\n});"),
    sn("Set env var from JSON", Phase::Post, "const json = rigel.response.json();\nrigel.environment.set(\"token\", json.token);"),
    sn("Validate JSON schema", Phase::Post, "const Ajv = require(\"ajv\");\nconst ajv = new Ajv();\nconst schema = { type: \"object\", required: [\"id\"] };\nrigel.test(\"Schema is valid\", () => {\n  rigel.expect(ajv.validate(schema, rigel.response.json())).to.be.true;\n});"),
    sn("Set a timestamp variable", Phase::Pre, "rigel.variables.set(\"timestamp\", new Date().toISOString());"),
    sn("Add a request header", Phase::Pre, "rigel.request.headers.upsert({ key: \"X-Request-Id\", value: require(\"uuid\").v4() });"),
    sn("Send a request first", Phase::Pre, "rigel.sendRequest(\"{{base_url}}/health\", (err, res) => {\n  if (err) { console.error(err); return; }\n  rigel.environment.set(\"health\", res.code);\n});"),
    sn("Skip this request", Phase::Pre, "if (!rigel.environment.get(\"token\")) {\n  rigel.execution.skipRequest();\n}"),
    sn("Log a value", Phase::Any, "console.log(rigel.response.json());"),
    sn("Query the database (rigel.db)", Phase::Post, "const row = rigel.db.one(\"app\", \"SELECT status FROM orders WHERE id = $1\", [rigel.response.json().id]);\nrigel.test(\"Order row is stored\", () => {\n  rigel.expect(row.status).to.equal(\"created\");\n});"),
    sn("Wait for a message (rigel.messages.waitFor)", Phase::Post, "const msg = rigel.messages.waitFor({ source: \"orders\", match: { key: rigel.response.json().id } }, { timeout: 5000 });\nrigel.test(\"Event was published\", () => {\n  rigel.expect(msg).to.exist;\n});"),
    sn("Publish a message (rigel.messages.publish)", Phase::Pre, "rigel.messages.publish({ source: \"orders\", key: \"order-1\", value: JSON.stringify({ id: 1 }) });"),
    sn("Check a file in storage (rigel.storage.get)", Phase::Post, "rigel.test(\"Report was uploaded\", async () => {\n  const f = await rigel.storage.waitFor(\"minio\", \"reports\", \"daily.json\", { timeout: 10000 });\n  rigel.expect(f.contentType).to.equal(\"application/json\");\n  rigel.expect(f.json().rows).to.be.above(0);\n});"),
    sn("Check logs for a line (rigel.logs.expectLine)", Phase::Post, "rigel.test(\"Order was logged\", async () => {\n  await rigel.logs.expectLine(\"loki\", { query: `{app=\"api\"} |= \"${rigel.traces.currentId()}\"`, contains: \"order created\" }, { timeout: 10000 });\n  await rigel.logs.expectNoErrors(\"loki\", { query: `{app=\"api\"}`, since: \"1m\" });\n});"),
    sn("Check a trace span (rigel.traces.expectSpan)", Phase::Post, "rigel.test(\"API span was recorded\", async () => {\n  const span = await rigel.traces.expectSpan(\"jaeger\", { traceId: \"current\", service: \"api\", attributes: { \"http.status_code\": 201 } });\n  rigel.expect(span.error).to.be.false;\n});"),
    sn("Drive a browser (rigel.browser)", Phase::Post, "rigel.test(\"Login works in the browser\", async () => {\n  await rigel.browser.open(\"{{base_url}}/login\");\n  await rigel.browser.fill(\"#email\", \"ava@example.com\");\n  await rigel.browser.click(\"button[type=submit]\");\n  await rigel.browser.waitFor(\"/dashboard\");\n  rigel.expect(await rigel.browser.text(\"h1\")).to.include(\"Welcome\");\n  await rigel.browser.screenshot({ name: \"dashboard\" });\n  await rigel.browser.close();\n});"),
    sn("Wait for an email (rigel.mail.waitFor)", Phase::Post, "const mail = rigel.mail.waitFor({ to: rigel.environment.get(\"email\") }, { timeout: 10000 });\nrigel.test(\"Welcome email arrived\", () => {\n  rigel.expect(mail.subject).to.include(\"Welcome\");\n});"),
    py("Status is 200", Phase::Post, "def check_status():\n    rigel.response.to.have.status(200)\nrigel.test(\"Status is 200\", check_status)"),
    py("Response time under 500 ms", Phase::Post, "def check_time():\n    rigel.expect(rigel.response.response_time).to.be.below(500)\nrigel.test(\"Response time is under 500 ms\", check_time)"),
    py("Body has JSON field", Phase::Post, "def check_body():\n    body = rigel.response.json()\n    rigel.expect(body).to.have.property(\"id\")\nrigel.test(\"Body has id\", check_body)"),
    py("Set env var from JSON", Phase::Post, "rigel.environment.set(\"token\", rigel.response.json()[\"token\"])"),
    py("Query the database (rigel.db)", Phase::Post, "row = rigel.db.one(\"app\", \"SELECT status FROM orders WHERE id = $1\", [rigel.response.json()[\"id\"]])\ndef check_row():\n    rigel.expect(row[\"status\"]).to.equal(\"created\")\nrigel.test(\"Order row is stored\", check_row)"),
    py("Wait for a message (rigel.messages.wait_for)", Phase::Post, "msg = rigel.messages.wait_for(source=\"orders\", match={\"key\": rigel.response.json()[\"id\"]}, timeout=5000)\ndef check_msg():\n    rigel.expect(msg).to.exist\nrigel.test(\"Event was published\", check_msg)"),
    py("Listen to a source first (rigel.messages.listen)", Phase::Pre, "rigel.messages.listen(\"orders\")"),
    py("Wait for an email (rigel.mail.wait_for)", Phase::Post, "mail = rigel.mail.wait_for({\"to\": rigel.environment.get(\"email\")}, timeout=10000)\ndef check_mail():\n    rigel.expect(mail.subject).to.include(\"Welcome\")\nrigel.test(\"Welcome email arrived\", check_mail)"),
    py("Check a file in storage (rigel.storage.get)", Phase::Post, "def check_report():\n    f = rigel.storage.wait_for(\"minio\", \"reports\", \"daily.json\", timeout=10000)\n    rigel.expect(f[\"contentType\"]).to.equal(\"application/json\")\n    rigel.expect(f.json()[\"rows\"]).to.be.above(0)\nrigel.test(\"Report was uploaded\", check_report)"),
    py("Check logs for a line (rigel.logs.expect_line)", Phase::Post, "def check_logs():\n    rigel.logs.expect_line(\"loki\", {\"query\": \"{app=\\\"api\\\"}\", \"contains\": \"order created\"}, timeout=10000)\n    rigel.logs.expect_no_errors(\"loki\", {\"query\": \"{app=\\\"api\\\"}\", \"since\": \"1m\"})\nrigel.test(\"Order was logged\", check_logs)"),
    py("Check a trace span (rigel.traces.expect_span)", Phase::Post, "def check_span():\n    span = rigel.traces.expect_span(\"jaeger\", {\"traceId\": \"current\", \"service\": \"api\", \"attributes\": {\"http.status_code\": 201}})\n    rigel.expect(span[\"error\"]).to.be.false\nrigel.test(\"API span was recorded\", check_span)"),
    py("Drive a browser (rigel.browser)", Phase::Post, "def check_login():\n    rigel.browser.open(\"{{base_url}}/login\")\n    rigel.browser.fill(\"#email\", \"ava@example.com\")\n    rigel.browser.click(\"button[type=submit]\")\n    rigel.browser.wait_for(\"/dashboard\")\n    rigel.expect(rigel.browser.text(\"h1\")).to.include(\"Welcome\")\n    rigel.browser.screenshot(name=\"dashboard\")\n    rigel.browser.close()\nrigel.test(\"Login works in the browser\", check_login)"),
    py("Skip this request", Phase::Pre, "if not rigel.environment.get(\"token\"):\n    rigel.execution.skip_request()"),
    py("Log a value", Phase::Any, "print(rigel.response.json())"),
];

/// Snippets to list for a phase and language (phase-specific first, then `Any`).
pub fn for_phase(phase: Phase, lang: ScriptLang) -> Vec<&'static Snippet> {
    let mine = |s: &&Snippet| s.lang == lang;
    SNIPPETS
        .iter()
        .filter(mine)
        .filter(|s| s.phase == phase)
        .chain(
            SNIPPETS
                .iter()
                .filter(mine)
                .filter(|s| s.phase == Phase::Any),
        )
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
        assert!(out.starts_with("a;\nrigel.test(\"Status is 200\""));
        assert!(out.ends_with("});\n\nb;"));
    }

    #[test]
    fn phase_filtering() {
        let pre = for_phase(Phase::Pre, ScriptLang::Js);
        assert!(pre.iter().all(|s| s.phase != Phase::Post));
        assert!(pre.iter().any(|s| s.title == "Skip this request"));
        let post = for_phase(Phase::Post, ScriptLang::Js);
        assert!(post.iter().any(|s| s.title == "Set env var from JSON"));
        assert!(post.iter().all(|s| s.phase != Phase::Pre));
    }

    #[test]
    fn python_snippets_exist_and_look_like_python() {
        let post = for_phase(Phase::Post, ScriptLang::Python);
        for want in [
            "rigel.db",
            "rigel.messages",
            "rigel.mail",
            "rigel.storage",
            "rigel.logs",
            "rigel.traces",
            "rigel.browser",
            "Status is 200",
        ] {
            assert!(post.iter().any(|s| s.title.contains(want)), "{want}");
        }
        for s in post {
            assert!(
                !s.code.contains("=>") && !s.code.contains("const "),
                "{}",
                s.title
            );
        }
        let js = for_phase(Phase::Post, ScriptLang::Js);
        assert!(js.iter().any(|s| s.code.contains("rigel.messages.waitFor")));
        assert!(js.iter().any(|s| s.code.contains("rigel.mail.waitFor")));
        assert!(js.iter().any(|s| s.code.contains("rigel.db.")));
        let pre = for_phase(Phase::Pre, ScriptLang::Js);
        assert!(pre.iter().any(|s| s.code.contains("messages.publish")));
    }

    #[test]
    fn titles_unique_and_code_nonempty() {
        let mut seen = std::collections::HashSet::new();
        for s in SNIPPETS {
            assert!(seen.insert((s.title, s.lang)));
            assert!(!s.code.trim().is_empty());
        }
    }
}

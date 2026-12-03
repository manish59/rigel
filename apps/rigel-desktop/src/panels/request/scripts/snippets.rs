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
    sn("Query the database (pm.db)", Phase::Post, "const row = pm.db.one(\"app\", \"SELECT status FROM orders WHERE id = $1\", [pm.response.json().id]);\npm.test(\"Order row is stored\", () => {\n  pm.expect(row.status).to.equal(\"created\");\n});"),
    sn("Wait for a message (pm.messages.waitFor)", Phase::Post, "const msg = pm.messages.waitFor({ source: \"orders\", match: { key: pm.response.json().id } }, { timeout: 5000 });\npm.test(\"Event was published\", () => {\n  pm.expect(msg).to.exist;\n});"),
    sn("Publish a message (pm.messages.publish)", Phase::Pre, "pm.messages.publish({ source: \"orders\", key: \"order-1\", value: JSON.stringify({ id: 1 }) });"),
    sn("Check a file in storage (pm.storage.get)", Phase::Post, "pm.test(\"Report was uploaded\", async () => {\n  const f = await pm.storage.waitFor(\"minio\", \"reports\", \"daily.json\", { timeout: 10000 });\n  pm.expect(f.contentType).to.equal(\"application/json\");\n  pm.expect(f.json().rows).to.be.above(0);\n});"),
    sn("Check logs for a line (pm.logs.expectLine)", Phase::Post, "pm.test(\"Order was logged\", async () => {\n  await pm.logs.expectLine(\"loki\", { query: `{app=\"api\"} |= \"${pm.traces.currentId()}\"`, contains: \"order created\" }, { timeout: 10000 });\n  await pm.logs.expectNoErrors(\"loki\", { query: `{app=\"api\"}`, since: \"1m\" });\n});"),
    sn("Check a trace span (pm.traces.expectSpan)", Phase::Post, "pm.test(\"API span was recorded\", async () => {\n  const span = await pm.traces.expectSpan(\"jaeger\", { traceId: \"current\", service: \"api\", attributes: { \"http.status_code\": 201 } });\n  pm.expect(span.error).to.be.false;\n});"),
    sn("Drive a browser (pm.browser)", Phase::Post, "pm.test(\"Login works in the browser\", async () => {\n  await pm.browser.open(\"{{base_url}}/login\");\n  await pm.browser.fill(\"#email\", \"ava@example.com\");\n  await pm.browser.click(\"button[type=submit]\");\n  await pm.browser.waitFor(\"/dashboard\");\n  pm.expect(await pm.browser.text(\"h1\")).to.include(\"Welcome\");\n  await pm.browser.screenshot({ name: \"dashboard\" });\n  await pm.browser.close();\n});"),
    sn("Wait for an email (pm.mail.waitFor)", Phase::Post, "const mail = pm.mail.waitFor({ to: pm.environment.get(\"email\") }, { timeout: 10000 });\npm.test(\"Welcome email arrived\", () => {\n  pm.expect(mail.subject).to.include(\"Welcome\");\n});"),
    py("Status is 200", Phase::Post, "def check_status():\n    pm.response.to.have.status(200)\npm.test(\"Status is 200\", check_status)"),
    py("Response time under 500 ms", Phase::Post, "def check_time():\n    pm.expect(pm.response.response_time).to.be.below(500)\npm.test(\"Response time is under 500 ms\", check_time)"),
    py("Body has JSON field", Phase::Post, "def check_body():\n    body = pm.response.json()\n    pm.expect(body).to.have.property(\"id\")\npm.test(\"Body has id\", check_body)"),
    py("Set env var from JSON", Phase::Post, "pm.environment.set(\"token\", pm.response.json()[\"token\"])"),
    py("Query the database (pm.db)", Phase::Post, "row = pm.db.one(\"app\", \"SELECT status FROM orders WHERE id = $1\", [pm.response.json()[\"id\"]])\ndef check_row():\n    pm.expect(row[\"status\"]).to.equal(\"created\")\npm.test(\"Order row is stored\", check_row)"),
    py("Wait for a message (pm.messages.wait_for)", Phase::Post, "msg = pm.messages.wait_for(source=\"orders\", match={\"key\": pm.response.json()[\"id\"]}, timeout=5000)\ndef check_msg():\n    pm.expect(msg).to.exist\npm.test(\"Event was published\", check_msg)"),
    py("Listen to a source first (pm.messages.listen)", Phase::Pre, "pm.messages.listen(\"orders\")"),
    py("Wait for an email (pm.mail.wait_for)", Phase::Post, "mail = pm.mail.wait_for({\"to\": pm.environment.get(\"email\")}, timeout=10000)\ndef check_mail():\n    pm.expect(mail.subject).to.include(\"Welcome\")\npm.test(\"Welcome email arrived\", check_mail)"),
    py("Check a file in storage (pm.storage.get)", Phase::Post, "def check_report():\n    f = pm.storage.wait_for(\"minio\", \"reports\", \"daily.json\", timeout=10000)\n    pm.expect(f[\"contentType\"]).to.equal(\"application/json\")\n    pm.expect(f.json()[\"rows\"]).to.be.above(0)\npm.test(\"Report was uploaded\", check_report)"),
    py("Check logs for a line (pm.logs.expect_line)", Phase::Post, "def check_logs():\n    pm.logs.expect_line(\"loki\", {\"query\": \"{app=\\\"api\\\"}\", \"contains\": \"order created\"}, timeout=10000)\n    pm.logs.expect_no_errors(\"loki\", {\"query\": \"{app=\\\"api\\\"}\", \"since\": \"1m\"})\npm.test(\"Order was logged\", check_logs)"),
    py("Check a trace span (pm.traces.expect_span)", Phase::Post, "def check_span():\n    span = pm.traces.expect_span(\"jaeger\", {\"traceId\": \"current\", \"service\": \"api\", \"attributes\": {\"http.status_code\": 201}})\n    pm.expect(span[\"error\"]).to.be.false\npm.test(\"API span was recorded\", check_span)"),
    py("Drive a browser (pm.browser)", Phase::Post, "def check_login():\n    pm.browser.open(\"{{base_url}}/login\")\n    pm.browser.fill(\"#email\", \"ava@example.com\")\n    pm.browser.click(\"button[type=submit]\")\n    pm.browser.wait_for(\"/dashboard\")\n    pm.expect(pm.browser.text(\"h1\")).to.include(\"Welcome\")\n    pm.browser.screenshot(name=\"dashboard\")\n    pm.browser.close()\npm.test(\"Login works in the browser\", check_login)"),
    py("Skip this request", Phase::Pre, "if not pm.environment.get(\"token\"):\n    pm.execution.skip_request()"),
    py("Log a value", Phase::Any, "print(pm.response.json())"),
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
        assert!(out.starts_with("a;\npm.test(\"Status is 200\""));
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
            "pm.db",
            "pm.messages",
            "pm.mail",
            "pm.storage",
            "pm.logs",
            "pm.traces",
            "pm.browser",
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
        assert!(js.iter().any(|s| s.code.contains("pm.messages.waitFor")));
        assert!(js.iter().any(|s| s.code.contains("pm.mail.waitFor")));
        assert!(js.iter().any(|s| s.code.contains("pm.db.")));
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

//! Static `rigel.*` API surface and the completion provider over it.
//!
//! The list is written with `rigel.`, Rigel's own name for the scripting API;
//! typing `pm.` (the Postman alias of the same object) completes the same list
//! spelled with `pm.`. The list mirrors what `rigel-script`'s prelude exposes. A test checks that
//! every member name still appears in the prelude sources, so the list cannot
//! silently drift.

/// One completable entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ApiItem {
    /// Text matched against and shown in the list.
    pub label: &'static str,
    /// Text inserted (may differ from the label, e.g. with call parens).
    pub insert: &'static str,
    /// One-line description.
    pub detail: &'static str,
}

const fn it(label: &'static str, insert: &'static str, detail: &'static str) -> ApiItem {
    ApiItem {
        label,
        insert,
        detail,
    }
}

/// Every completable symbol, in display order for ties (spelled with `rigel.`).
#[rustfmt::skip]
pub const API: &[ApiItem] = &[
    it("rigel.test", "rigel.test(\"\", () => {\n  \n});", "Define a test"),
    it("rigel.test.skip", "rigel.test.skip(\"\")", "Record a skipped test"),
    it("rigel.expect", "rigel.expect()", "Chai-style assertion"),
    it("rigel.environment.get", "rigel.environment.get(\"\")", "Read a value (environment or earlier steps)"),
    it("rigel.environment.set", "rigel.environment.set(\"\", \"\")", "Pass a value to the next steps (not saved to the environment file)"),
    it("rigel.environment.unset", "rigel.environment.unset(\"\")", "Forget a value passed from earlier steps"),
    it("rigel.environment.has", "rigel.environment.has(\"\")", "Whether the value exists"),
    it("rigel.environment.clear", "rigel.environment.clear()", "Forget the values passed from earlier steps"),
    it("rigel.environment.toObject", "rigel.environment.toObject()", "All values as an object"),
    it("rigel.environment.replaceIn", "rigel.environment.replaceIn(\"\")", "Resolve {{vars}} in a string"),
    it("rigel.environment.name", "rigel.environment.name", "Active environment name"),
    it("rigel.globals.get", "rigel.globals.get(\"\")", "Read a value (Postman alias; same lookup as rigel.environment)"),
    it("rigel.globals.set", "rigel.globals.set(\"\", \"\")", "Pass a value to the next steps (Postman alias)"),
    it("rigel.globals.unset", "rigel.globals.unset(\"\")", "Forget a value passed from earlier steps (Postman alias)"),
    it("rigel.globals.has", "rigel.globals.has(\"\")", "Whether the value exists (Postman alias)"),
    it("rigel.globals.clear", "rigel.globals.clear()", "Forget the values set through this alias"),
    it("rigel.globals.toObject", "rigel.globals.toObject()", "All values as an object (Postman alias)"),
    it("rigel.collectionVariables.get", "rigel.collectionVariables.get(\"\")", "Read a value (Postman alias; same lookup as rigel.environment)"),
    it("rigel.collectionVariables.set", "rigel.collectionVariables.set(\"\", \"\")", "Pass a value to the next steps (Postman alias)"),
    it("rigel.collectionVariables.unset", "rigel.collectionVariables.unset(\"\")", "Forget a value passed from earlier steps (Postman alias)"),
    it("rigel.collectionVariables.has", "rigel.collectionVariables.has(\"\")", "Whether the value exists (Postman alias)"),
    it("rigel.collectionVariables.clear", "rigel.collectionVariables.clear()", "Forget the values set through this alias"),
    it("rigel.collectionVariables.toObject", "rigel.collectionVariables.toObject()", "All values as an object (Postman alias)"),
    it("rigel.variables.get", "rigel.variables.get(\"\")", "Read a value (earlier steps, then the environment)"),
    it("rigel.variables.set", "rigel.variables.set(\"\", \"\")", "Pass a value to the next steps"),
    it("rigel.variables.unset", "rigel.variables.unset(\"\")", "Forget a value passed from earlier steps"),
    it("rigel.variables.has", "rigel.variables.has(\"\")", "Whether the variable resolves"),
    it("rigel.variables.toObject", "rigel.variables.toObject()", "All resolved variables"),
    it("rigel.variables.replaceIn", "rigel.variables.replaceIn(\"\")", "Resolve {{vars}} in a string"),
    it("rigel.iterationData.get", "rigel.iterationData.get(\"\")", "Read a data-file value"),
    it("rigel.iterationData.has", "rigel.iterationData.has(\"\")", "Whether the data key exists"),
    it("rigel.iterationData.toObject", "rigel.iterationData.toObject()", "The current data row"),
    it("rigel.iterationData.toJSON", "rigel.iterationData.toJSON()", "The current data row"),
    it("rigel.request.method", "rigel.request.method", "HTTP method (settable)"),
    it("rigel.request.url", "rigel.request.url", "URL object (query, path helpers)"),
    it("rigel.request.url.query.get", "rigel.request.url.query.get(\"\")", "Read a query parameter"),
    it("rigel.request.url.query.add", "rigel.request.url.query.add({ key: \"\", value: \"\" })", "Add a query parameter"),
    it("rigel.request.url.query.upsert", "rigel.request.url.query.upsert({ key: \"\", value: \"\" })", "Set or add a query parameter"),
    it("rigel.request.url.query.remove", "rigel.request.url.query.remove(\"\")", "Remove a query parameter"),
    it("rigel.request.headers.get", "rigel.request.headers.get(\"\")", "Read a request header"),
    it("rigel.request.headers.has", "rigel.request.headers.has(\"\")", "Whether the header exists"),
    it("rigel.request.headers.add", "rigel.request.headers.add({ key: \"\", value: \"\" })", "Add a request header"),
    it("rigel.request.headers.upsert", "rigel.request.headers.upsert({ key: \"\", value: \"\" })", "Set or add a request header"),
    it("rigel.request.headers.remove", "rigel.request.headers.remove(\"\")", "Remove a request header"),
    it("rigel.request.headers.toObject", "rigel.request.headers.toObject()", "Headers as an object"),
    it("rigel.request.addHeader", "rigel.request.addHeader({ key: \"\", value: \"\" })", "Add a request header"),
    it("rigel.request.removeHeader", "rigel.request.removeHeader(\"\")", "Remove a request header"),
    it("rigel.request.body", "rigel.request.body", "Request body (raw)"),
    it("rigel.request.body.update", "rigel.request.body.update(\"\")", "Replace the raw body"),
    it("rigel.response.code", "rigel.response.code", "Status code"),
    it("rigel.response.status", "rigel.response.status", "Status text"),
    it("rigel.response.json", "rigel.response.json()", "Parse the body as JSON"),
    it("rigel.response.text", "rigel.response.text()", "Body as text"),
    it("rigel.response.responseTime", "rigel.response.responseTime", "Time in milliseconds"),
    it("rigel.response.responseSize", "rigel.response.responseSize", "Body size in bytes"),
    it("rigel.response.headers.get", "rigel.response.headers.get(\"\")", "Read a response header"),
    it("rigel.response.headers.has", "rigel.response.headers.has(\"\")", "Whether the header exists"),
    it("rigel.response.headers.toObject", "rigel.response.headers.toObject()", "Headers as an object"),
    it("rigel.response.to.have.status", "rigel.response.to.have.status(200)", "Assert the status code"),
    it("rigel.response.to.have.header", "rigel.response.to.have.header(\"\")", "Assert a header exists"),
    it("rigel.response.to.be.ok", "rigel.response.to.be.ok", "Status is 200"),
    it("rigel.response.to.be.success", "rigel.response.to.be.success", "Status is 2xx"),
    it("rigel.response.to.be.clientError", "rigel.response.to.be.clientError", "Status is 4xx"),
    it("rigel.response.to.be.serverError", "rigel.response.to.be.serverError", "Status is 5xx"),
    it("rigel.response.to.be.json", "rigel.response.to.be.json", "Body is valid JSON"),
    it("rigel.cookies.get", "rigel.cookies.get(\"\")", "Read a cookie for the request URL"),
    it("rigel.cookies.has", "rigel.cookies.has(\"\")", "Whether the cookie exists"),
    it("rigel.cookies.toObject", "rigel.cookies.toObject()", "Cookies as an object"),
    it("rigel.cookies.jar", "rigel.cookies.jar()", "Cookie jar (set, get, getAll, unset, clear)"),
    it("rigel.sendRequest", "rigel.sendRequest(\"\", (err, res) => {\n  \n});", "Send an HTTP request from a script"),
    it("rigel.visualizer.set", "rigel.visualizer.set(\"\", {})", "Render an HTML template with data"),
    it("rigel.evidence.publish", "rigel.evidence.publish(\"\", )", "Add a JSON value to this step's evidence record"),
    it("rigel.info.eventName", "rigel.info.eventName", "prerequest or test"),
    it("rigel.info.requestName", "rigel.info.requestName", "Current request name"),
    it("rigel.info.requestId", "rigel.info.requestId", "Current request path"),
    it("rigel.info.iteration", "rigel.info.iteration", "Runner iteration index"),
    it("rigel.info.iterationCount", "rigel.info.iterationCount", "Runner iteration count"),
    it("rigel.execution.skipRequest", "rigel.execution.skipRequest()", "Skip sending this request"),
    it("rigel.execution.setNextRequest", "rigel.execution.setNextRequest(\"\")", "Jump to another request"),
    it("rigel.require", "rigel.require(\"\")", "Load a bundled library"),
    it("require", "require(\"\")", "Load a bundled library"),
    it("require(\"lodash\")", "require(\"lodash\")", "Library: lodash"),
    it("require(\"moment\")", "require(\"moment\")", "Library: moment"),
    it("require(\"crypto-js\")", "require(\"crypto-js\")", "Library: crypto-js"),
    it("require(\"uuid\")", "require(\"uuid\")", "Library: uuid"),
    it("require(\"chai\")", "require(\"chai\")", "Library: chai"),
    it("require(\"ajv\")", "require(\"ajv\")", "Library: ajv (JSON Schema)"),
    it("require(\"tv4\")", "require(\"tv4\")", "Library: tv4 (JSON Schema)"),
    it("require(\"xml2js\")", "require(\"xml2js\")", "Library: xml2js"),
    it("require(\"csv-parse/lib/sync\")", "require(\"csv-parse/lib/sync\")", "Library: csv-parse"),
    it("require(\"cheerio\")", "require(\"cheerio\")", "Library: cheerio (HTML)"),
    it("postman.setEnvironmentVariable", "postman.setEnvironmentVariable(\"\", \"\")", "Legacy: set an environment variable"),
    it("postman.getEnvironmentVariable", "postman.getEnvironmentVariable(\"\")", "Legacy: read an environment variable"),
    it("postman.clearEnvironmentVariable", "postman.clearEnvironmentVariable(\"\")", "Legacy: remove an environment variable"),
    it("postman.setGlobalVariable", "postman.setGlobalVariable(\"\", \"\")", "Legacy: set a global"),
    it("postman.getGlobalVariable", "postman.getGlobalVariable(\"\")", "Legacy: read a global"),
    it("postman.setNextRequest", "postman.setNextRequest(\"\")", "Legacy: jump to another request"),
    it("responseBody", "responseBody", "Legacy: response body text"),
    it("responseCode", "responseCode", "Legacy: response code object"),
    it("responseTime", "responseTime", "Legacy: response time in ms"),
    it("responseHeaders", "responseHeaders", "Legacy: response headers object"),
    it("rigel.storage.get", "rigel.storage.get(\"\", \"\", \"\")", "Read an object: text, json(), size, contentType, metadata"),
    it("rigel.storage.head", "rigel.storage.head(\"\", \"\", \"\")", "Object metadata without the body"),
    it("rigel.storage.exists", "rigel.storage.exists(\"\", \"\", \"\")", "Whether the object exists"),
    it("rigel.storage.list", "rigel.storage.list(\"\", \"\", { prefix: \"\" })", "List object keys under a prefix"),
    it("rigel.storage.put", "rigel.storage.put(\"\", \"\", \"\", \"\")", "Write an object (needs allow_writes)"),
    it("rigel.storage.delete", "rigel.storage.delete(\"\", \"\", \"\")", "Delete an object (needs allow_writes)"),
    it("rigel.storage.waitFor", "rigel.storage.waitFor(\"\", \"\", \"\", { timeout: 5000 })", "Wait until the object exists"),
    it("rigel.logs.query", "rigel.logs.query(\"\", { query: \"\", since: \"5m\" })", "Query Loki or Elasticsearch logs"),
    it("rigel.logs.expectLine", "rigel.logs.expectLine(\"\", { query: \"\", contains: \"\" })", "Wait for a matching log line"),
    it("rigel.logs.expectNoErrors", "rigel.logs.expectNoErrors(\"\", { query: \"\" })", "Fail if error logs were emitted"),
    it("rigel.traces.find", "rigel.traces.find(\"\", { service: \"\", traceId: \"current\" })", "Find traces in Jaeger or Tempo"),
    it("rigel.traces.expectSpan", "rigel.traces.expectSpan(\"\", { traceId: \"current\", service: \"\", attributes: {} })", "Wait for a span with attributes"),
    it("rigel.traces.currentId", "rigel.traces.currentId()", "Trace id of this request's traceparent"),
    it("rigel.browser.open", "rigel.browser.open(\"\")", "Open a URL in a real browser"),
    it("rigel.browser.click", "rigel.browser.click(\"\")", "Click an element by CSS selector"),
    it("rigel.browser.fill", "rigel.browser.fill(\"\", \"\")", "Type into an input"),
    it("rigel.browser.text", "rigel.browser.text(\"\")", "Text of an element"),
    it("rigel.browser.waitFor", "rigel.browser.waitFor(\"\")", "Wait for a selector or URL"),
    it("rigel.browser.screenshot", "rigel.browser.screenshot()", "Capture a PNG into the run results"),
    it("rigel.browser.cookies", "rigel.browser.cookies()", "Cookies of the browser profile"),
    it("rigel.browser.localStorage", "rigel.browser.localStorage(\"\")", "Read localStorage"),
    it("rigel.browser.evaluate", "rigel.browser.evaluate(\"\")", "Run JavaScript in the page"),
    it("rigel.browser.close", "rigel.browser.close()", "Close the browser"),
    it("console.log", "console.log()", "Write to the console"),
    it("console.info", "console.info()", "Write an info line"),
    it("console.warn", "console.warn()", "Write a warning"),
    it("console.error", "console.error()", "Write an error"),
    it("JSON.parse", "JSON.parse()", "Parse JSON text"),
    it("JSON.stringify", "JSON.stringify()", "Serialize to JSON"),
];

/// [`API`] spelled with the Postman alias `pm.`, built once.
fn pm_api() -> &'static [ApiItem] {
    static PM: std::sync::OnceLock<Vec<ApiItem>> = std::sync::OnceLock::new();
    PM.get_or_init(|| {
        let leak = |s: &str| -> &'static str { Box::leak(s.to_owned().into_boxed_str()) };
        API.iter()
            .map(|i| match i.label.strip_prefix("rigel.") {
                Some(rest) => ApiItem {
                    label: leak(&format!("pm.{rest}")),
                    insert: leak(&rigel_script::api_name::to_pm(i.insert, false)),
                    detail: i.detail,
                },
                None => *i,
            })
            .collect()
    })
}

/// The word being typed at `cursor` (a byte offset): where it starts and its text.
///
/// A word is made of letters, digits, `_`, `$` and `.` so `pm.environment.s`
/// is one word.
pub fn word_at(text: &str, cursor: usize) -> (usize, &str) {
    let mut cursor = cursor.min(text.len());
    while !text.is_char_boundary(cursor) {
        cursor -= 1;
    }
    let before = &text[..cursor];
    let start = before
        .char_indices()
        .rev()
        .take_while(|(_, c)| c.is_alphanumeric() || matches!(c, '_' | '$' | '.'))
        .last()
        .map_or(cursor, |(i, _)| i);
    (start, &text[start..cursor])
}

/// Suggestions for the word `prefix`, best first, at most `limit`.
///
/// Prefix matches rank before subsequence matches; both are case-insensitive.
/// Short words without a dot produce nothing, so ordinary typing is not noisy.
pub fn suggest(prefix: &str, limit: usize) -> Vec<&'static ApiItem> {
    if prefix.len() < 2 && !prefix.contains('.') {
        return Vec::new();
    }
    let p = prefix.to_lowercase();
    // `pm.` is the Postman alias: complete in the spelling being typed.
    let list = if p.starts_with("pm.") { pm_api() } else { API };
    let mut starts = Vec::new();
    let mut fuzzy = Vec::new();
    for item in list {
        let l = item.label.to_lowercase();
        if l == p {
            continue; // already typed in full
        }
        if l.starts_with(&p) {
            starts.push(item);
        } else if is_subsequence(&p, &l) {
            fuzzy.push(item);
        }
    }
    starts.extend(fuzzy);
    starts.truncate(limit);
    starts
}

fn is_subsequence(needle: &str, hay: &str) -> bool {
    let mut it = hay.chars();
    needle.chars().all(|c| it.any(|h| h == c))
}

/// Replace the word at `start..cursor` with `item.insert`.
///
/// Returns the new text and the new cursor offset (end of the insertion).
/// The view applies the same edit through the input's own replace (to keep
/// undo and scroll); this pure form is what the tests pin down.
#[cfg(test)]
pub fn apply(text: &str, start: usize, cursor: usize, item: &ApiItem) -> (String, usize) {
    let cursor = cursor.min(text.len());
    let start = start.min(cursor);
    let mut out = String::with_capacity(text.len() + item.insert.len());
    out.push_str(&text[..start]);
    out.push_str(item.insert);
    let end = out.len();
    out.push_str(&text[cursor..]);
    (out, end)
}

/// Convert a UTF-8 byte offset to UTF-16 units (what gpui text input uses).
#[cfg(test)]
pub fn utf16_offset(text: &str, byte: usize) -> usize {
    text[..byte.min(text.len())]
        .chars()
        .map(char::len_utf16)
        .sum()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn word_extraction() {
        let t = "let x = pm.environment.s";
        assert_eq!(word_at(t, t.len()), (8, "pm.environment.s"));
        assert_eq!(word_at("a(b", 3), (2, "b"));
        assert_eq!(word_at("", 0), (0, ""));
        // Cursor in the middle of a word only sees the part before it.
        assert_eq!(word_at("pm.test", 4), (0, "pm.t"));
        // Multibyte before the word, and a cursor not on a char boundary.
        let t = "é pm.x";
        assert_eq!(word_at(t, t.len()), (3, "pm.x"));
        assert_eq!(word_at("é", 1).1, "");
    }

    #[test]
    fn prefix_ranks_before_fuzzy() {
        let s = suggest("pm.environment.s", 8);
        assert_eq!(s[0].label, "pm.environment.set");
        let s = suggest("pm.res.json", 8);
        assert_eq!(s[0].label, "pm.response.json", "fuzzy still finds it");
    }

    #[test]
    fn case_insensitive_and_limit() {
        assert_eq!(
            suggest("PM.ENVIRONMENT.GE", 5)[0].label,
            "pm.environment.get"
        );
        assert_eq!(suggest("pm.", 3).len(), 3);
    }

    #[test]
    fn short_words_and_exact_matches_are_quiet() {
        assert!(suggest("p", 8).is_empty());
        assert!(suggest("", 8).is_empty());
        assert!(
            suggest("pm.test.skip", 8)
                .iter()
                .all(|i| i.label != "pm.test.skip")
        );
    }

    #[test]
    fn rigel_and_pm_both_complete_in_their_own_spelling() {
        let s = suggest("rigel.environment.s", 8);
        assert_eq!(s[0].label, "rigel.environment.set");
        assert_eq!(s[0].insert, "rigel.environment.set(\"\", \"\")");
        let s = suggest("rigel.res.json", 8);
        assert_eq!(s[0].label, "rigel.response.json");
        let s = suggest("pm.test", 8);
        assert!(s.iter().all(|i| i.label.starts_with("pm.")), "{s:?}");
        assert_eq!(s[0].insert, "pm.test.skip(\"\")");
        assert_eq!(pm_api().len(), API.len());
        assert!(
            suggest("rigel.", 200)
                .iter()
                .all(|i| !i.insert.contains("pm."))
        );
    }

    #[test]
    fn require_libraries_complete() {
        let s = suggest("require(\"lo", 4);
        assert_eq!(s[0].insert, "require(\"lodash\")");
    }

    #[test]
    fn apply_replaces_word_only() {
        let text = "a;\npm.environment.s\nb;";
        let cursor = 3 + 16;
        let (start, w) = word_at(text, cursor);
        assert_eq!(w, "pm.environment.s");
        let item = suggest(w, 1)[0];
        let (out, cur) = apply(text, start, cursor, item);
        assert_eq!(out, "a;\npm.environment.set(\"\", \"\")\nb;");
        assert_eq!(&out[..cur], "a;\npm.environment.set(\"\", \"\")");
    }

    #[test]
    fn utf16_offsets() {
        assert_eq!(utf16_offset("aé😀b", 0), 0);
        assert_eq!(utf16_offset("aé😀b", 3), 2);
        assert_eq!(utf16_offset("aé😀b", 7), 4);
    }

    #[test]
    fn labels_are_unique_and_inserts_start_with_root() {
        let mut seen = std::collections::HashSet::new();
        for i in API {
            assert!(seen.insert(i.label), "duplicate {}", i.label);
            let root = i.label.split(['.', '(']).next().unwrap();
            assert!(i.insert.starts_with(root), "{} -> {}", i.label, i.insert);
        }
    }

    /// Guard against drift from the real prelude: every member name of a
    /// `rigel.a.b.c` label must appear somewhere in the script sources.
    #[test]
    fn every_member_exists_in_prelude() {
        let src = [
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/rigel-script/src/prelude.js"
            )),
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/rigel-script/src/extras.js"
            )),
            include_str!(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../crates/rigel-script/src/js.rs"
            )),
        ]
        .concat();
        for i in API {
            let head = i.label.split('(').next().unwrap();
            if head.starts_with("console") || head.starts_with("JSON") {
                continue;
            }
            for seg in head.split('.').skip(usize::from(head.contains('.'))) {
                assert!(src.contains(seg), "`{seg}` of {} not in prelude", i.label);
            }
        }
        for lib in [
            "lodash",
            "moment",
            "crypto-js",
            "uuid",
            "chai",
            "ajv",
            "tv4",
            "xml2js",
            "csv-parse/lib/sync",
            "cheerio",
        ] {
            assert!(src.contains(&format!("\"{lib}\"")), "lib {lib}");
        }
    }
}

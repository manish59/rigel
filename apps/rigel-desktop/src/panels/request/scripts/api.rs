//! Static `pm.*` API surface and the completion provider over it.
//!
//! The list mirrors what `rigel-script`'s prelude exposes. A test checks that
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

/// Every completable symbol, in display order for ties.
#[rustfmt::skip]
pub const API: &[ApiItem] = &[
    it("pm.test", "pm.test(\"\", () => {\n  \n});", "Define a test"),
    it("pm.test.skip", "pm.test.skip(\"\")", "Record a skipped test"),
    it("pm.expect", "pm.expect()", "Chai-style assertion"),
    it("pm.environment.get", "pm.environment.get(\"\")", "Read a value (environment or earlier steps)"),
    it("pm.environment.set", "pm.environment.set(\"\", \"\")", "Pass a value to the next steps (not saved to the environment file)"),
    it("pm.environment.unset", "pm.environment.unset(\"\")", "Forget a value passed from earlier steps"),
    it("pm.environment.has", "pm.environment.has(\"\")", "Whether the value exists"),
    it("pm.environment.clear", "pm.environment.clear()", "Forget the values passed from earlier steps"),
    it("pm.environment.toObject", "pm.environment.toObject()", "All values as an object"),
    it("pm.environment.replaceIn", "pm.environment.replaceIn(\"\")", "Resolve {{vars}} in a string"),
    it("pm.environment.name", "pm.environment.name", "Active environment name"),
    it("pm.globals.get", "pm.globals.get(\"\")", "Read a value (Postman alias; same lookup as pm.environment)"),
    it("pm.globals.set", "pm.globals.set(\"\", \"\")", "Pass a value to the next steps (Postman alias)"),
    it("pm.globals.unset", "pm.globals.unset(\"\")", "Forget a value passed from earlier steps (Postman alias)"),
    it("pm.globals.has", "pm.globals.has(\"\")", "Whether the value exists (Postman alias)"),
    it("pm.globals.clear", "pm.globals.clear()", "Forget the values set through this alias"),
    it("pm.globals.toObject", "pm.globals.toObject()", "All values as an object (Postman alias)"),
    it("pm.collectionVariables.get", "pm.collectionVariables.get(\"\")", "Read a value (Postman alias; same lookup as pm.environment)"),
    it("pm.collectionVariables.set", "pm.collectionVariables.set(\"\", \"\")", "Pass a value to the next steps (Postman alias)"),
    it("pm.collectionVariables.unset", "pm.collectionVariables.unset(\"\")", "Forget a value passed from earlier steps (Postman alias)"),
    it("pm.collectionVariables.has", "pm.collectionVariables.has(\"\")", "Whether the value exists (Postman alias)"),
    it("pm.collectionVariables.clear", "pm.collectionVariables.clear()", "Forget the values set through this alias"),
    it("pm.collectionVariables.toObject", "pm.collectionVariables.toObject()", "All values as an object (Postman alias)"),
    it("pm.variables.get", "pm.variables.get(\"\")", "Read a value (earlier steps, then the environment)"),
    it("pm.variables.set", "pm.variables.set(\"\", \"\")", "Pass a value to the next steps"),
    it("pm.variables.unset", "pm.variables.unset(\"\")", "Forget a value passed from earlier steps"),
    it("pm.variables.has", "pm.variables.has(\"\")", "Whether the variable resolves"),
    it("pm.variables.toObject", "pm.variables.toObject()", "All resolved variables"),
    it("pm.variables.replaceIn", "pm.variables.replaceIn(\"\")", "Resolve {{vars}} in a string"),
    it("pm.iterationData.get", "pm.iterationData.get(\"\")", "Read a data-file value"),
    it("pm.iterationData.has", "pm.iterationData.has(\"\")", "Whether the data key exists"),
    it("pm.iterationData.toObject", "pm.iterationData.toObject()", "The current data row"),
    it("pm.iterationData.toJSON", "pm.iterationData.toJSON()", "The current data row"),
    it("pm.request.method", "pm.request.method", "HTTP method (settable)"),
    it("pm.request.url", "pm.request.url", "URL object (query, path helpers)"),
    it("pm.request.url.query.get", "pm.request.url.query.get(\"\")", "Read a query parameter"),
    it("pm.request.url.query.add", "pm.request.url.query.add({ key: \"\", value: \"\" })", "Add a query parameter"),
    it("pm.request.url.query.upsert", "pm.request.url.query.upsert({ key: \"\", value: \"\" })", "Set or add a query parameter"),
    it("pm.request.url.query.remove", "pm.request.url.query.remove(\"\")", "Remove a query parameter"),
    it("pm.request.headers.get", "pm.request.headers.get(\"\")", "Read a request header"),
    it("pm.request.headers.has", "pm.request.headers.has(\"\")", "Whether the header exists"),
    it("pm.request.headers.add", "pm.request.headers.add({ key: \"\", value: \"\" })", "Add a request header"),
    it("pm.request.headers.upsert", "pm.request.headers.upsert({ key: \"\", value: \"\" })", "Set or add a request header"),
    it("pm.request.headers.remove", "pm.request.headers.remove(\"\")", "Remove a request header"),
    it("pm.request.headers.toObject", "pm.request.headers.toObject()", "Headers as an object"),
    it("pm.request.addHeader", "pm.request.addHeader({ key: \"\", value: \"\" })", "Add a request header"),
    it("pm.request.removeHeader", "pm.request.removeHeader(\"\")", "Remove a request header"),
    it("pm.request.body", "pm.request.body", "Request body (raw)"),
    it("pm.request.body.update", "pm.request.body.update(\"\")", "Replace the raw body"),
    it("pm.response.code", "pm.response.code", "Status code"),
    it("pm.response.status", "pm.response.status", "Status text"),
    it("pm.response.json", "pm.response.json()", "Parse the body as JSON"),
    it("pm.response.text", "pm.response.text()", "Body as text"),
    it("pm.response.responseTime", "pm.response.responseTime", "Time in milliseconds"),
    it("pm.response.responseSize", "pm.response.responseSize", "Body size in bytes"),
    it("pm.response.headers.get", "pm.response.headers.get(\"\")", "Read a response header"),
    it("pm.response.headers.has", "pm.response.headers.has(\"\")", "Whether the header exists"),
    it("pm.response.headers.toObject", "pm.response.headers.toObject()", "Headers as an object"),
    it("pm.response.to.have.status", "pm.response.to.have.status(200)", "Assert the status code"),
    it("pm.response.to.have.header", "pm.response.to.have.header(\"\")", "Assert a header exists"),
    it("pm.response.to.be.ok", "pm.response.to.be.ok", "Status is 200"),
    it("pm.response.to.be.success", "pm.response.to.be.success", "Status is 2xx"),
    it("pm.response.to.be.clientError", "pm.response.to.be.clientError", "Status is 4xx"),
    it("pm.response.to.be.serverError", "pm.response.to.be.serverError", "Status is 5xx"),
    it("pm.response.to.be.json", "pm.response.to.be.json", "Body is valid JSON"),
    it("pm.cookies.get", "pm.cookies.get(\"\")", "Read a cookie for the request URL"),
    it("pm.cookies.has", "pm.cookies.has(\"\")", "Whether the cookie exists"),
    it("pm.cookies.toObject", "pm.cookies.toObject()", "Cookies as an object"),
    it("pm.cookies.jar", "pm.cookies.jar()", "Cookie jar (set, get, getAll, unset, clear)"),
    it("pm.sendRequest", "pm.sendRequest(\"\", (err, res) => {\n  \n});", "Send an HTTP request from a script"),
    it("pm.visualizer.set", "pm.visualizer.set(\"\", {})", "Render an HTML template with data"),
    it("pm.info.eventName", "pm.info.eventName", "prerequest or test"),
    it("pm.info.requestName", "pm.info.requestName", "Current request name"),
    it("pm.info.requestId", "pm.info.requestId", "Current request path"),
    it("pm.info.iteration", "pm.info.iteration", "Runner iteration index"),
    it("pm.info.iterationCount", "pm.info.iterationCount", "Runner iteration count"),
    it("pm.execution.skipRequest", "pm.execution.skipRequest()", "Skip sending this request"),
    it("pm.execution.setNextRequest", "pm.execution.setNextRequest(\"\")", "Jump to another request"),
    it("pm.require", "pm.require(\"\")", "Load a bundled library"),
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
    it("pm.storage.get", "pm.storage.get(\"\", \"\", \"\")", "Read an object: text, json(), size, contentType, metadata"),
    it("pm.storage.head", "pm.storage.head(\"\", \"\", \"\")", "Object metadata without the body"),
    it("pm.storage.exists", "pm.storage.exists(\"\", \"\", \"\")", "Whether the object exists"),
    it("pm.storage.list", "pm.storage.list(\"\", \"\", { prefix: \"\" })", "List object keys under a prefix"),
    it("pm.storage.put", "pm.storage.put(\"\", \"\", \"\", \"\")", "Write an object (needs allow_writes)"),
    it("pm.storage.delete", "pm.storage.delete(\"\", \"\", \"\")", "Delete an object (needs allow_writes)"),
    it("pm.storage.waitFor", "pm.storage.waitFor(\"\", \"\", \"\", { timeout: 5000 })", "Wait until the object exists"),
    it("pm.logs.query", "pm.logs.query(\"\", { query: \"\", since: \"5m\" })", "Query Loki or Elasticsearch logs"),
    it("pm.logs.expectLine", "pm.logs.expectLine(\"\", { query: \"\", contains: \"\" })", "Wait for a matching log line"),
    it("pm.logs.expectNoErrors", "pm.logs.expectNoErrors(\"\", { query: \"\" })", "Fail if error logs were emitted"),
    it("pm.traces.find", "pm.traces.find(\"\", { service: \"\", traceId: \"current\" })", "Find traces in Jaeger or Tempo"),
    it("pm.traces.expectSpan", "pm.traces.expectSpan(\"\", { traceId: \"current\", service: \"\", attributes: {} })", "Wait for a span with attributes"),
    it("pm.traces.currentId", "pm.traces.currentId()", "Trace id of this request's traceparent"),
    it("pm.browser.open", "pm.browser.open(\"\")", "Open a URL in a real browser"),
    it("pm.browser.click", "pm.browser.click(\"\")", "Click an element by CSS selector"),
    it("pm.browser.fill", "pm.browser.fill(\"\", \"\")", "Type into an input"),
    it("pm.browser.text", "pm.browser.text(\"\")", "Text of an element"),
    it("pm.browser.waitFor", "pm.browser.waitFor(\"\")", "Wait for a selector or URL"),
    it("pm.browser.screenshot", "pm.browser.screenshot()", "Capture a PNG into the run results"),
    it("pm.browser.cookies", "pm.browser.cookies()", "Cookies of the browser profile"),
    it("pm.browser.localStorage", "pm.browser.localStorage(\"\")", "Read localStorage"),
    it("pm.browser.evaluate", "pm.browser.evaluate(\"\")", "Run JavaScript in the page"),
    it("pm.browser.close", "pm.browser.close()", "Close the browser"),
    it("console.log", "console.log()", "Write to the console"),
    it("console.info", "console.info()", "Write an info line"),
    it("console.warn", "console.warn()", "Write a warning"),
    it("console.error", "console.error()", "Write an error"),
    it("JSON.parse", "JSON.parse()", "Parse JSON text"),
    it("JSON.stringify", "JSON.stringify()", "Serialize to JSON"),
];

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
    let mut starts = Vec::new();
    let mut fuzzy = Vec::new();
    for item in API {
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
    /// `pm.a.b.c` label must appear somewhere in the script sources.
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

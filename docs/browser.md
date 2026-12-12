# Browser step: `rigel.browser`

Some bugs only show in a browser: the login form that posts to the wrong URL, the redirect
that drops a cookie, the page that renders `undefined`. `rigel.browser` drives a **real** Chrome,
Chromium or Edge from a script, in the same run and report as your API checks.

Rigel does not rebuild a browser tool. It launches the browser you already have installed and
speaks the Chrome DevTools Protocol to it over a local WebSocket. No driver binary, no Node,
no Playwright. (Heavier suites can stay in Playwright; see
[ADR 0015](decisions/0015-browser-step-over-cdp.md).)

## Turning it on

The browser is **off** unless the collection says so. Create `browser.toml` next to
`collection.toml`:

```toml
enabled = true
# executable = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
# headless = true        # default
# timeout_ms = 30000     # per action
# no_sandbox = false     # set in containers that run as root
# allow_file_urls = false
```

Rigel looks for Chrome, Chromium, Edge or Brave in the usual places; set `executable` or the
`RIGEL_BROWSER` environment variable to pick one.

## The script API

```js
rigel.test("login works in a real browser", async () => {
  await rigel.browser.open("{{base_url}}/login");
  await rigel.browser.fill("#email", "ava@example.com");
  await rigel.browser.fill("#password", rigel.vault.get("vault://kv/app#password"));
  await rigel.browser.click("button[type=submit]");
  await rigel.browser.waitFor("/dashboard");                 // URL contains
  await rigel.browser.waitFor({ selector: "#welcome" }, { timeout: 5000 });

  rigel.expect(await rigel.browser.text("#welcome")).to.include("Ava");
  rigel.expect((await rigel.browser.cookies()).some((c) => c.name === "sid")).to.be.true;
  rigel.expect(await rigel.browser.localStorage("theme")).to.equal("dark");
  rigel.expect(await rigel.browser.evaluate("document.title")).to.equal("Dashboard");

  await rigel.browser.screenshot({ name: "dashboard" });     // saved, shown in the run inspector
  await rigel.browser.close();
});
```

| Call | Does |
|---|---|
| `open(url, {viewport: {width, height}})` | Starts the browser on first use and loads the URL (http and https only). |
| `click(selector)` | Waits for the CSS selector, scrolls it into view and sends a real mouse click. |
| `fill(selector, text)` | Sets the value, fires `input` and `change`. |
| `text(selector)` | Visible text of the element (waits for it to exist). |
| `waitFor(selector \| url \| {selector} \| {url}, {timeout})` | Polls until the element exists or the URL contains the text. |
| `screenshot({name, fullPage, base64})` | Saves a PNG and returns `{path, bytes}`. |
| `cookies()` | All cookies of the (temporary) profile. |
| `localStorage(key?)` | One item, or all items as an object. |
| `evaluate(js)` | Runs JavaScript **in the page** and returns the value (JSON). |
| `url()`, `close()` | Current URL; stop the browser. |

Selectors are written into the page as JSON string literals, so quotes in a selector cannot
break out of it. Python is the same in snake_case (`wait_for`, `local_storage`).

## Screenshots in run results

Screenshots are written under `<collection>/.rigel/artifacts/<run id>/` and attached to the
timeline step that took them. The desktop run inspector shows them inline.

## Safety

* Off unless `browser.toml` has `enabled = true`; restricted (untrusted) collections refuse
  every `rigel.browser` call.
* The browser always starts with a **fresh temporary profile** (deleted when the run ends).
  It never touches your own profile, cookies or saved passwords.
* Debugging port is bound to `127.0.0.1` on a random port; the browser is killed when the run
  ends or the script calls `close()`.
* Only `http` and `https` URLs open (`file:` needs `allow_file_urls`), and each is checked
  against the run's network policy.
* `evaluate` runs inside the page, with the page's own privileges. It cannot reach Rigel's
  variables, files or secrets.
* Every action has a timeout (`timeout_ms`, bounded by the script's own time limit).

## Tests

The DevTools message layer is unit-tested against a local fake WebSocket server. A real-browser
test is opt-in: `RIGEL_TEST_BROWSER=1 cargo test -p rigel-integrations --test browser`
(skips when no browser is installed).

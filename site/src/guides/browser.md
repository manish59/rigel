# Browser checks

Rigel tests what your app sends and stores, not how it looks. Some bugs still only show in a
browser: a login form that posts to the wrong URL, a redirect that drops a cookie. For those,
`rigel.browser` drives a **real** Chrome, Chromium or Edge from a script, in the same run and report
as your API checks. Rigel launches the browser you already have installed and talks to it over the
Chrome DevTools Protocol. There is no driver to install.

> This is optional and off by default. For heavier browser suites keep using a tool built for it.

## Turn it on

In the **Connections** sidebar, the **Browser** group holds the settings file, or create
`browser.toml` next to the collection file:

```toml
enabled = true
# executable = "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome"
# headless = true        # default
# timeout_ms = 30000     # per action
```

Rigel looks for Chrome, Chromium, Edge or Brave in the usual places. Set `executable` or the
`RIGEL_BROWSER` environment variable to pick one.

## Use it

```js
rigel.test("login works in a real browser", async () => {
  await rigel.browser.open("{{base_url}}/login");
  await rigel.browser.fill("#email", "ava@example.com");
  await rigel.browser.click("button[type=submit]");
  await rigel.browser.waitFor("/dashboard");               // the URL contains
  rigel.expect(await rigel.browser.text("#welcome")).to.include("Ava");
  rigel.expect((await rigel.browser.cookies()).some((c) => c.name === "sid")).to.be.true;
  await rigel.browser.screenshot({ name: "dashboard" });   // shown in the run inspector
  await rigel.browser.close();
});
```

More calls (`evaluate`, `localStorage`, and others) are in the
[browser reference](https://github.com/manish59/rigel/blob/main/docs/browser.md).

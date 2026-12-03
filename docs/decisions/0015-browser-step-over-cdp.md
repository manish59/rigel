# 0015: The browser step drives an installed browser over CDP

**Status:** accepted

## Context

`test.browser` asks for a browser step in a collection. Rigel's rules are "integrate, don't
rebuild" and "fast and native". Options: embed a webview, ship Playwright, require a
WebDriver binary, or talk to the user's Chrome directly.

## Decision

`pm.browser` launches an installed Chrome, Chromium or Edge headless with a throw-away profile
and speaks the Chrome DevTools Protocol (JSON over a WebSocket) to its page target. The
WebSocket client already in the workspace (`tokio-tungstenite`) is enough: no new dependency,
no driver, no Node. The CDP layer is small (`Runtime.evaluate`, `Page.navigate`,
`Input.dispatchMouseEvent`, `Page.captureScreenshot`, `Network.getAllCookies`).

The step is off unless the collection's `browser.toml` enables it, refuses restricted
collections, only opens http(s) URLs through the policy guard, and never reuses a real
profile. Screenshots are files attached to the timeline step.

## Consequences

* Works wherever Chrome-family browsers exist; Firefox and Safari are not covered (WebDriver
  BiDi could add Firefox later without changing the script API).
* Selectors are CSS; there is no Playwright-style locator engine or auto-wait beyond
  polling for selectors. Suites that need that stay in Playwright and can run beside Rigel.
* The CDP message layer is testable against a fake server, so CI needs no browser; a
  real-browser test runs with `RIGEL_TEST_BROWSER=1`.

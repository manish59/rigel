//! `pm.browser`: drive a real Chrome, Chromium or Edge over the DevTools Protocol.
//!
//! The browser is launched headless with a throw-away profile directory (never the user's own
//! profile), connected to over its debugging WebSocket, and killed when the run ends. Nothing
//! here needs Playwright or a driver binary.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde_json::{Value, json};
use tokio::process::{Child, Command};

use crate::cdp::Cdp;
use crate::config::{BrowserConfig, Context};

/// Where Chrome-family browsers usually live.
const CANDIDATES: &[&str] = &[
    "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
    "/Applications/Chromium.app/Contents/MacOS/Chromium",
    "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
    "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
    "/usr/bin/google-chrome",
    "/usr/bin/google-chrome-stable",
    "/usr/bin/chromium",
    "/usr/bin/chromium-browser",
    "/usr/bin/microsoft-edge",
    "/snap/bin/chromium",
    "C:\\Program Files\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Google\\Chrome\\Application\\chrome.exe",
    "C:\\Program Files (x86)\\Microsoft\\Edge\\Application\\msedge.exe",
    "C:\\Program Files\\Microsoft\\Edge\\Application\\msedge.exe",
];

/// Find a browser: the configured path, `RIGEL_BROWSER`, then the usual places.
pub fn find_browser(cfg: &BrowserConfig) -> Option<PathBuf> {
    let configured = cfg
        .executable
        .clone()
        .or_else(|| std::env::var("RIGEL_BROWSER").ok())
        .filter(|p| !p.is_empty());
    if let Some(p) = configured {
        let p = PathBuf::from(p);
        return p.is_file().then_some(p);
    }
    CANDIDATES.iter().map(PathBuf::from).find(|p| p.is_file())
}

/// A running browser with one page.
pub struct Browser {
    cdp: Cdp,
    child: Option<Child>,
    _profile: Option<tempfile::TempDir>,
    timeout: Duration,
    allow_file_urls: bool,
    shots: usize,
}

impl std::fmt::Debug for Browser {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Browser").finish()
    }
}

impl Browser {
    /// Launch a browser per `cfg` and connect to its first page.
    pub async fn launch(cfg: &BrowserConfig) -> Result<Self, String> {
        let exe = find_browser(cfg).ok_or(
            "no Chrome, Chromium or Edge found (install one, or set `executable` in browser.toml \
             or RIGEL_BROWSER)",
        )?;
        let profile = tempfile::Builder::new()
            .prefix("rigel-browser-")
            .tempdir()
            .map_err(|e| format!("cannot create a browser profile directory: {e}"))?;
        let mut cmd = Command::new(&exe);
        cmd.arg(format!("--user-data-dir={}", profile.path().display()))
            .arg("--remote-debugging-port=0")
            .arg("--remote-debugging-address=127.0.0.1")
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-extensions",
                "--disable-background-networking",
                "--disable-sync",
                "--disable-default-apps",
                "--password-store=basic",
                "--use-mock-keychain",
                "--window-size=1280,800",
                "about:blank",
            ]);
        if cfg.headless {
            cmd.arg("--headless=new").arg("--disable-gpu");
        }
        if cfg.no_sandbox {
            cmd.arg("--no-sandbox");
        }
        cmd.stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        let child = cmd
            .spawn()
            .map_err(|e| format!("cannot start {}: {e}", exe.display()))?;
        let timeout = Duration::from_millis(cfg.timeout_ms.max(1000));
        let port = wait_for_port(profile.path(), timeout.min(Duration::from_secs(20))).await?;
        let ws = page_ws_url(port).await?;
        let cdp = Cdp::connect(&ws).await?;
        Ok(Self {
            cdp,
            child: Some(child),
            _profile: Some(profile),
            timeout,
            allow_file_urls: cfg.allow_file_urls,
            shots: 0,
        })
    }

    /// Wrap an existing DevTools connection (tests, or an embedder's own browser).
    pub fn attach(cdp: Cdp, cfg: &BrowserConfig) -> Self {
        Self {
            cdp,
            child: None,
            _profile: None,
            timeout: Duration::from_millis(cfg.timeout_ms.max(1)),
            allow_file_urls: cfg.allow_file_urls,
            shots: 0,
        }
    }

    /// Stop the browser and delete its profile.
    pub async fn close(mut self) {
        let _ = self
            .cdp
            .send("Browser.close", json!({}), Duration::from_secs(2))
            .await;
        if let Some(mut c) = self.child.take() {
            let _ = c.kill().await;
        }
    }

    fn budget(&self, arg: &Value, remaining: Duration) -> Duration {
        arg.get("timeout_ms")
            .and_then(Value::as_u64)
            .map_or(self.timeout, Duration::from_millis)
            .min(remaining)
    }

    /// Poll `expr` (a JS expression) until it is truthy; returns its value.
    async fn poll(&self, expr: &str, what: &str, budget: Duration) -> Result<Value, String> {
        let end = Instant::now() + budget;
        let mut last_err = None;
        loop {
            match self.cdp.evaluate(expr, Duration::from_secs(5)).await {
                Ok(v) if v != Value::Null && v != json!(false) => return Ok(v),
                Ok(_) => {}
                // The page may be navigating; keep trying.
                Err(e) => last_err = Some(e),
            }
            if Instant::now() >= end {
                return Err(format!(
                    "timed out after {} ms waiting for {what}{}",
                    budget.as_millis(),
                    last_err.map(|e| format!(" ({e})")).unwrap_or_default()
                ));
            }
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    fn check_url(&self, ctx: &Context, url: &str) -> Result<(), String> {
        let parsed = url::Url::parse(url).map_err(|e| format!("invalid URL `{url}`: {e}"))?;
        match parsed.scheme() {
            "http" | "https" => ctx.check("GET", url),
            "file" if self.allow_file_urls => Ok(()),
            "about" if url == "about:blank" => Ok(()),
            s => Err(format!(
                "pm.browser.open refuses `{s}:` URLs (only http and https{})",
                if s == "file" {
                    "; set allow_file_urls in browser.toml"
                } else {
                    ""
                }
            )),
        }
    }

    /// Run one `pm.browser` operation.
    pub async fn run(
        &mut self,
        ctx: &Context,
        arg: &Value,
        remaining: Duration,
    ) -> Result<Value, String> {
        let text = |k: &str| arg.get(k).and_then(Value::as_str).unwrap_or("").to_owned();
        let lit = |k: &str| serde_json::to_string(&text(k)).unwrap_or_else(|_| "\"\"".into());
        let budget = self.budget(arg, remaining);
        match text("op").as_str() {
            "open" => {
                let url = text("url");
                self.check_url(ctx, &url)?;
                if let Some(v) = arg.get("viewport").and_then(Value::as_object) {
                    let n = |k: &str, d: u64| v.get(k).and_then(Value::as_u64).unwrap_or(d);
                    self.cdp
                        .send(
                            "Emulation.setDeviceMetricsOverride",
                            json!({"width": n("width", 1280), "height": n("height", 800), "deviceScaleFactor": 1, "mobile": false}),
                            budget,
                        )
                        .await?;
                }
                self.cdp.send("Page.enable", json!({}), budget).await?;
                let mut rx = self.cdp.subscribe();
                let nav = self
                    .cdp
                    .send("Page.navigate", json!({"url": url}), budget)
                    .await?;
                if let Some(e) = nav.get("errorText").and_then(Value::as_str) {
                    return Err(format!("pm.browser.open {url}: {e}"));
                }
                // A same-document navigation fires no load event; do not fail for that.
                let _ = Cdp::wait_event(&mut rx, "Page.loadEventFired", budget).await;
                let title = self
                    .cdp
                    .evaluate("document.title", budget)
                    .await
                    .unwrap_or(Value::Null);
                Ok(json!({"url": url, "title": title, "summary": format!("loaded {url}")}))
            }
            "click" => {
                let sel = lit("selector");
                let find = format!(
                    "(()=>{{const el=document.querySelector({sel});if(!el)return null;el.scrollIntoView({{block:'center',inline:'center'}});const r=el.getBoundingClientRect();return {{x:r.left+r.width/2,y:r.top+r.height/2,w:r.width,h:r.height}};}})()"
                );
                let p = self
                    .poll(&find, &format!("`{}` to appear", text("selector")), budget)
                    .await?;
                let (x, y) = (
                    p["x"].as_f64().unwrap_or(0.0),
                    p["y"].as_f64().unwrap_or(0.0),
                );
                if p["w"].as_f64().unwrap_or(0.0) <= 0.0 {
                    self.cdp
                        .evaluate(&format!("document.querySelector({sel}).click()"), budget)
                        .await?;
                } else {
                    for (kind, extra) in
                        [("mouseMoved", 0), ("mousePressed", 1), ("mouseReleased", 1)]
                    {
                        self.cdp
                            .send(
                                "Input.dispatchMouseEvent",
                                json!({"type": kind, "x": x, "y": y, "button": if extra == 0 { "none" } else { "left" }, "clickCount": extra}),
                                budget,
                            )
                            .await?;
                    }
                }
                Ok(json!({"summary": format!("clicked {}", text("selector"))}))
            }
            "fill" => {
                let sel = lit("selector");
                let val = lit("text");
                let js = format!(
                    "(()=>{{const el=document.querySelector({sel});if(!el)return null;el.focus();if(el.isContentEditable){{el.textContent={val};}}else{{const d=Object.getOwnPropertyDescriptor(Object.getPrototypeOf(el),'value');if(d&&d.set)d.set.call(el,{val});else el.value={val};}}el.dispatchEvent(new Event('input',{{bubbles:true}}));el.dispatchEvent(new Event('change',{{bubbles:true}}));return true;}})()"
                );
                self.poll(&js, &format!("`{}` to appear", text("selector")), budget)
                    .await?;
                Ok(json!({"summary": format!("filled {}", text("selector"))}))
            }
            "text" => {
                let sel = lit("selector");
                let js = format!(
                    "(()=>{{const el=document.querySelector({sel});return el?(el.innerText!==undefined?el.innerText:el.textContent):null;}})()"
                );
                // An empty element has empty text, which `poll` treats as found (not null/false).
                let v = self
                    .poll(&js, &format!("`{}` to appear", text("selector")), budget)
                    .await?;
                Ok(v)
            }
            "waitFor" => {
                if let Some(sel) = arg.get("selector").and_then(Value::as_str) {
                    let js = format!(
                        "!!document.querySelector({})",
                        serde_json::to_string(sel).unwrap_or_default()
                    );
                    self.poll(&js, &format!("`{sel}` to appear"), budget)
                        .await?;
                    Ok(json!({"summary": format!("found {sel}")}))
                } else if let Some(u) = arg.get("url").and_then(Value::as_str) {
                    let js = format!(
                        "location.href.includes({})",
                        serde_json::to_string(u).unwrap_or_default()
                    );
                    self.poll(&js, &format!("the URL to contain `{u}`"), budget)
                        .await?;
                    Ok(json!({"summary": format!("url contains {u}")}))
                } else {
                    Err("pm.browser.waitFor needs a selector or a url".into())
                }
            }
            "screenshot" => {
                let full = arg
                    .get("fullPage")
                    .and_then(Value::as_bool)
                    .unwrap_or(false);
                let r = self
                    .cdp
                    .send(
                        "Page.captureScreenshot",
                        json!({"format": "png", "captureBeyondViewport": full}),
                        budget,
                    )
                    .await?;
                let b64 = r
                    .get("data")
                    .and_then(Value::as_str)
                    .ok_or("the browser sent no screenshot data")?;
                let bytes = base64::engine::general_purpose::STANDARD
                    .decode(b64)
                    .map_err(|e| format!("bad screenshot data: {e}"))?;
                self.shots += 1;
                let name = text("name");
                let file = if name.is_empty() {
                    format!("browser-{}.png", self.shots)
                } else {
                    format!("{}.png", safe_name(&name))
                };
                let dir = ctx.artifacts_dir.join(safe_name(&ctx.run_id));
                std::fs::create_dir_all(&dir)
                    .map_err(|e| format!("cannot save the screenshot: {e}"))?;
                let path = dir.join(file);
                std::fs::write(&path, &bytes)
                    .map_err(|e| format!("cannot save the screenshot: {e}"))?;
                let mut out = json!({"path": path.display().to_string(), "bytes": bytes.len(), "summary": format!("screenshot {} bytes", bytes.len())});
                if arg.get("base64").and_then(Value::as_bool).unwrap_or(false) {
                    out["base64"] = json!(b64);
                }
                Ok(out)
            }
            "cookies" => {
                let r = self
                    .cdp
                    .send("Network.getAllCookies", json!({}), budget)
                    .await?;
                Ok(r.get("cookies").cloned().unwrap_or_else(|| json!([])))
            }
            "localStorage" => {
                let js = match arg.get("key").and_then(Value::as_str) {
                    Some(k) => format!(
                        "localStorage.getItem({})",
                        serde_json::to_string(k).unwrap_or_default()
                    ),
                    None => "Object.assign({}, localStorage)".to_owned(),
                };
                self.cdp.evaluate(&js, budget).await
            }
            "evaluate" => self.cdp.evaluate(&text("js"), budget).await,
            "url" => self.cdp.evaluate("location.href", budget).await,
            other => Err(format!("pm.browser: unknown operation `{other}`")),
        }
    }
}

fn safe_name(s: &str) -> String {
    let n: String = s
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    if n.is_empty() { "run".into() } else { n }
}

async fn wait_for_port(profile: &Path, timeout: Duration) -> Result<u16, String> {
    let file = profile.join("DevToolsActivePort");
    let end = Instant::now() + timeout;
    loop {
        if let Ok(t) = tokio::fs::read_to_string(&file).await
            && let Some(p) = t.lines().next().and_then(|l| l.trim().parse::<u16>().ok())
        {
            return Ok(p);
        }
        if Instant::now() >= end {
            return Err("the browser did not start in time (no DevToolsActivePort)".into());
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

async fn page_ws_url(port: u16) -> Result<String, String> {
    let http = reqwest::Client::builder()
        .no_proxy()
        .timeout(Duration::from_secs(5))
        .build()
        .map_err(|e| e.to_string())?;
    let base = format!("http://127.0.0.1:{port}");
    for _ in 0..40 {
        if let Ok(r) = http.get(format!("{base}/json/list")).send().await
            && let Ok(text) = r.text().await
            && let Ok(list) = serde_json::from_str::<Value>(&text)
            && let Some(u) = list
                .as_array()
                .into_iter()
                .flatten()
                .find(|t| t["type"] == "page")
                .and_then(|t| t["webSocketDebuggerUrl"].as_str())
        {
            return Ok(u.to_owned());
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    Err("the browser opened no page to drive".into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::cdp::fake;
    use std::sync::Arc;

    fn ctx(dir: &Path) -> Context {
        Context {
            root: dir.to_path_buf(),
            vars: Default::default(),
            scope: String::new(),
            environment: None,
            store: None,
            production: false,
            allow_prod_writes: false,
            run_id: "run/1".into(),
            guard: None,
            artifacts_dir: dir.join("artifacts"),
        }
    }

    async fn browser(
        reply: impl Fn(&str, &Value) -> (Result<Value, String>, Vec<(String, Value)>)
        + Send
        + Sync
        + 'static,
    ) -> (Browser, Arc<std::sync::Mutex<Vec<(String, Value)>>>) {
        let (url, log) = fake::serve(reply).await;
        let cdp = Cdp::connect(&url).await.unwrap();
        (
            Browser::attach(
                cdp,
                &BrowserConfig {
                    timeout_ms: 1500,
                    ..Default::default()
                },
            ),
            log,
        )
    }

    const R: Duration = Duration::from_secs(10);

    #[tokio::test]
    async fn open_navigates_waits_for_load_and_refuses_odd_schemes() {
        let dir = tempfile::tempdir().unwrap();
        let (mut b, log) = browser(|m, _| match m {
            "Page.navigate" => (
                Ok(json!({"frameId": "f"})),
                vec![("Page.loadEventFired".into(), json!({}))],
            ),
            "Runtime.evaluate" => (Ok(json!({"result": {"value": "Home"}})), vec![]),
            _ => (Ok(json!({})), vec![]),
        })
        .await;
        let c = ctx(dir.path());
        let r = b
            .run(
                &c,
                &json!({"op": "open", "url": "http://localhost:3000/"}),
                R,
            )
            .await
            .unwrap();
        assert_eq!(r["title"], "Home");
        assert!(
            log.lock()
                .unwrap()
                .iter()
                .any(|(m, p)| m == "Page.navigate" && p["url"] == "http://localhost:3000/")
        );
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "chrome://settings",
            "data:text/html,x",
        ] {
            let e = b
                .run(&c, &json!({"op": "open", "url": bad}), R)
                .await
                .unwrap_err();
            assert!(e.contains("refuses"), "{bad}: {e}");
        }
        // The refused URLs never reached the browser.
        assert_eq!(
            log.lock()
                .unwrap()
                .iter()
                .filter(|(m, _)| m == "Page.navigate")
                .count(),
            1
        );
    }

    #[tokio::test]
    async fn click_finds_the_element_then_sends_a_real_mouse_click() {
        let dir = tempfile::tempdir().unwrap();
        let (mut b, log) = browser(|m, _| match m {
            "Runtime.evaluate" => (
                Ok(json!({"result": {"value": {"x": 40.0, "y": 12.5, "w": 80.0, "h": 25.0}}})),
                vec![],
            ),
            _ => (Ok(json!({})), vec![]),
        })
        .await;
        b.run(
            &ctx(dir.path()),
            &json!({"op": "click", "selector": "#go\"x"}),
            R,
        )
        .await
        .unwrap();
        let l = log.lock().unwrap();
        // The selector reaches the page as a JSON string literal, quotes escaped.
        assert!(
            l[0].1["expression"]
                .as_str()
                .unwrap()
                .contains("querySelector(\"#go\\\"x\")")
        );
        let types: Vec<_> = l
            .iter()
            .filter(|(m, _)| m == "Input.dispatchMouseEvent")
            .map(|(_, p)| p["type"].as_str().unwrap().to_owned())
            .collect();
        assert_eq!(types, ["mouseMoved", "mousePressed", "mouseReleased"]);
        assert_eq!(l.last().unwrap().1["x"], 40.0);
    }

    #[tokio::test]
    async fn waiting_for_a_missing_selector_times_out_with_what_it_waited_for() {
        let dir = tempfile::tempdir().unwrap();
        let (mut b, _) = browser(|_, _| (Ok(json!({"result": {"value": false}})), vec![])).await;
        let e = b
            .run(
                &ctx(dir.path()),
                &json!({"op": "waitFor", "selector": ".never", "timeout_ms": 250}),
                R,
            )
            .await
            .unwrap_err();
        assert!(
            e.contains("timed out after 250 ms waiting for `.never` to appear"),
            "{e}"
        );
    }

    #[tokio::test]
    async fn text_fill_evaluate_and_cookies_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let (mut b, log) = browser(|m, p| match m {
            "Runtime.evaluate" if p["expression"].as_str().unwrap().contains("innerText") => {
                (Ok(json!({"result": {"value": "Welcome, Ava"}})), vec![])
            }
            "Network.getAllCookies" => (
                Ok(json!({"cookies": [{"name": "sid", "value": "x"}]})),
                vec![],
            ),
            _ => (Ok(json!({"result": {"value": true}})), vec![]),
        })
        .await;
        let c = ctx(dir.path());
        assert_eq!(
            b.run(&c, &json!({"op": "text", "selector": "h1"}), R)
                .await
                .unwrap(),
            json!("Welcome, Ava")
        );
        b.run(
            &c,
            &json!({"op": "fill", "selector": "#email", "text": "a@b.c"}),
            R,
        )
        .await
        .unwrap();
        assert!(log.lock().unwrap().iter().any(|(_, p)| {
            p["expression"]
                .as_str()
                .is_some_and(|e| e.contains("\"a@b.c\"") && e.contains("dispatchEvent"))
        }));
        assert_eq!(
            b.run(&c, &json!({"op": "cookies"}), R).await.unwrap()[0]["name"],
            "sid"
        );
        assert_eq!(
            b.run(&c, &json!({"op": "evaluate", "js": "1+1"}), R)
                .await
                .unwrap(),
            json!(true)
        );
    }

    #[tokio::test]
    async fn screenshots_are_written_under_the_run_folder() {
        let dir = tempfile::tempdir().unwrap();
        let png = base64::engine::general_purpose::STANDARD.encode(b"\x89PNG fake");
        let (mut b, _) = browser(move |m, _| match m {
            "Page.captureScreenshot" => (Ok(json!({"data": png})), vec![]),
            _ => (Ok(json!({})), vec![]),
        })
        .await;
        let c = ctx(dir.path());
        let r = b.run(&c, &json!({"op": "screenshot"}), R).await.unwrap();
        let path = PathBuf::from(r["path"].as_str().unwrap());
        assert!(
            path.starts_with(dir.path().join("artifacts").join("run_1")),
            "{path:?}"
        );
        assert_eq!(std::fs::read(&path).unwrap(), b"\x89PNG fake");
        let r2 = b
            .run(&c, &json!({"op": "screenshot", "name": "after login"}), R)
            .await
            .unwrap();
        assert!(r2["path"].as_str().unwrap().ends_with("after_login.png"));
    }
}

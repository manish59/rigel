//! Code-first tests: JavaScript test files (`*.test.js`) run by the same
//! engine and sandbox as collection scripts. `rigel.send(path, {vars})` runs a
//! collection request through [`send_one`] (variables, auth, cookies, redirects,
//! guard) and `rigel.request({...})` sends an ad-hoc request the same way.
//!
//! Each file becomes one [`RequestResult`] (method `TEST`) whose tests are the
//! file's tests, so every reporter works unchanged.

use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rigel_model::{
    Auth, Body, Collection, CollectionMeta, Folder, KeyValue, Request, RequestSettings, Scripts,
};
use rigel_script::{
    Phase, ScriptInfo, ScriptInput, ScriptLang, ScriptRequest, VarMap, VariableScopes,
};
use serde_json::{Value, json};

use crate::runner::{
    BoxFut, RequestResult, RunOptions, RunStats, RunSummary, Runner, account, join_bounded,
};
use crate::single::{
    RigelCall, RunnerHost, RuntimeLog, SendOptions, Trust, initial_scopes, send_one,
};

/// One test file to run.
#[derive(Debug, Clone)]
pub struct TestFile {
    /// Path shown in reports.
    pub path: String,
    /// Source text.
    pub code: String,
}

/// A collection with no requests, for test files run without one (they can
/// still use `rigel.request`).
pub fn empty_collection() -> Collection {
    Collection {
        meta: CollectionMeta {
            network: Default::default(),
            git: Default::default(),
            name: "tests".into(),
            format: rigel_model::FORMAT_VERSION,
            description: None,
            variables: vec![],
            auth: Auth::None,
            scripts: Scripts::default(),
        },
        root: Folder {
            name: String::new(),
            seq: 0,
            path: String::new(),
            auth: Auth::None,
            scripts: Scripts::default(),
            items: vec![],
        },
        environments: vec![],
    }
}

/// Variables a test file's `rigel.send` calls carry from one call to the next.
#[derive(Default)]
struct FileState {
    globals: VarMap,
    environment: VarMap,
    collection: VarMap,
}

fn obj_pairs(v: &Value) -> Vec<(String, String)> {
    v.as_object()
        .map(|o| {
            o.iter()
                .map(|(k, v)| {
                    (
                        k.clone(),
                        v.as_str().map_or_else(|| v.to_string(), str::to_owned),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// Apply call options (`headers`, `query`, `json`, `body`, `bearer`) to `req`.
fn apply_overrides(req: &mut Request, arg: &Value) {
    for (k, v) in obj_pairs(&arg["headers"]) {
        req.headers.retain(|h| !h.key.eq_ignore_ascii_case(&k));
        req.headers.push(KeyValue::new(k, v));
    }
    for (k, v) in obj_pairs(&arg["query"]) {
        req.params.push(KeyValue::new(k, v));
    }
    if let Some(text) = arg["json"].as_str() {
        req.body = Body::Json { text: text.into() };
    } else if let Some(text) = arg["body"].as_str() {
        req.body = Body::Raw {
            text: text.into(),
            content_type: None,
        };
    }
    if let Some(token) = arg["bearer"].as_str() {
        req.auth = Auth::Bearer {
            token: token.into(),
        };
    }
}

/// Find a request by file path (with or without `.req.toml`) or by name.
fn find_request(collection: &Collection, path: &str) -> Option<(String, Request)> {
    let want = path.trim_start_matches("./");
    let flat = collection.flatten();
    let hit = flat
        .iter()
        .find(|(_, i)| {
            i.path == want
                || i.path.strip_suffix(".req.toml") == Some(want)
                || i.path.rsplit('/').next() == Some(want)
        })
        .or_else(|| flat.iter().find(|(_, i)| i.request.name == want))?;
    Some((hit.1.path.clone(), hit.1.request.clone()))
}

/// Everything a file's `rigel.*` calls need.
struct FileApi {
    http: crate::HttpClient,
    engines: Arc<rigel_script::Engines>,
    collection: Arc<Collection>,
    template: SendOptions,
    handle: tokio::runtime::Handle,
    state: Mutex<FileState>,
}

impl FileApi {
    fn call(&self, arg: Value, timeout: Duration) -> Result<Value, String> {
        let text = |k: &str| arg[k].as_str().unwrap_or("").to_owned();
        match arg["op"].as_str().unwrap_or("") {
            "set_var" => {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.environment.insert(text("key"), text("value"));
                Ok(Value::Null)
            }
            "get_var" => {
                let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                let key = text("key");
                Ok(st
                    .environment
                    .get(&key)
                    .or_else(|| st.collection.get(&key))
                    .or_else(|| st.globals.get(&key))
                    .map_or(Value::Null, |v| Value::String(v.clone())))
            }
            op @ ("send" | "request") => {
                let (path, mut req) = if op == "send" {
                    find_request(&self.collection, &text("path"))
                        .ok_or_else(|| format!("no request {:?} in the collection", text("path")))?
                } else {
                    let mut r = Request::new("request", text("method").to_uppercase(), text("url"));
                    r.settings = RequestSettings::default();
                    (String::new(), r)
                };
                apply_overrides(&mut req, &arg);
                let call_vars = obj_pairs(&arg["vars"]);
                let mut opts = self.template.clone();
                {
                    let st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    opts.globals = st.globals.clone();
                    opts.environment_overrides = st.environment.clone();
                    opts.collection_overrides = st.collection.clone();
                }
                let before: Vec<(String, Option<String>)> = call_vars
                    .iter()
                    .map(|(k, _)| (k.clone(), opts.environment_overrides.get(k).cloned()))
                    .collect();
                opts.environment_overrides.extend(call_vars);
                let started = Instant::now();
                let out = self
                    .handle
                    .block_on(async {
                        tokio::time::timeout(
                            timeout,
                            send_one(
                                &self.http,
                                &self.engines,
                                &self.collection,
                                &path,
                                &req,
                                &opts,
                            ),
                        )
                        .await
                    })
                    .map_err(|_| "rigel.send timed out (script time limit)".to_owned())?
                    .map_err(|e| e.to_string())?;
                {
                    let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                    st.globals = out.variables.globals.clone();
                    st.environment = out.variables.environment.clone();
                    st.collection = out.variables.collection.clone();
                    // Per-call `vars` apply to that call only.
                    for (k, old) in before {
                        match old {
                            Some(v) => st.environment.insert(k, v),
                            None => st.environment.shift_remove(&k),
                        };
                    }
                }
                let Some(res) = out.response else {
                    return Err(out
                        .result
                        .error
                        .unwrap_or_else(|| "request failed".to_owned()));
                };
                Ok(json!({
                    "status": res.status,
                    "status_text": res.status_text,
                    "headers": res.headers,
                    "body": String::from_utf8_lossy(&res.body),
                    "time_ms": started.elapsed().as_millis() as u64,
                    "size": res.size,
                    "final_url": res.final_url,
                    "tests": out.result.tests,
                }))
            }
            other => Err(format!("unknown rigel operation {other:?}")),
        }
    }
}

/// Error on every test file of an untrusted collection.
pub const UNTRUSTED_TESTS: &str = "workspace not trusted: test files are code and were not run. \
     Trust the collection to run them";

/// An empty result for the test file at `path`.
fn blank_result(path: &str) -> RequestResult {
    let name = path.rsplit('/').next().unwrap_or(path).to_owned();
    RequestResult {
        iteration: 0,
        path: path.to_owned(),
        name,
        folders: vec![],
        method: "TEST".into(),
        url: path.to_owned(),
        status: None,
        status_text: String::new(),
        time_ms: 0,
        time_us: 0,
        size: 0,
        tests: vec![],
        console: vec![],
        error: None,
        skipped: false,
        visualizer: None,
        attempts: 1,
        flaky: false,
        quarantined: false,
        steps: vec![],
    }
}

impl Runner {
    /// Run code-first test files. Files run concurrently up to `opts.parallel`
    /// (each has its own variable state); results are in file order.
    /// `grep` keeps only tests whose full name matches (regex, case-insensitive).
    pub async fn run_test_files(
        &self,
        collection: &Collection,
        files: &[TestFile],
        opts: &RunOptions,
        grep: Option<&str>,
        mut on_result: impl FnMut(&RequestResult),
    ) -> RunSummary {
        let started = Instant::now();
        let seed = opts.seed.unwrap_or(0).min(crate::runner::MAX_SEED);
        let run_id = opts
            .run_id
            .clone()
            .unwrap_or_else(|| uuid::Uuid::new_v4().simple().to_string()[..8].to_owned());
        self.http.set_base_dir(opts.base_dir.clone());
        if let Some(n) = &opts.network {
            self.http.set_network(n.clone());
        }
        let collection = Arc::new(collection.clone());
        let template = SendOptions {
            environment: opts.environment.clone(),
            environment_overrides: opts.environment_overrides.clone(),
            globals: opts.globals.clone(),
            collection_overrides: opts.collection_overrides.clone(),
            base_dir: opts.base_dir.clone(),
            allow_outside_files: opts.allow_outside_files,
            script_limits: opts.script_limits,
            interactive: opts.interactive,
            run_scripts: true,
            network: opts.network.clone(),
            tokens: Some(self.tokens.clone()),
            guard: opts.guard.clone(),
            capture: opts.capture.clone(),
            db: opts.db.clone(),
            messages: opts.messages.clone(),
            integrations: opts.integrations.clone(),
            protocols: opts.protocols.clone(),
            trust: opts.trust,
            secret_resolver: opts.secret_resolver.clone(),
            contract: opts.contract.clone(),
            seed: None,
        };
        // Test files are code: an untrusted collection's files are refused, never run.
        if opts.trust != crate::Trust::Full {
            return self.refuse_untrusted(
                &collection,
                files,
                opts,
                started,
                seed,
                run_id,
                on_result,
            );
        }
        let handle = tokio::runtime::Handle::current();
        let jobs: Vec<BoxFut<'_, RequestResult>> = files
            .iter()
            .map(|f| {
                let api = Arc::new(FileApi {
                    http: self.http.clone(),
                    engines: self.engines.clone(),
                    collection: collection.clone(),
                    template: template.clone(),
                    handle: handle.clone(),
                    state: Mutex::new(FileState {
                        globals: opts.globals.clone(),
                        environment: opts.environment_overrides.clone(),
                        collection: opts.collection_overrides.clone(),
                    }),
                });
                let (collection, run_id) = (collection.clone(), run_id.clone());
                Box::pin(async move {
                    self.run_file(&collection, f, opts, grep, api, seed, run_id)
                        .await
                }) as BoxFut<'_, RequestResult>
            })
            .collect();
        let results = join_bounded(opts.parallel.max(1), jobs).await;
        let mut stats = RunStats {
            iterations: 1,
            ..Default::default()
        };
        for r in &results {
            account(&mut stats, r);
            on_result(r);
        }
        RunSummary {
            collection: collection.meta.name.clone(),
            environment: opts.environment.as_ref().map(|e| e.name.clone()),
            results,
            stats,
            duration_ms: started.elapsed().as_millis() as u64,
            seed,
            run_id,
            hooks: vec![],
            cancelled: false,
            variables: VariableScopes::default(),
        }
    }

    /// The summary of a restricted run: every file fails with the reason, none runs.
    #[allow(clippy::too_many_arguments)]
    fn refuse_untrusted(
        &self,
        collection: &Collection,
        files: &[TestFile],
        opts: &RunOptions,
        started: Instant,
        seed: u64,
        run_id: String,
        mut on_result: impl FnMut(&RequestResult),
    ) -> RunSummary {
        let mut stats = RunStats {
            iterations: 1,
            ..Default::default()
        };
        let results: Vec<RequestResult> = files
            .iter()
            .map(|f| {
                let mut r = blank_result(&f.path);
                r.error = Some(UNTRUSTED_TESTS.into());
                r
            })
            .collect();
        for r in &results {
            account(&mut stats, r);
            on_result(r);
        }
        RunSummary {
            collection: collection.meta.name.clone(),
            environment: opts.environment.as_ref().map(|e| e.name.clone()),
            results,
            stats,
            duration_ms: started.elapsed().as_millis() as u64,
            seed,
            run_id,
            hooks: vec![],
            cancelled: false,
            variables: VariableScopes::default(),
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn run_file(
        &self,
        collection: &Collection,
        file: &TestFile,
        opts: &RunOptions,
        grep: Option<&str>,
        api: Arc<FileApi>,
        seed: u64,
        run_id: String,
    ) -> RequestResult {
        let started = Instant::now();
        let mut result = blank_result(&file.path);
        let name = result.name.clone();
        let steps: Arc<crate::steps::StepSink> = Arc::default();
        let python = file.path.ends_with(".py");
        let lang = if python {
            ScriptLang::Python
        } else {
            ScriptLang::Js
        };
        let code = if python {
            rigel_script::codefirst::wrap_python(&file.code, &file.path, grep)
        } else {
            rigel_script::codefirst::wrap(&file.code, &file.path, grep)
        };
        let input = Arc::new(ScriptInput {
            phase: Phase::PreRequest,
            variables: initial_scopes(
                collection,
                opts.environment.as_ref(),
                &opts.globals,
                &opts.environment_overrides,
                &opts.collection_overrides,
            ),
            request: ScriptRequest {
                method: "GET".into(),
                ..Default::default()
            },
            response: None,
            info: ScriptInfo {
                request_name: name,
                request_path: file.path.clone(),
                iteration: 0,
                iteration_count: 1,
                environment_name: opts.environment.as_ref().map(|e| e.name.clone()),
                run_id,
                seed: Some(seed),
                stream: 0,
                choices: Default::default(),
            },
        });
        let call: RigelCall = {
            let api = api.clone();
            Arc::new(move |arg, timeout| api.call(arg, timeout))
        };
        let host: Arc<dyn rigel_script::ScriptHost> = Arc::new(RunnerHost {
            http: self.http.clone(),
            settings: RequestSettings::default(),
            handle: tokio::runtime::Handle::current(),
            guard: opts.guard.clone(),
            capture: opts.capture.clone(),
            db: opts.db.clone(),
            messages: opts.messages.clone(),
            integrations: opts.integrations.clone(),
            secret_resolver: opts.secret_resolver.clone(),
            lib_dir: Some(opts.base_dir.join("scripts")),
            steps: steps.clone(),
            trusted: opts.trust == Trust::Full,
            log: Arc::new(RuntimeLog::default()),
            fixtures: Some(Arc::new(crate::fixtures::Fixtures::new(
                &opts.base_dir,
                opts.fixture_data.clone(),
            ))),
            cancel: opts.cancel.clone(),
            rigel: Some(call),
            netlog: crate::netlog::current(),
        });
        let engines = self.engines.clone();
        let limits = opts.script_limits;
        let out = tokio::task::spawn_blocking(move || {
            engines.run_with_host(lang, &code, &input, &limits, Some(host))
        })
        .await
        .unwrap_or_else(|e| Err(rigel_script::ScriptError::Internal(e.to_string())));
        match out {
            Ok(o) => {
                result.tests = o.tests;
                result.console = o.console;
                result.error = o.error;
            }
            Err(e) => result.error = Some(e.to_string()),
        }
        result.steps = steps.take();
        result.time_ms = started.elapsed().as_millis() as u64;
        result
    }
}

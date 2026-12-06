//! Importer, auth-scheme and script-function plugins. Each call gets a fresh instance,
//! so plugins hold no state between calls and a trap never poisons later calls.

use std::sync::Arc;

use base64::Engine as _;
use rigel_import::{ImportError, Imported, Importer, empty_collection};
use rigel_model::{Body, Item, KeyValue, Request, RequestItem, fs::slugify};
use serde_json::{Value, json};

use crate::error::PluginError;
use crate::loaded::LoadedPlugin;
use crate::manifest::Kind;
use crate::runtime::{
    Instance, Prepared, guest, instantiate_auth, instantiate_importer, instantiate_script,
};

fn wrong(plugin: &LoadedPlugin, kind: &'static str) -> PluginError {
    PluginError::WrongKind {
        id: plugin.id().into(),
        kind,
    }
}

// ---------------------------------------------------------------- importer

/// An importer implemented by a plugin; usable wherever a `rigel_import::Importer` is.
pub struct PluginImporter {
    plugin: Arc<LoadedPlugin>,
    id: &'static str,
}

impl PluginImporter {
    /// Wrap a loaded importer plugin (asks it for its format id once).
    pub fn new(plugin: Arc<LoadedPlugin>) -> Result<Self, PluginError> {
        let mut inst = open_importer(&plugin)?;
        let id = inst.call(|b, s| b.rigel_plugin_importer().call_id(s))?;
        Ok(Self {
            plugin,
            id: Box::leak(id.into_boxed_str()),
        })
    }
}

fn open_importer(
    plugin: &LoadedPlugin,
) -> Result<Instance<crate::runtime::ImporterBindings>, PluginError> {
    let Prepared::Importer(pre) = &plugin.prepared else {
        return Err(wrong(plugin, "importer"));
    };
    instantiate_importer(
        pre,
        plugin.id(),
        &plugin.caps,
        plugin.limits,
        plugin.secrets.clone(),
    )
}

impl Importer for PluginImporter {
    fn id(&self) -> &'static str {
        self.id
    }

    fn detect(&self, input: &str) -> bool {
        open_importer(&self.plugin)
            .and_then(|mut i| i.call(|b, s| b.rigel_plugin_importer().call_detect(s, input)))
            .unwrap_or(false)
    }

    fn import(&self, input: &str) -> Result<Imported, ImportError> {
        let invalid = |message: String| ImportError::Invalid {
            format: self.id,
            message,
        };
        let mut inst = open_importer(&self.plugin).map_err(|e| invalid(e.to_string()))?;
        let r = inst
            .call(|b, s| b.rigel_plugin_importer().call_convert(s, input))
            .and_then(|r| guest(self.plugin.id(), r))
            .map_err(|e| invalid(e.to_string()))?;
        collection_from_json(&r, self.id).map_err(invalid)
    }
}

/// Build a collection from the plugin importer JSON contract:
/// `{"name", "requests": [{"name","method","url","headers":[[k,v]],"body":"text"}], "warnings": []}`.
fn collection_from_json(text: &str, _format: &str) -> Result<Imported, String> {
    let v: Value =
        serde_json::from_str(text).map_err(|e| format!("importer returned bad JSON: {e}"))?;
    let name = v["name"].as_str().unwrap_or("Imported by plugin");
    let mut collection = empty_collection(name);
    let reqs = v["requests"]
        .as_array()
        .ok_or("importer JSON has no `requests` array")?;
    let mut used = std::collections::HashSet::new();
    for (i, r) in reqs.iter().enumerate() {
        let url = r["url"]
            .as_str()
            .ok_or_else(|| format!("request {i} has no `url`"))?;
        let method = r["method"].as_str().unwrap_or("GET").to_ascii_uppercase();
        let rname = r["name"].as_str().unwrap_or(url);
        let mut req = Request::new(rname, method, url);
        req.seq = i as u32;
        for h in r["headers"].as_array().into_iter().flatten() {
            if let Some(pair) = h.as_array() {
                if let (Some(k), Some(val)) = (
                    pair.first().and_then(Value::as_str),
                    pair.get(1).and_then(Value::as_str),
                ) {
                    req.headers.push(KeyValue::new(k, val));
                }
            } else if let Some(k) = h["key"].as_str() {
                req.headers
                    .push(KeyValue::new(k, h["value"].as_str().unwrap_or("")));
            }
        }
        if let Some(body) = r["body"].as_str() {
            req.body = Body::Raw {
                text: body.to_owned(),
                content_type: None,
            };
        }
        let mut base = slugify(rname);
        if base.is_empty() {
            base = "request".into();
        }
        let mut path = format!("{base}.req.toml");
        let mut n = 2;
        while !used.insert(path.clone()) {
            path = format!("{base}-{n}.req.toml");
            n += 1;
        }
        collection
            .root
            .items
            .push(Item::Request(RequestItem { path, request: req }));
    }
    let warnings = v["warnings"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|w| w.as_str().map(str::to_owned))
        .collect();
    Ok(Imported {
        collection,
        warnings,
        variables: Vec::new(),
    })
}

/// Import `input` trying built-in importers first, then `plugins` (explicit `format` picks one).
pub fn import_with(
    plugins: &[PluginImporter],
    input: &str,
    format: Option<&str>,
) -> Result<Imported, ImportError> {
    match format {
        Some(id) => match plugins.iter().find(|p| p.id == id) {
            Some(p) => p.import(input),
            None => rigel_import::import(input, Some(id)),
        },
        None => match rigel_import::import(input, None) {
            Err(ImportError::UnknownFormat(tried)) => {
                match plugins.iter().find(|p| p.detect(input)) {
                    Some(p) => p.import(input),
                    None => {
                        let extra: Vec<&str> = plugins.iter().map(|p| p.id).collect();
                        Err(ImportError::UnknownFormat(format!(
                            "{tried}, plugins: {}",
                            extra.join(", ")
                        )))
                    }
                }
            }
            other => other,
        },
    }
}

// -------------------------------------------------------------------- auth

/// A request to sign.
#[derive(Debug, Clone, Default)]
pub struct SignRequest {
    /// HTTP method.
    pub method: String,
    /// Full URL.
    pub url: String,
    /// Headers so far.
    pub headers: Vec<(String, String)>,
    /// Body bytes.
    pub body: Vec<u8>,
    /// Scheme configuration from the request's auth settings.
    pub config: Value,
}

/// An auth scheme implemented by a plugin.
pub struct PluginAuth {
    plugin: Arc<LoadedPlugin>,
}

impl PluginAuth {
    /// Wrap a loaded auth plugin.
    pub fn new(plugin: Arc<LoadedPlugin>) -> Result<Self, PluginError> {
        if plugin.kind != Kind::Auth {
            return Err(wrong(&plugin, "auth"));
        }
        Ok(Self { plugin })
    }

    /// Scheme id (the plugin id).
    pub fn id(&self) -> &str {
        self.plugin.id()
    }

    /// Ask the plugin for the headers to add to `req`.
    pub fn sign(&self, req: &SignRequest) -> Result<Vec<(String, String)>, PluginError> {
        let Prepared::Auth(pre) = &self.plugin.prepared else {
            return Err(wrong(&self.plugin, "auth"));
        };
        let mut inst = instantiate_auth(
            pre,
            self.plugin.id(),
            &self.plugin.caps,
            self.plugin.limits,
            self.plugin.secrets.clone(),
        )?;
        let payload = json!({
            "method": req.method,
            "url": req.url,
            "headers": req.headers,
            "body_base64": base64::engine::general_purpose::STANDARD.encode(&req.body),
            "config": req.config,
        })
        .to_string();
        let r = inst.call(|b, s| b.rigel_plugin_auth_scheme().call_sign(s, &payload))?;
        guest(self.plugin.id(), r)
    }
}

// ------------------------------------------------------------------ script

/// Script functions implemented by a plugin, exposed as `pm.plugins.<id>.<fn>`.
pub struct PluginScript {
    plugin: Arc<LoadedPlugin>,
    functions: Vec<String>,
}

impl PluginScript {
    /// Wrap a loaded script plugin (lists its functions once).
    pub fn new(plugin: Arc<LoadedPlugin>) -> Result<Self, PluginError> {
        let mut inst = open_script(&plugin)?;
        let functions = inst.call(|b, s| b.rigel_plugin_script_library().call_functions(s))?;
        Ok(Self { plugin, functions })
    }

    /// Plugin id (the `<id>` in `pm.plugins.<id>`).
    pub fn id(&self) -> &str {
        self.plugin.id()
    }

    /// Function names.
    pub fn functions(&self) -> &[String] {
        &self.functions
    }

    /// Call `name` with a JSON argument; returns JSON.
    pub fn call(&self, name: &str, args: &Value) -> Result<Value, PluginError> {
        if !self.functions.iter().any(|f| f == name) {
            return Err(PluginError::Guest {
                id: self.id().into(),
                message: format!("no function `{name}`"),
            });
        }
        let mut inst = open_script(&self.plugin)?;
        let args = args.to_string();
        let r = inst.call(|b, s| b.rigel_plugin_script_library().call_call(s, name, &args))?;
        let text = guest(self.id(), r)?;
        serde_json::from_str(&text).map_err(|e| PluginError::Guest {
            id: self.id().into(),
            message: format!("returned bad JSON: {e}"),
        })
    }
}

fn open_script(
    plugin: &LoadedPlugin,
) -> Result<Instance<crate::runtime::ScriptBindings>, PluginError> {
    let Prepared::Script(pre) = &plugin.prepared else {
        return Err(wrong(plugin, "script"));
    };
    instantiate_script(
        pre,
        plugin.id(),
        &plugin.caps,
        plugin.limits,
        plugin.secrets.clone(),
    )
}

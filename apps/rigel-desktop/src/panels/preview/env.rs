//! The send environment of a tab, shared by Send and Preview so both see
//! the same variables, collection chain, trust, secrets and seed.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, OnceLock};

use gpui::Context;

use crate::app::AppView;
use crate::exec::{self, Env};
use crate::model::base_dir_for;

/// Seeds of dynamic variables, per tab: Preview shows the values the next
/// Send of that tab will produce; each Send moves the tab to a new seed.
pub mod seeds {
    use super::*;

    fn map() -> &'static Mutex<HashMap<u64, u64>> {
        static M: OnceLock<Mutex<HashMap<u64, u64>>> = OnceLock::new();
        M.get_or_init(Default::default)
    }

    fn fresh() -> u64 {
        use std::hash::{BuildHasher, Hasher};
        let mut h = std::collections::hash_map::RandomState::new().build_hasher();
        h.write_u128(
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |d| d.as_nanos()),
        );
        // Seeds stay below 2^53 so scripts can hold them as numbers.
        h.finish() & ((1u64 << 53) - 1)
    }

    /// The seed the next send of `tab` uses.
    pub fn next(tab: u64) -> u64 {
        *map()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .entry(tab)
            .or_insert_with(fresh)
    }

    /// A send of `tab` started: later previews show the following send.
    pub fn rotate(tab: u64) {
        map()
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(tab, fresh());
    }
}

/// Builds the [`Env`] of a send on the worker thread (file reads stay off
/// the UI thread), plus the policy guard to check afterwards.
pub(crate) struct SendEnv {
    /// Builds the environment (reads the collection skeleton).
    pub make: Box<dyn FnOnce() -> Env + Send + 'static>,
    /// The policy guard of a real send (never for a preview).
    pub policy: Option<Arc<rigel_policy::PolicyGuard>>,
}

impl AppView {
    /// Network-log key of tab `ix`: its request file, or the scratch tab.
    pub(crate) fn request_key(&self, ix: usize) -> Option<String> {
        let t = self.tabs.get(ix)?;
        Some(match (&t.src, self.root()) {
            (Some(src), Some(root)) => format!("{}#{src}", root.display()),
            _ => format!("scratch:{}", t.id),
        })
    }

    /// The environment a send (or, with `preview`, a preview) of tab `ix`
    /// runs in. A preview has no policy guard (it sends nothing and must not
    /// use up a pending approval). `Err` when the policy cannot be loaded.
    pub(crate) fn send_env(
        &mut self,
        ix: usize,
        preview: bool,
        cx: &mut Context<Self>,
    ) -> Result<SendEnv, String> {
        let capture = self.tools.inbox.read(cx).service();
        let scopes = self.scopes();
        // No collection: an empty private dir, never the process cwd.
        let root = base_dir_for(self.root(), &self.cache_dir);
        let client = self.client.clone();
        let allow_outside_files = self.settings.allow_outside_files;
        let tokens = self.tokens.clone();
        let trust = self
            .ws
            .as_ref()
            .map_or(rigel_engine::Trust::Full, |w| w.trust.level());
        let (guard, secret_resolver, policy) = if preview {
            let resolver = (self.ws.is_some() && trust == rigel_engine::Trust::Full)
                .then(|| crate::panels::safety::secrets::resolver().ok())
                .flatten()
                .map(|r| r as Arc<dyn rigel_engine::SecretResolver>);
            (None, resolver, None)
        } else {
            // The policy must load before anything is sent: a broken one blocks the send.
            let safety = self.send_safety(cx)?;
            (safety.guard(), safety.resolver.clone(), safety.policy)
        };
        let environment = self
            .ws
            .as_ref()
            .and_then(|w| w.active_env.and_then(|i| w.envs.get(i)).cloned());
        let tab = self
            .tabs
            .get(ix)
            .ok_or_else(|| "no request tab".to_owned())?;
        let src = tab.src.clone();
        let seed = Some(seeds::next(tab.id));
        let netlog_key = self.request_key(ix);
        let make = Box::new(move || {
            if !root.exists() {
                let _ = std::fs::create_dir_all(&root);
            }
            let ctxinfo = exec::read_context(&root, src.as_deref());
            let mut vars = scopes;
            for v in ctxinfo.variables.iter().filter(|v| v.enabled) {
                vars.collection
                    .entry(v.key.clone())
                    .or_insert_with(|| v.value.clone());
            }
            Env {
                client,
                tokens,
                vars,
                base_dir: root,
                inherited_auth: ctxinfo.auth,
                allow_outside_files,
                collection: Some(ctxinfo.collection),
                path: src.unwrap_or_default(),
                run_scripts: true,
                trust,
                environment,
                guard,
                secret_resolver,
                capture,
                seed,
                netlog_key,
            }
        });
        Ok(SendEnv { make, policy })
    }
}

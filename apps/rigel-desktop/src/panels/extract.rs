//! No-code extraction on the desktop: applying values a request's `[[extract]]`
//! rules (or "Set as variable") produced to the app's variable scopes, and
//! starting the capture servers on demand.
//!
//! Values are kept in memory (the open environment, collection variables or
//! globals), never written to disk: a token extracted from a login must not
//! end up in a committed environment file by accident.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Context, Window};
use rigel_model::{Extract, ExtractScope, Request, Variable};
use rigel_script::VariableScopes;

use crate::app::AppView;

/// One variable to set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarSet {
    /// Scope to write.
    pub scope: ExtractScope,
    /// Variable name.
    pub name: String,
    /// New value.
    pub value: String,
}

/// The values `rules` produced, read from the scopes after the send.
pub fn sets_from(rules: &[Extract], after: &VariableScopes) -> Vec<VarSet> {
    rules
        .iter()
        .filter_map(|r| {
            let map = match r.scope {
                ExtractScope::Environment => &after.environment,
                ExtractScope::Collection => &after.collection,
                ExtractScope::Global => &after.globals,
            };
            map.get(&r.name).map(|v| VarSet {
                scope: r.scope,
                name: r.name.clone(),
                value: v.clone(),
            })
        })
        .collect()
}

/// What the request's scripts changed with `pm.environment.set`, `pm.globals.set` or
/// `pm.collectionVariables.set`: every environment or global value that differs from
/// `before` (the scopes the send started with), and collection values the app already
/// had. Collection keys new to `after` are skipped (the send adds the collection file's own
/// variables there), and so are secret references (`after` holds their resolved value).
pub fn script_sets(before: &VariableScopes, after: &VariableScopes) -> Vec<VarSet> {
    let mut out = Vec::new();
    let mut diff = |scope: ExtractScope,
                    b: &rigel_script::VarMap,
                    a: &rigel_script::VarMap,
                    only_known: bool| {
        for (k, v) in a {
            let old = b.get(k);
            if old == Some(v) || (only_known && old.is_none()) {
                continue;
            }
            if old.is_some_and(|o| rigel_model::is_reference(o)) {
                continue;
            }
            out.push(VarSet {
                scope,
                name: k.clone(),
                value: v.clone(),
            });
        }
    };
    diff(
        ExtractScope::Environment,
        &before.environment,
        &after.environment,
        false,
    );
    diff(ExtractScope::Global, &before.globals, &after.globals, false);
    diff(
        ExtractScope::Collection,
        &before.collection,
        &after.collection,
        true,
    );
    out
}

/// Set `name` in `list`, adding it when missing.
pub fn upsert(list: &mut Vec<Variable>, name: &str, value: &str) {
    if let Some(v) = list.iter_mut().find(|v| v.key == name) {
        v.value = value.to_owned();
        v.enabled = true;
        return;
    }
    list.push(Variable {
        key: name.to_owned(),
        value: value.to_owned(),
        enabled: true,
        ..Default::default()
    });
}

/// Write `sets` into the three scopes. Environment values need an environment
/// (`env`); returns how many were skipped for lack of one.
pub fn apply(
    sets: &[VarSet],
    globals: &mut Vec<Variable>,
    collection: &mut Vec<Variable>,
    mut env: Option<&mut Vec<Variable>>,
) -> usize {
    let mut skipped = 0;
    for s in sets {
        match s.scope {
            ExtractScope::Global => upsert(globals, &s.name, &s.value),
            ExtractScope::Collection => upsert(collection, &s.name, &s.value),
            ExtractScope::Environment => match env.as_deref_mut() {
                Some(e) => upsert(e, &s.name, &s.value),
                None => skipped += 1,
            },
        }
    }
    skipped
}

/// Add `rule`, replacing a rule that sets the same variable.
pub fn upsert_rule(rules: &mut Vec<Extract>, rule: Extract) {
    match rules.iter_mut().find(|r| r.name == rule.name) {
        Some(r) => *r = rule,
        None => rules.push(rule),
    }
}

/// Whether a request's scripts use the capture channels.
pub fn wants_capture(req: &Request) -> bool {
    let uses = |s: &Option<rigel_model::Script>| {
        s.as_ref().is_some_and(|s| {
            ["pm.mail", "pm.webhook", "pm.sms"]
                .iter()
                .any(|k| s.code.contains(k))
        })
    };
    uses(&req.scripts.pre_request) || uses(&req.scripts.tests)
}

/// Start the capture servers on the first send that needs them (session
/// setting, on by default; toggled in the Scripts helpers).
static AUTO_CAPTURE: AtomicBool = AtomicBool::new(true);
/// Set while a send is being replayed after starting capture, so a start that
/// failed (port busy) does not loop.
static CAPTURE_TRIED: AtomicBool = AtomicBool::new(false);

/// Whether sends start the capture servers on demand.
pub fn auto_capture() -> bool {
    AUTO_CAPTURE.load(Ordering::Relaxed)
}

/// Turn on-demand capture start on or off.
pub fn set_auto_capture(on: bool) {
    AUTO_CAPTURE.store(on, Ordering::Relaxed);
}

impl AppView {
    /// Apply extracted or hand-set variables; returns a toast text.
    pub fn apply_var_sets(&mut self, sets: &[VarSet], cx: &mut Context<Self>) -> String {
        if sets.is_empty() {
            return String::new();
        }
        let skipped = {
            let Some(ws) = &mut self.ws else {
                return "Open a collection first".into();
            };
            let active = ws.active_env;
            let env = active
                .and_then(|i| ws.envs.get_mut(i))
                .map(|e| &mut e.variables);
            apply(sets, &mut self.env_panel.globals, &mut ws.vars, env)
        };
        cx.notify();
        let done = sets.len() - skipped;
        if skipped > 0 {
            format!("Select an environment to set {skipped} variable(s)")
        } else if done == 1 {
            format!("Set {}", sets[0].name)
        } else {
            format!("Set {done} variables")
        }
    }

    /// "Set as variable" applied in tab `tab_id`'s response: set it now and,
    /// when asked, keep the rule on that tab's request.
    pub fn on_set_variable(
        &mut self,
        tab_id: u64,
        ev: &crate::panels::response::setvar::SetVarEvent,
        cx: &mut Context<Self>,
    ) {
        let note = self.apply_var_sets(
            &[VarSet {
                scope: ev.scope,
                name: ev.name.clone(),
                value: ev.value.clone(),
            }],
            cx,
        );
        let mut note = note;
        if let Some(rule) = &ev.rule
            && let Some(live) = self
                .tabs
                .iter()
                .find(|t| t.id == tab_id)
                .and_then(|t| t.live.as_ref())
        {
            let rule = rule.clone();
            live.draft.update(cx, |d, cx| {
                upsert_rule(&mut d.request.extract, rule);
                d.dirty = true;
                cx.emit(crate::model::DraftEvent::Edited);
                cx.notify();
            });
            note.push_str(&crate::ui::plat(
                " and saved a rule on the request (save it with Cmd+S)",
            ));
        }
        self.toast(note, cx);
    }

    /// Before a send: when the request's scripts use `pm.mail`, `pm.webhook`
    /// or `pm.sms` and capture is off, start it and send again once it is up.
    /// True when the send was deferred.
    pub fn defer_send_for_capture(
        &mut self,
        req: &Request,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> bool {
        if !auto_capture() || !wants_capture(req) || self.tools.inbox.read(cx).running() {
            CAPTURE_TRIED.store(false, Ordering::Relaxed);
            return false;
        }
        if CAPTURE_TRIED.swap(false, Ordering::Relaxed) {
            return false;
        }
        CAPTURE_TRIED.store(true, Ordering::Relaxed);
        self.tools.inbox.update(cx, |i, cx| i.start(cx));
        self.toast("Starting capture servers for this request", cx);
        cx.spawn_in(window, async move |this, cx| {
            for _ in 0..50 {
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
                let up = this
                    .update(cx, |t, cx| t.tools.inbox.read(cx).running())
                    .unwrap_or(true);
                if up {
                    break;
                }
            }
            this.update_in(cx, |this, window, cx| this.send(window, cx))
                .ok();
        })
        .detach();
        true
    }
}

#[cfg(test)]
mod tests {

    #[test]
    fn script_sets_carry_what_scripts_changed() {
        let mut before = VariableScopes::default();
        before
            .environment
            .insert("base_url".into(), "http://x".into());
        before
            .environment
            .insert("vault".into(), "vault://kv/app#token".into());
        before.collection.insert("page".into(), "1".into());
        let mut after = before.clone();
        after.environment.insert("item_id".into(), "42".into());
        after.environment.insert("vault".into(), "s3cr3t".into());
        after.globals.insert("g".into(), "1".into());
        after.collection.insert("page".into(), "2".into());
        after.collection.insert("from_file".into(), "v".into());
        let got: Vec<(ExtractScope, String, String)> = script_sets(&before, &after)
            .into_iter()
            .map(|s| (s.scope, s.name, s.value))
            .collect();
        assert_eq!(
            got,
            vec![
                (ExtractScope::Environment, "item_id".into(), "42".into()),
                (ExtractScope::Global, "g".into(), "1".into()),
                (ExtractScope::Collection, "page".into(), "2".into()),
            ]
        );
    }

    use super::*;
    use rigel_model::{ExtractFrom, Script, ScriptLang};

    fn var(k: &str, v: &str) -> Variable {
        Variable {
            key: k.into(),
            value: v.into(),
            enabled: true,
            ..Default::default()
        }
    }

    #[test]
    fn sets_come_from_the_scopes_the_rules_name() {
        let rules = vec![
            Extract {
                name: "token".into(),
                from: ExtractFrom::Json,
                path: "t".into(),
                scope: ExtractScope::Environment,
            },
            Extract {
                name: "rid".into(),
                from: ExtractFrom::Header,
                path: "x".into(),
                scope: ExtractScope::Global,
            },
            Extract {
                name: "none".into(),
                from: ExtractFrom::Status,
                path: String::new(),
                scope: ExtractScope::Collection,
            },
        ];
        let mut after = VariableScopes::default();
        after.environment.insert("token".into(), "T".into());
        after.globals.insert("rid".into(), "R".into());
        let sets = sets_from(&rules, &after);
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0].value, "T");
        assert_eq!(sets[1].scope, ExtractScope::Global);
    }

    #[test]
    fn apply_updates_adds_and_reports_missing_environment() {
        let sets = vec![
            VarSet {
                scope: ExtractScope::Environment,
                name: "token".into(),
                value: "new".into(),
            },
            VarSet {
                scope: ExtractScope::Collection,
                name: "c".into(),
                value: "1".into(),
            },
            VarSet {
                scope: ExtractScope::Global,
                name: "g".into(),
                value: "2".into(),
            },
        ];
        let (mut g, mut c, mut e) = (vec![], vec![], vec![var("token", "old")]);
        assert_eq!(apply(&sets, &mut g, &mut c, Some(&mut e)), 0);
        assert_eq!(e[0].value, "new");
        assert_eq!(c[0].key, "c");
        assert_eq!(g[0].value, "2");
        let (mut g, mut c) = (vec![], vec![]);
        assert_eq!(apply(&sets, &mut g, &mut c, None), 1);
    }

    #[test]
    fn a_rule_for_the_same_name_is_replaced() {
        let mk = |p: &str| Extract {
            name: "t".into(),
            from: ExtractFrom::Json,
            path: p.into(),
            scope: ExtractScope::Environment,
        };
        let mut rules = vec![mk("a")];
        upsert_rule(&mut rules, mk("b"));
        assert_eq!(rules.len(), 1);
        assert_eq!(rules[0].path, "b");
        upsert_rule(
            &mut rules,
            Extract {
                name: "u".into(),
                ..mk("c")
            },
        );
        assert_eq!(rules.len(), 2);
    }

    #[test]
    fn capture_is_wanted_by_pm_mail_webhook_sms() {
        let mut r = Request::new("x", "GET", "u");
        assert!(!wants_capture(&r));
        r.scripts.tests = Some(Script {
            lang: ScriptLang::Js,
            code: "const m = await pm.mail.wait({});".into(),
        });
        assert!(wants_capture(&r));
    }
}

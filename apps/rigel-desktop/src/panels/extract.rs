//! No-code extraction on the desktop: applying values a request's `[[extract]]`
//! rules (or "Set as variable") produced to the app's variable scopes, and
//! starting the capture servers on demand.
//!
//! Values are run values (ADR 0030): kept in memory for the session, above the
//! environment, never written to disk. A token extracted from a login must not end up
//! in a committed environment file by accident.

use std::sync::atomic::{AtomicBool, Ordering};

use gpui::{Context, Window};
use rigel_model::{Extract, Request, Variable};
use rigel_script::VariableScopes;

use crate::app::AppView;
use crate::panels::env::scope::RunFrom;

/// One variable to set.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VarSet {
    /// Variable name.
    pub name: String,
    /// New value.
    pub value: String,
}

/// The values `rules` produced, read from the scopes after the send (the engine writes
/// them to the environment scope of the run).
pub fn sets_from(rules: &[Extract], after: &VariableScopes) -> Vec<VarSet> {
    rules
        .iter()
        .filter_map(|r| {
            after.environment.get(&r.name).map(|v| VarSet {
                name: r.name.clone(),
                value: v.clone(),
            })
        })
        .collect()
}

/// What the request's scripts changed with `pm.environment.set`, `pm.globals.set`,
/// `pm.collectionVariables.set` or `pm.variables.set` (all run values since ADR 0030):
/// every run or environment value that differs from `before` (the scopes the send started
/// with). Secret references are skipped (`after` holds their resolved value).
pub fn script_sets(before: &VariableScopes, after: &VariableScopes) -> Vec<VarSet> {
    let mut out = Vec::new();
    let mut diff = |b: &rigel_script::VarMap, a: &rigel_script::VarMap| {
        for (k, v) in a {
            let old = b.get(k);
            if old == Some(v) {
                continue;
            }
            if old.is_some_and(|o| rigel_model::is_reference(o)) {
                continue;
            }
            out.push(VarSet {
                name: k.clone(),
                value: v.clone(),
            });
        }
    };
    diff(&before.local, &after.local);
    diff(&before.environment, &after.environment);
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

/// Write `sets` into the run values (ADR 0030).
pub fn apply(sets: &[VarSet], run: &mut Vec<Variable>) {
    for s in sets {
        upsert(run, &s.name, &s.value);
    }
}

/// The toast after values were passed on: "order_id is ready for the next steps".
pub fn sets_note(sets: &[VarSet]) -> String {
    match sets {
        [] => String::new(),
        [one] => format!("{} is ready for the next steps", one.name),
        many => format!("{} values are ready for the next steps", many.len()),
    }
}

/// Add `rule`, replacing a rule that sets the same variable.
pub fn upsert_rule(rules: &mut Vec<Extract>, rule: Extract) {
    match rules.iter_mut().find(|r| r.name == rule.name) {
        Some(r) => *r = rule,
        None => rules.push(rule),
    }
}

/// Whether a request's scripts use the capture channels (`rigel.mail` / `pm.mail`, ...).
pub fn wants_capture(req: &Request) -> bool {
    let uses = |s: &Option<rigel_model::Script>| {
        s.as_ref().is_some_and(|s| {
            // `rigel` and its Postman alias `pm` are the same object.
            ["rigel.", "pm."].iter().any(|api| {
                ["mail", "webhook", "sms"]
                    .iter()
                    .any(|k| s.code.contains(&format!("{api}{k}")))
            })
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
    /// Apply extracted or hand-set variables (values "from earlier steps"), remembering
    /// `from` as where each came from; returns a toast text.
    pub fn apply_var_sets(
        &mut self,
        sets: &[VarSet],
        from: RunFrom,
        cx: &mut Context<Self>,
    ) -> String {
        if sets.is_empty() {
            return String::new();
        }
        let Some(ws) = &mut self.ws else {
            return "Open a project first".into();
        };
        apply(sets, &mut ws.run);
        for s in sets {
            self.env_panel.run_from.insert(s.name.clone(), from.clone());
        }
        cx.notify();
        sets_note(sets)
    }

    /// "Set as variable" applied in tab `tab_id`'s response: set it now and,
    /// when asked, keep the rule on that tab's request.
    pub fn on_set_variable(
        &mut self,
        tab_id: u64,
        ev: &crate::panels::response::setvar::SetVarEvent,
        cx: &mut Context<Self>,
    ) {
        // The user picked a value from this request's response: it came from that step.
        let request = self
            .tabs
            .iter()
            .find(|t| t.id == tab_id)
            .and_then(|t| t.live.as_ref())
            .map(|l| l.draft.read(cx).request.name.clone())
            .unwrap_or_default();
        let note = self.apply_var_sets(
            &[VarSet {
                name: ev.name.clone(),
                value: ev.value.clone(),
            }],
            RunFrom::Step {
                step: None,
                request,
            },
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
        let mut after = before.clone();
        after.local.insert("token".into(), "T".into());
        after.environment.insert("item_id".into(), "42".into());
        after.environment.insert("vault".into(), "s3cr3t".into());
        let got: Vec<(String, String)> = script_sets(&before, &after)
            .into_iter()
            .map(|s| (s.name, s.value))
            .collect();
        assert_eq!(
            got,
            vec![
                ("token".into(), "T".into()),
                ("item_id".into(), "42".into()),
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
    fn sets_come_from_the_run_scopes() {
        let rules = vec![
            Extract {
                name: "token".into(),
                from: ExtractFrom::Json,
                path: "t".into(),
            },
            Extract {
                name: "rid".into(),
                from: ExtractFrom::Header,
                path: "x".into(),
            },
            Extract {
                name: "none".into(),
                from: ExtractFrom::Status,
                path: String::new(),
            },
        ];
        let mut after = VariableScopes::default();
        after.environment.insert("token".into(), "T".into());
        after.environment.insert("rid".into(), "R".into());
        let sets = sets_from(&rules, &after);
        assert_eq!(sets.len(), 2);
        assert_eq!(sets[0].value, "T");
        assert_eq!(sets[1].name, "rid");
    }

    #[test]
    fn apply_writes_run_values() {
        let sets = vec![
            VarSet {
                name: "token".into(),
                value: "new".into(),
            },
            VarSet {
                name: "c".into(),
                value: "1".into(),
            },
            VarSet {
                name: "g".into(),
                value: "2".into(),
            },
        ];
        let mut run = vec![var("token", "old")];
        apply(&sets, &mut run);
        let got: Vec<(&str, &str)> = run
            .iter()
            .map(|v| (v.key.as_str(), v.value.as_str()))
            .collect();
        assert_eq!(got, [("token", "new"), ("c", "1"), ("g", "2")]);
        assert_eq!(sets_note(&sets[..1]), "token is ready for the next steps");
        assert_eq!(sets_note(&sets), "3 values are ready for the next steps");
        assert_eq!(sets_note(&[]), "");
    }

    #[test]
    fn a_rule_for_the_same_name_is_replaced() {
        let mk = |p: &str| Extract {
            name: "t".into(),
            from: ExtractFrom::Json,
            path: p.into(),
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
        r.scripts.tests = Some(Script {
            lang: ScriptLang::Js,
            code: "const m = await rigel.webhook.wait({});".into(),
        });
        assert!(wants_capture(&r));
    }
}

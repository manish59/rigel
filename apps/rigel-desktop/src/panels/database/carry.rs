//! Carry database connections from one collection to another (scratch requests saved into
//! a collection): the `databases/<name>.toml` files the items use, the environment values
//! their `{{variables}}` read, and the keychain entries of their `*_var` secrets.
//! Blocking; nothing already in the target is overwritten.

use std::path::Path;

use rigel_db::ConnectionConfig;
use rigel_model::{Environment, Request, RequestKind, Variable};
use rigel_secrets::{SecretKey, SecretStore};

use super::model;

/// What [`carry_connections`] did.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Carried {
    /// Connections written into the target.
    pub copied: Vec<String>,
    /// `(old, new)`: a different connection already had the name.
    pub renamed: Vec<(String, String)>,
    /// Things left as they were (a value already set differently in the target, a file
    /// that could not be read).
    pub warnings: Vec<String>,
}

/// Generated variable names of a connection follow its name; a renamed copy gets its own.
fn rename_var(var: &str, old: &str, new: &str) -> String {
    let (s_old, s_new) = (
        model::secret_var_name(old, ""),
        model::secret_var_name(new, ""),
    );
    if let Some(rest) = var.strip_prefix(&s_old) {
        return format!("{s_new}{rest}");
    }
    let (e_old, e_new) = (
        format!("{}_db_", model::slug(old)),
        format!("{}_db_", model::slug(new)),
    );
    match var.strip_prefix(&e_old) {
        Some(rest) => format!("{e_new}{rest}"),
        None => var.to_owned(),
    }
}

/// `cfg` for the connection named `new` (was `old`): generated variable names follow.
/// Returns the config and the `(old var, new var)` pairs (secrets and `{{variables}}`).
pub(crate) fn renamed(
    cfg: &ConnectionConfig,
    old: &str,
    new: &str,
) -> (ConnectionConfig, Vec<(String, String)>) {
    let mut c = cfg.clone();
    let mut pairs = Vec::new();
    for v in [&mut c.user_var, &mut c.password_var, &mut c.url_var]
        .into_iter()
        .flatten()
    {
        let n = rename_var(v, old, new);
        pairs.push((v.clone(), n.clone()));
        *v = n;
    }
    let vars = model::config_vars(cfg);
    let swap = |s: &mut String| {
        for v in &vars {
            let n = rename_var(v, old, new);
            if n != *v {
                *s = s.replace(&format!("{{{{{v}}}}}"), &format!("{{{{{n}}}}}"));
            }
        }
    };
    for s in [&mut c.host, &mut c.database, &mut c.user]
        .into_iter()
        .flatten()
    {
        swap(s);
    }
    if let Some(rigel_db::config::PortValue::Text(t)) = &mut c.port {
        swap(t);
    }
    for v in c.options.values_mut() {
        swap(v);
    }
    for v in vars {
        let n = rename_var(&v, old, new);
        pairs.push((v, n));
    }
    (c, pairs)
}

fn load_envs(root: &Path) -> Vec<Environment> {
    let Ok(rd) = std::fs::read_dir(crate::project_ui::env_dir(root).unwrap_or_default()) else {
        return Vec::new();
    };
    rd.filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "toml"))
        .filter_map(|p| rigel_model::fs::load_environment(&p).ok())
        .collect()
}

/// Copy the connections `reqs` use from `from` into `to`, rewriting an item's connection
/// when the copy had to take another name. Keychain entries move from `from`'s scope to
/// `to`'s in `store`, per environment and collection-wide.
pub fn carry_connections(
    from: &Path,
    to: &Path,
    reqs: &mut [Request],
    store: &dyn SecretStore,
) -> Carried {
    let mut out = Carried::default();
    let mut names: Vec<String> = reqs
        .iter()
        .filter(|r| r.kind == RequestKind::Db)
        .filter_map(|r| r.db.as_ref().map(|d| d.connection.clone()))
        .filter(|n| !n.is_empty())
        .collect();
    names.sort();
    names.dedup();
    // Each collection's project scope (ADR 0030).
    let from_scope = crate::panels::env::secrets::scope_id(from);
    let to_scope = crate::panels::env::secrets::scope_id(to);
    let src_envs = load_envs(from);
    let mut dst_envs = load_envs(to);
    let mut envs_changed: Vec<String> = Vec::new();
    for name in names {
        if !rigel_db::config::connection_path(&crate::project_ui::conns(from), &name).exists() {
            continue; // Not in the source: the target may have it, or the item says so.
        }
        let cfg = match rigel_db::load_connection(&crate::project_ui::conns(from), &name) {
            Ok(c) => c,
            Err(e) => {
                out.warnings.push(format!("{name}: {e}"));
                continue;
            }
        };
        // The first free name, or one already holding the same connection.
        let mut n = 1;
        let (target, tcfg, pairs, write) = loop {
            let cand = if n == 1 {
                name.clone()
            } else {
                format!("{name}-{n}")
            };
            let (c, pairs) = renamed(&cfg, &name, &cand);
            match rigel_db::load_connection(&crate::project_ui::conns(to), &cand) {
                Err(_)
                    if !rigel_db::config::connection_path(&crate::project_ui::conns(to), &cand)
                        .exists() =>
                {
                    break (cand, c, pairs, true);
                }
                Ok(existing) if existing == c => break (cand, c, pairs, false),
                _ => n += 1,
            }
        };
        if write {
            if let Err(e) = rigel_db::save_connection(&crate::project_ui::conns(to), &target, &tcfg)
            {
                out.warnings.push(format!("{name}: {e}"));
                continue;
            }
            out.copied.push(target.clone());
        }
        if target != name {
            out.renamed.push((name.clone(), target.clone()));
            for r in reqs.iter_mut() {
                if let Some(d) = r.db.as_mut().filter(|d| d.connection == name) {
                    d.connection = target.clone();
                }
            }
        }
        // Keychain entries, collection-wide and per environment.
        let envs: Vec<Option<&str>> = std::iter::once(None)
            .chain(src_envs.iter().map(|e| Some(e.name.as_str())))
            .collect();
        for (old, new) in &pairs {
            for env in &envs {
                let Ok(Some(v)) = store.get(&SecretKey::new(&from_scope, *env, old)) else {
                    continue;
                };
                let key = SecretKey::new(&to_scope, *env, new);
                match store.get(&key) {
                    Ok(None) => {
                        if let Err(e) = store.set(&key, &v) {
                            out.warnings
                                .push(format!("{new}: cannot store the secret: {e}"));
                        }
                    }
                    Ok(Some(cur)) if cur == v => {}
                    _ => out.warnings.push(format!(
                        "{new}{}: kept the value already stored for {}",
                        env.map(|e| format!(" ({e})")).unwrap_or_default(),
                        to.display()
                    )),
                }
            }
        }
        // Environment values of `{{variables}}` (and secret variable declarations).
        for src in &src_envs {
            for (old, new) in &pairs {
                let Some(var) = src.variables.iter().find(|v| v.key == *old) else {
                    continue;
                };
                let dst = match dst_envs.iter_mut().position(|e| e.name == src.name) {
                    Some(i) => &mut dst_envs[i],
                    None => {
                        dst_envs.push(Environment {
                            name: src.name.clone(),
                            color: src.color.clone(),
                            variables: Vec::new(),
                            hosts: Default::default(),
                        });
                        let last = dst_envs.len() - 1;
                        &mut dst_envs[last]
                    }
                };
                match dst.variables.iter().find(|v| v.key == *new) {
                    None => {
                        dst.variables.push(Variable {
                            key: new.clone(),
                            ..var.clone()
                        });
                        if !envs_changed.contains(&dst.name) {
                            envs_changed.push(dst.name.clone());
                        }
                    }
                    Some(cur) if cur.value == var.value => {}
                    Some(_) => out.warnings.push(format!(
                        "{new} ({}): kept the value already set there",
                        src.name
                    )),
                }
            }
        }
    }
    for name in envs_changed {
        if let Some(env) = dst_envs.iter().find(|e| e.name == name)
            && let Err(e) = rigel_model::fs::save_environment(to, env)
        {
            out.warnings.push(format!("environment {name}: {e}"));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_model::DbSpec;
    use rigel_secrets::MemoryStore;

    fn item(conn: &str) -> Request {
        let mut r = Request::new("q", "GET", "");
        r.kind = RequestKind::Db;
        r.db = Some(DbSpec {
            connection: conn.into(),
            sql: "SELECT 1".into(),
            params: Vec::new(),
        });
        r
    }

    fn pg(host: &str) -> ConnectionConfig {
        ConnectionConfig::from_toml(&format!(
            "kind = \"postgres\"\nhost = \"{host}\"\nuser_var = \"DB_POSTGRES_USER\"\n\
             password_var = \"DB_POSTGRES_PASSWORD\"\n"
        ))
        .unwrap()
    }

    fn scope(p: &Path) -> String {
        crate::panels::env::secrets::scope_id(p)
    }

    #[test]
    fn copies_files_secrets_and_env_values_and_renames_on_collision() {
        let (a, b) = (
            crate::test_project::project(),
            crate::test_project::project(),
        );
        let (from, to) = (a.path(), b.path());
        let store = MemoryStore::new();
        // Source: postgres (secrets collection-wide and for dev), mysql (identical in the
        // target), lite (per-env host variable).
        rigel_db::save_connection(&crate::project_ui::conns(from), "postgres", &pg("db.local"))
            .unwrap();
        rigel_db::save_connection(
            &crate::project_ui::conns(from),
            "mysql",
            &ConnectionConfig::new("mysql"),
        )
        .unwrap();
        let mut lite = ConnectionConfig::new("postgres");
        lite.host = Some("{{lite_db_host}}".into());
        rigel_db::save_connection(&crate::project_ui::conns(from), "lite", &lite).unwrap();
        let (sf, st) = (scope(from), scope(to));
        for (env, n, v) in [
            (None, "DB_POSTGRES_USER", "ada"),
            (None, "DB_POSTGRES_PASSWORD", "pw"),
            (Some("dev"), "DB_POSTGRES_PASSWORD", "devpw"),
        ] {
            store.set(&SecretKey::new(&sf, env, n), v).unwrap();
        }
        rigel_model::fs::save_environment(
            from,
            &Environment {
                name: "dev".into(),
                color: None,
                variables: vec![Variable {
                    key: "lite_db_host".into(),
                    value: "127.0.0.1".into(),
                    ..Variable::default()
                }],
                hosts: Default::default(),
            },
        )
        .unwrap();
        // Target: a different postgres, the same mysql.
        rigel_db::save_connection(&crate::project_ui::conns(to), "postgres", &pg("db.other"))
            .unwrap();
        rigel_db::save_connection(
            &crate::project_ui::conns(to),
            "mysql",
            &ConnectionConfig::new("mysql"),
        )
        .unwrap();
        store
            .set(&SecretKey::new(&st, None, "DB_POSTGRES_PASSWORD"), "theirs")
            .unwrap();

        let mut reqs = vec![item("postgres"), item("mysql"), item("lite"), item("gone")];
        let c = carry_connections(from, to, &mut reqs, &store);
        assert_eq!(c.copied, ["lite", "postgres-2"]);
        assert_eq!(c.renamed, [("postgres".into(), "postgres-2".into())]);
        assert!(c.warnings.is_empty(), "{:?}", c.warnings);
        let conns: Vec<_> = reqs
            .iter()
            .map(|r| r.db.as_ref().unwrap().connection.as_str())
            .collect();
        assert_eq!(conns, ["postgres-2", "mysql", "lite", "gone"]);
        // The renamed copy has its own secret names; the target's own postgres is untouched.
        let p2 = rigel_db::load_connection(&crate::project_ui::conns(to), "postgres-2").unwrap();
        assert_eq!(p2.host.as_deref(), Some("db.local"));
        assert_eq!(p2.user_var.as_deref(), Some("DB_POSTGRES_2_USER"));
        assert_eq!(p2.password_var.as_deref(), Some("DB_POSTGRES_2_PASSWORD"));
        assert_eq!(
            rigel_db::load_connection(&crate::project_ui::conns(to), "postgres").unwrap(),
            pg("db.other")
        );
        let get = |env, n| store.get(&SecretKey::new(&st, env, n)).unwrap();
        assert_eq!(get(None, "DB_POSTGRES_2_USER").as_deref(), Some("ada"));
        assert_eq!(get(None, "DB_POSTGRES_2_PASSWORD").as_deref(), Some("pw"));
        assert_eq!(
            get(Some("dev"), "DB_POSTGRES_2_PASSWORD").as_deref(),
            Some("devpw")
        );
        assert_eq!(get(None, "DB_POSTGRES_PASSWORD").as_deref(), Some("theirs"));
        // The per-environment value came along (the dev environment is created).
        let dev = rigel_model::fs::load_environment(&to.join("environments/dev.toml")).unwrap();
        assert!(
            dev.variables
                .iter()
                .any(|v| v.key == "lite_db_host" && v.value == "127.0.0.1")
        );
        // Again: everything is already there, nothing changes.
        let mut again = vec![item("postgres"), item("lite")];
        let c = carry_connections(from, to, &mut again, &store);
        assert!(c.copied.is_empty(), "{c:?}");
        assert_eq!(c.renamed, [("postgres".into(), "postgres-2".into())]);
    }

    #[test]
    fn a_value_set_differently_in_the_target_is_kept_and_reported() {
        let (a, b) = (
            crate::test_project::project(),
            crate::test_project::project(),
        );
        let store = MemoryStore::new();
        rigel_db::save_connection(&crate::project_ui::conns(a.path()), "pg", &pg("h")).unwrap();
        store
            .set(
                &SecretKey::new(scope(a.path()), None, "DB_POSTGRES_USER"),
                "ada",
            )
            .unwrap();
        let st = scope(b.path());
        store
            .set(&SecretKey::new(&st, None, "DB_POSTGRES_USER"), "bob")
            .unwrap();
        let c = carry_connections(a.path(), b.path(), &mut [item("pg")], &store);
        assert_eq!(c.copied, ["pg"]);
        assert_eq!(c.warnings.len(), 1, "{:?}", c.warnings);
        assert_eq!(
            store
                .get(&SecretKey::new(&st, None, "DB_POSTGRES_USER"))
                .unwrap()
                .as_deref(),
            Some("bob")
        );
    }
}

//! `rigel run --var name=a,b`: run the collection once per value (a matrix).

use std::path::Path;

use anyhow::{Result, bail};
use rigel_engine::matrix;

use crate::{Outcome, RunArgs};

/// `-name-value` for report file names; empty without a matrix.
pub fn suffix(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| {
            let clean = |s: &str| {
                s.chars()
                    .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
                    .collect::<String>()
            };
            format!("-{}-{}", clean(k), clean(v))
        })
        .collect()
}

/// `name=value, other=value` for headings.
pub fn label(pairs: &[(String, String)]) -> String {
    pairs
        .iter()
        .map(|(k, v)| format!("{k}={v}"))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Run `dir` once per combination of `--var` values; results are grouped per combination.
pub async fn run(args: &RunArgs, dir: &Path, json: bool, multi: bool) -> Result<Outcome> {
    let collection = rigel_model::fs::load_collection(dir)?;
    let selected = crate::cmd_env::selected(dir, args.environment.as_deref());
    let env = match &selected {
        Some(sel) if !Path::new(sel).is_file() => collection.environment(sel).cloned(),
        Some(sel) => rigel_model::fs::load_environment(Path::new(sel)).ok(),
        None => None,
    };
    let axes = args
        .matrix_vars
        .iter()
        .map(|s| matrix::parse_axis(s, &collection, env.as_ref()))
        .collect::<Result<Vec<_>, _>>()
        .map_err(anyhow::Error::msg)?;
    let mut notices = matrix::validate(&axes, &collection, env.as_ref());
    for w in &notices {
        if !json {
            eprintln!("warning: {w}");
        }
    }
    let combos = matrix::expand(&axes);
    if combos.is_empty() {
        bail!("--var needs at least one value");
    }
    let mut groups = Vec::new();
    let mut ok = true;
    for combo in combos {
        let o = crate::run_collection_once(args, dir, json, multi, &combo).await?;
        ok &= o.ok;
        notices.extend(o.notices.iter().cloned());
        groups.push(serde_json::json!({
            "vars": combo.iter().cloned().collect::<std::collections::BTreeMap<_, _>>(),
            "ok": o.ok,
            "result": o.json,
        }));
    }
    if !json {
        eprintln!(
            "== matrix: {} combination(s), {} ==",
            groups.len(),
            if ok { "all passed" } else { "some failed" }
        );
    }
    Ok(Outcome {
        json: serde_json::json!({ "matrix": groups }),
        ok,
        notices,
    })
}

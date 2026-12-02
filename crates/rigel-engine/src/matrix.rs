//! Matrix runs: run a collection once per value (or combination of values) of choice variables.

use rigel_model::{Collection, Environment, Variable};

/// One variable and the values to run it with.
pub type Axis = (String, Vec<String>);

/// One combination: a value for every axis.
pub type Combo = Vec<(String, String)>;

/// Every combination of the axes (their cartesian product), first axis varying slowest.
/// No axes gives no combinations; an axis without values is skipped.
pub fn expand(axes: &[Axis]) -> Vec<Combo> {
    let axes: Vec<&Axis> = axes.iter().filter(|(_, v)| !v.is_empty()).collect();
    if axes.is_empty() {
        return vec![];
    }
    let mut out: Vec<Combo> = vec![vec![]];
    for (name, values) in axes {
        let mut next = Vec::with_capacity(out.len() * values.len());
        for base in &out {
            for v in values {
                let mut c = base.clone();
                c.push((name.clone(), v.clone()));
                next.push(c);
            }
        }
        out = next;
    }
    out
}

/// The matrix a collection and environment declare: every enabled `multi`
/// choice variable with two or more selected values (the environment wins).
pub fn axes_of(collection: &Collection, env: Option<&Environment>) -> Vec<Axis> {
    let mut seen: Vec<&str> = Vec::new();
    let mut out = Vec::new();
    let vars = env
        .iter()
        .flat_map(|e| e.variables.iter())
        .chain(collection.meta.variables.iter());
    for v in vars.filter(|v| v.enabled) {
        if seen.contains(&v.key.as_str()) {
            continue;
        }
        seen.push(&v.key);
        let picked = v.selected();
        if v.multi && !v.choices.is_empty() && picked.len() > 1 {
            out.push((v.key.clone(), picked));
        }
    }
    out
}

/// The declaration of `name` (environment first, then collection).
pub fn find_variable<'a>(
    collection: &'a Collection,
    env: Option<&'a Environment>,
    name: &str,
) -> Option<&'a Variable> {
    env.iter()
        .flat_map(|e| e.variables.iter())
        .chain(collection.meta.variables.iter())
        .find(|v| v.enabled && v.key == name)
}

/// Parse `NAME=a,b` (values) or `NAME` (the variable's selected values) into an axis.
pub fn parse_axis(
    spec: &str,
    collection: &Collection,
    env: Option<&Environment>,
) -> Result<Axis, String> {
    let (name, values) = match spec.split_once('=') {
        Some((n, v)) => (
            n.trim(),
            v.split(',')
                .map(|x| x.trim().to_owned())
                .filter(|x| !x.is_empty())
                .collect::<Vec<_>>(),
        ),
        None => {
            let n = spec.trim();
            let var = find_variable(collection, env, n)
                .ok_or_else(|| format!("--var {n}: no such variable"))?;
            (n, var.selected())
        }
    };
    if name.is_empty() || values.is_empty() {
        return Err(format!("--var expects NAME=a,b (got `{spec}`)"));
    }
    Ok((name.to_owned(), values))
}

/// Warnings for axis values that are not among the variable's declared choices.
pub fn validate(axes: &[Axis], collection: &Collection, env: Option<&Environment>) -> Vec<String> {
    let mut out = Vec::new();
    for (name, values) in axes {
        let Some(var) = find_variable(collection, env, name) else {
            continue;
        };
        if var.choices.is_empty() {
            continue;
        }
        for v in values.iter().filter(|v| !var.choices.contains(v)) {
            out.push(format!(
                "variable `{name}`: `{v}` is not one of its choices ({})",
                var.choices.join(", ")
            ));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expands_cartesian_product_in_order() {
        let c = expand(&[
            ("a".into(), vec!["1".into(), "2".into()]),
            ("b".into(), vec!["x".into(), "y".into()]),
        ]);
        let flat: Vec<String> = c
            .iter()
            .map(|c| {
                c.iter()
                    .map(|(k, v)| format!("{k}={v}"))
                    .collect::<Vec<_>>()
                    .join(",")
            })
            .collect();
        assert_eq!(flat, ["a=1,b=x", "a=1,b=y", "a=2,b=x", "a=2,b=y"]);
        assert!(expand(&[]).is_empty());
        assert_eq!(expand(&[("a".into(), vec![])]).len(), 0);
    }
}

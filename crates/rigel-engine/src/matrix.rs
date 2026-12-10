//! Matrix runs: run a collection once per value (or combination of values) of named variables.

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

/// Parse `NAME=a,b` into an axis.
pub fn parse_axis(spec: &str) -> Result<Axis, String> {
    let (name, values) = spec
        .split_once('=')
        .map(|(n, v)| {
            (
                n.trim(),
                v.split(',')
                    .map(|x| x.trim().to_owned())
                    .filter(|x| !x.is_empty())
                    .collect::<Vec<_>>(),
            )
        })
        .unwrap_or((spec.trim(), Vec::new()));
    if name.is_empty() || values.is_empty() {
        return Err(format!("--var expects NAME=a,b (got `{spec}`)"));
    }
    Ok((name.to_owned(), values))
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

    #[test]
    fn parses_name_and_values() {
        assert_eq!(
            parse_axis("a=1, 2").unwrap(),
            ("a".to_owned(), vec!["1".to_owned(), "2".to_owned()])
        );
        assert!(parse_axis("a").is_err());
        assert!(parse_axis("=1").is_err());
    }
}

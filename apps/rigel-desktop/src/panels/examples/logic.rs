//! Pure logic for saved examples: building one from a response, naming.

use rigel_model::{Example, KeyValue, Request, RequestSnapshot};

use crate::exec::Resp;

/// Build an [`Example`] from a finished response and the request that produced it.
pub fn example_from_response(req: &Request, resp: &Resp, name: String) -> Example {
    let headers: Vec<KeyValue> = resp
        .headers
        .iter()
        .map(|(k, v)| KeyValue::new(k.clone(), v.clone()))
        .collect();
    let content_type = resp
        .headers
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case("content-type"))
        .map(|(_, v)| v.clone());
    Example {
        name,
        status: resp.status,
        headers,
        body: String::from_utf8_lossy(&resp.body).into_owned(),
        content_type,
        request_snapshot: Some(RequestSnapshot {
            method: req.method.clone(),
            url: req.url.clone(),
            headers: req.headers.clone(),
            body: None,
        }),
        ..Default::default()
    }
}

/// A name for a new example that does not collide with `existing`.
pub fn unique_name(existing: &[Example], status: u16) -> String {
    let base = format!("{status} response");
    if !existing.iter().any(|e| e.name == base) {
        return base;
    }
    (2..)
        .map(|n| format!("{base} {n}"))
        .find(|c| !existing.iter().any(|e| &e.name == c))
        .unwrap_or(base)
}

/// Rename example `ix`; blank names are ignored. Returns whether it changed.
pub fn rename(list: &mut [Example], ix: usize, name: &str) -> bool {
    let name = name.trim();
    match list.get_mut(ix) {
        Some(e) if !name.is_empty() && e.name != name => {
            e.name = name.to_owned();
            true
        }
        _ => false,
    }
}

/// Remove example `ix`, returning it.
pub fn delete(list: &mut Vec<Example>, ix: usize) -> Option<Example> {
    (ix < list.len()).then(|| list.remove(ix))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ex(name: &str) -> Example {
        Example {
            name: name.into(),
            status: 200,
            ..Default::default()
        }
    }

    #[test]
    fn names_are_unique() {
        assert_eq!(unique_name(&[], 200), "200 response");
        assert_eq!(unique_name(&[ex("200 response")], 200), "200 response 2");
        assert_eq!(
            unique_name(&[ex("200 response"), ex("200 response 2")], 200),
            "200 response 3"
        );
    }

    #[test]
    fn rename_and_delete() {
        let mut l = vec![ex("a"), ex("b")];
        assert!(rename(&mut l, 1, "  c "));
        assert_eq!(l[1].name, "c");
        assert!(!rename(&mut l, 1, "   "));
        assert!(!rename(&mut l, 9, "x"));
        assert_eq!(delete(&mut l, 0).unwrap().name, "a");
        assert!(delete(&mut l, 5).is_none());
        assert_eq!(l.len(), 1);
    }
}

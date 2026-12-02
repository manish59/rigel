//! Helpers for `Debug` impls that must not print secrets.

/// Header names only; values (often credentials) are replaced by `<redacted>`.
pub(crate) fn header_names(headers: &[(String, String)]) -> Vec<String> {
    headers
        .iter()
        .map(|(k, _)| format!("{k}: <redacted>"))
        .collect()
}

/// `Some(<redacted>)` / `None` for an optional secret.
pub(crate) fn secret<T>(v: &Option<T>) -> &'static str {
    if v.is_some() {
        "Some(<redacted>)"
    } else {
        "None"
    }
}

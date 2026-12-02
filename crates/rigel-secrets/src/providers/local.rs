//! Providers that need no network: process environment and the OS keychain.

use crate::reference::{RefError, Reference};

/// `env://NAME`.
pub fn env(r: &Reference) -> Result<String, RefError> {
    match std::env::var(&r.body) {
        Ok(v) if !v.is_empty() => Ok(v),
        Ok(_) => Err(RefError::new(format!(
            "environment variable {} is empty",
            r.body
        ))),
        Err(_) => Err(RefError::new(format!(
            "environment variable {} is not set",
            r.body
        ))),
    }
}

/// `keychain://service/account` (blocking call; run on a blocking thread).
pub fn keychain(r: &Reference) -> Result<String, RefError> {
    let (service, account) = r
        .body
        .split_once('/')
        .filter(|(s, a)| !s.is_empty() && !a.is_empty())
        .ok_or_else(|| {
            RefError::new("keychain reference must be keychain://<service>/<account>")
        })?;
    let entry = keyring::Entry::new(service, account)
        .map_err(|_| RefError::new("keychain: invalid service or account"))?;
    match entry.get_password() {
        Ok(v) => Ok(v),
        Err(keyring::Error::NoEntry) => Err(RefError::new("keychain: no such entry")),
        Err(_) => Err(RefError::new("keychain: access failed")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_reads_and_reports_missing_without_values() {
        let r = Reference::parse("env://PATH").unwrap();
        assert!(!env(&r).unwrap().is_empty());
        let r = Reference::parse("env://RIGEL_SURELY_UNSET_VAR_X").unwrap();
        assert!(env(&r).unwrap_err().message.contains("not set"));
    }

    #[test]
    fn keychain_needs_service_and_account() {
        let r = Reference::parse("keychain://onlyservice").unwrap();
        assert!(keychain(&r).is_err());
    }
}

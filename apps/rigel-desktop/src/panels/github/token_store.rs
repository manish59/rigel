//! `TokenStore` over a `rigel_secrets::SecretStore` (OS keychain in the app).

use std::sync::Arc;

use rigel_secrets::{SecretKey, SecretStore};
use rigel_vcs::github::Token;
use rigel_vcs::github_auth::TokenStore;
use rigel_vcs::{Result, VcsError};

fn key() -> SecretKey {
    SecretKey::new("github", None, "token")
}

/// Keeps the GitHub token in a secret store.
pub struct SecretsTokenStore {
    inner: Arc<dyn SecretStore>,
}

impl SecretsTokenStore {
    /// Wrap a secret store.
    pub fn new(inner: Arc<dyn SecretStore>) -> Self {
        Self { inner }
    }
}

fn err(e: rigel_secrets::SecretError) -> VcsError {
    VcsError::GitHub(e.to_string())
}

impl TokenStore for SecretsTokenStore {
    fn load(&self) -> Result<Option<Token>> {
        Ok(self.inner.get(&key()).map_err(err)?.map(Token::new))
    }
    fn save(&self, token: &Token) -> Result<()> {
        self.inner.set(&key(), token.expose()).map_err(err)
    }
    fn clear(&self) -> Result<()> {
        self.inner.delete(&key()).map_err(err)
    }
}

/// The app's token store: the OS keychain (memory in tests and `--qa` runs).
pub fn app_token_store() -> Arc<dyn TokenStore> {
    Arc::new(SecretsTokenStore::new(
        crate::panels::env::secrets::default_store(),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use rigel_secrets::MemoryStore;
    use rigel_vcs::github_auth::resolve_token_with_store;

    #[test]
    fn roundtrip_through_secret_store() {
        let mem = Arc::new(MemoryStore::new());
        let s = SecretsTokenStore::new(mem.clone());
        assert!(s.load().unwrap().is_none());
        s.save(&Token::new("gho_1")).unwrap();
        assert_eq!(s.load().unwrap().unwrap().expose(), "gho_1");
        assert_eq!(resolve_token_with_store(&s).unwrap().expose(), "gho_1");
        assert_eq!(mem.get(&key()).unwrap().as_deref(), Some("gho_1"));
        s.clear().unwrap();
        assert!(s.load().unwrap().is_none());
    }
}

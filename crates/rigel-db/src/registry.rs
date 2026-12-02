//! Maps connection `kind` to a [`DbDriver`]. Extend with [`Registry::register`].

use std::collections::HashMap;
use std::sync::Arc;

use crate::config::ConnectionSpec;
use crate::core::{
    BoxFuture, DbConnection, DbDriver, DbError, DbResult, DbValue, QueryOptions, RowStream,
    SchemaInfo,
};
use crate::tunnel::Tunnel;

/// Driver registry.
#[derive(Clone, Default)]
pub struct Registry {
    drivers: HashMap<String, Arc<dyn DbDriver>>,
}

impl Registry {
    /// Empty registry.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registry with every built-in driver (postgres, mysql, sqlite, mssql).
    pub fn with_builtin() -> Self {
        let mut r = Self::new();
        r.register(Arc::new(crate::postgres::PostgresDriver));
        r.register(Arc::new(crate::mysql::MySqlDriver));
        r.register(Arc::new(crate::sqlite::SqliteDriver));
        r.register(Arc::new(crate::mssql::MssqlDriver));
        r.alias("postgresql", "postgres");
        r.alias("mariadb", "mysql");
        r.alias("sqlserver", "mssql");
        r
    }

    /// Add (or replace) a driver under its own `kind`.
    pub fn register(&mut self, driver: Arc<dyn DbDriver>) {
        self.drivers.insert(driver.kind().to_owned(), driver);
    }

    /// Make `alias` resolve to the driver registered as `kind`.
    pub fn alias(&mut self, alias: &str, kind: &str) {
        if let Some(d) = self.drivers.get(kind).cloned() {
            self.drivers.insert(alias.to_owned(), d);
        }
    }

    /// Driver for `kind`.
    pub fn get(&self, kind: &str) -> DbResult<&Arc<dyn DbDriver>> {
        self.drivers
            .get(kind)
            .ok_or_else(|| DbError::UnknownKind(kind.to_owned()))
    }

    /// Registered kinds, sorted.
    pub fn kinds(&self) -> Vec<String> {
        let mut k: Vec<String> = self.drivers.keys().cloned().collect();
        k.sort();
        k
    }

    /// Open a connection, starting the SSH tunnel first when the spec asks for one.
    pub async fn connect(&self, spec: &ConnectionSpec) -> DbResult<Box<dyn DbConnection>> {
        let driver = self.get(&spec.kind)?;
        let Some(ssh) = &spec.ssh else {
            return driver.connect(spec).await;
        };
        let (host, port) = endpoint(spec)?;
        let tunnel = Tunnel::open(ssh, &host, port).await?;
        let mut local = spec.clone();
        local.host = Some("127.0.0.1".into());
        local.port = Some(tunnel.local_port());
        if let Some(u) = &spec.url
            && let Ok(mut url) = url::Url::parse(u)
        {
            let _ = url.set_host(Some("127.0.0.1"));
            let _ = url.set_port(Some(tunnel.local_port()));
            local.url = Some(url.to_string());
        }
        let inner = driver.connect(&local).await?;
        Ok(Box::new(Tunneled {
            inner,
            _tunnel: tunnel,
        }))
    }
}

fn default_port(kind: &str) -> Option<u16> {
    match kind {
        "postgres" | "postgresql" => Some(5432),
        "mysql" | "mariadb" => Some(3306),
        "mssql" | "sqlserver" => Some(1433),
        _ => None,
    }
}

/// Remote host and port a tunnel must reach.
fn endpoint(spec: &ConnectionSpec) -> DbResult<(String, u16)> {
    if let Some(u) = &spec.url
        && let Ok(url) = url::Url::parse(u)
        && let Some(h) = url.host_str()
    {
        let port = url
            .port()
            .or_else(|| default_port(&spec.kind))
            .ok_or_else(|| DbError::Config("ssh tunnel needs a port".into()))?;
        return Ok((h.to_owned(), port));
    }
    let host = spec
        .host
        .clone()
        .ok_or_else(|| DbError::Config("ssh tunnel needs a host".into()))?;
    let port = spec
        .port
        .or_else(|| default_port(&spec.kind))
        .ok_or_else(|| DbError::Config("ssh tunnel needs a port".into()))?;
    Ok((host, port))
}

/// Keeps the tunnel alive for as long as the connection lives.
struct Tunneled {
    inner: Box<dyn DbConnection>,
    _tunnel: Tunnel,
}

impl DbConnection for Tunneled {
    fn query<'a>(
        &'a self,
        sql: &'a str,
        params: &'a [DbValue],
        opts: &'a QueryOptions,
    ) -> BoxFuture<'a, DbResult<Box<dyn RowStream>>> {
        self.inner.query(sql, params, opts)
    }
    fn execute<'a>(&'a self, sql: &'a str, params: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
        self.inner.execute(sql, params)
    }
    fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>> {
        self.inner.schema()
    }
    fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        self.inner.cancel()
    }
    fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        self.inner.ping()
    }
    fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        self.inner.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn builtin_kinds_and_aliases() {
        let r = Registry::with_builtin();
        for k in [
            "postgres",
            "postgresql",
            "mysql",
            "mariadb",
            "sqlite",
            "mssql",
            "sqlserver",
        ] {
            assert!(r.get(k).is_ok(), "{k}");
        }
        assert!(matches!(r.get("oracle"), Err(DbError::UnknownKind(_))));
    }

    #[test]
    fn tunnel_endpoint_prefers_url_then_host() {
        let mut s = ConnectionSpec::new("postgres");
        s.host = Some("h".into());
        assert_eq!(endpoint(&s).unwrap(), ("h".into(), 5432));
        s.url = Some("postgres://u:p@dbhost:6000/x".into());
        assert_eq!(endpoint(&s).unwrap(), ("dbhost".into(), 6000));
    }
}

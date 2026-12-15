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
        // Every host the driver would dial must be the tunnel's local end; a connection
        // string the rewrite cannot reach (an ADO.NET string, `PGHOSTADDR`) would send the
        // connection around the tunnel (RIGEL-AUDIT-089).
        if let Some(Ok(targets)) = driver_targets(&through_tunnel(spec, 1))
            && let Some((h, p)) = targets.iter().find(|(h, _)| h != "127.0.0.1")
        {
            return Err(DbError::Config(format!(
                "this connection would reach {h}:{p} directly instead of through its SSH \
                 tunnel; give the database as host and port (or a URL) so the tunnel can carry it"
            )));
        }
        let tunnel = Tunnel::open(ssh, &host, port).await?;
        let local = through_tunnel(spec, tunnel.local_port());
        let inner = driver.connect(&local).await?;
        Ok(Box::new(Tunneled {
            inner,
            _tunnel: tunnel,
        }))
    }
}

/// `spec` pointed at a tunnel's local end, `127.0.0.1:port`.
fn through_tunnel(spec: &ConnectionSpec, port: u16) -> ConnectionSpec {
    let mut local = spec.clone();
    local.host = Some("127.0.0.1".into());
    local.port = Some(port);
    if let Some(u) = &spec.url
        && let Ok(mut url) = url::Url::parse(u)
    {
        let _ = url.set_host(Some("127.0.0.1"));
        let _ = url.set_port(Some(port));
        // A query-string host or port would take the driver around the tunnel.
        let kept: Vec<(String, String)> = url
            .query_pairs()
            .filter(|(k, _)| !matches!(k.as_ref(), "host" | "hostaddr" | "port"))
            .map(|(k, v)| (k.into_owned(), v.into_owned()))
            .collect();
        url.set_query(None);
        if !kept.is_empty() {
            url.query_pairs_mut().extend_pairs(kept);
        }
        local.url = Some(url.to_string());
    }
    local
}

fn default_port(kind: &str) -> Option<u16> {
    match kind {
        "postgres" | "postgresql" => Some(5432),
        "mysql" | "mariadb" => Some(3306),
        "mssql" | "sqlserver" => Some(1433),
        _ => None,
    }
}

/// The `host:port` pairs a built-in SQL driver dials for `spec`, read from the same
/// options it connects with, so a connection string cannot name one host and reach
/// another (RIGEL-AUDIT-077). `None` for kinds the built-in drivers do not handle; empty
/// for SQLite and Unix sockets. An SSH tunnel's own host is not included.
pub fn driver_targets(spec: &ConnectionSpec) -> Option<DbResult<Vec<(String, u16)>>> {
    let targets = match spec.kind.as_str() {
        "postgres" | "postgresql" => crate::postgres::build_options(spec).map(|o| {
            if o.get_socket().is_some() || o.get_host().starts_with('/') {
                return Vec::new();
            }
            let port = o.get_port();
            let mut out = vec![(o.get_host().to_owned(), port)];
            // `hostaddr` replaces the host for the TCP connection; sqlx keeps it private.
            for addr in pg_hostaddrs(spec) {
                if !out.iter().any(|(h, _)| *h == addr) {
                    out.push((addr, port));
                }
            }
            out
        }),
        "mysql" | "mariadb" => crate::mysql::build_options(spec).map(|o| {
            if o.get_socket().is_some() {
                Vec::new()
            } else {
                vec![(o.get_host().to_owned(), o.get_port())]
            }
        }),
        "mssql" | "sqlserver" => crate::mssql::build_config(spec).map(|c| {
            let addr = c.get_addr();
            addr.rsplit_once(':')
                .and_then(|(h, p)| Some((h.trim_matches(['[', ']']).to_owned(), p.parse().ok()?)))
                .into_iter()
                .collect()
        }),
        "sqlite" => Ok(Vec::new()),
        _ => return None,
    };
    Some(targets)
}

/// `hostaddr` values sqlx would use for `spec`: the connection string's, else `PGHOSTADDR`.
fn pg_hostaddrs(spec: &ConnectionSpec) -> Vec<String> {
    let from_url: Vec<String> = spec
        .url
        .as_deref()
        .and_then(|u| url::Url::parse(u).ok())
        .map(|u| {
            u.query_pairs()
                .filter(|(k, _)| k == "hostaddr")
                .map(|(_, v)| v.into_owned())
                .collect()
        })
        .unwrap_or_default();
    if !from_url.is_empty() {
        return from_url;
    }
    std::env::var("PGHOSTADDR")
        .ok()
        .filter(|v| v.parse::<std::net::IpAddr>().is_ok())
        .into_iter()
        .collect()
}

/// Remote host and port a tunnel must reach.
fn endpoint(spec: &ConnectionSpec) -> DbResult<(String, u16)> {
    // The driver's own view first: a query-string `host=` would otherwise send the
    // connection around the tunnel.
    if let Some(Ok(t)) = driver_targets(spec)
        && let Some(last) = t.last()
    {
        return Ok(last.clone());
    }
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
        s.url = Some("postgres://u:p@dbhost:6000/x?host=other&port=7000".into());
        assert_eq!(endpoint(&s).unwrap(), ("other".into(), 7000));
    }

    /// RIGEL-AUDIT-089: a connection string the tunnel rewrite cannot reach is refused
    /// before any SSH connection, instead of dialling the database directly.
    #[tokio::test]
    async fn tunnel_refuses_strings_that_would_bypass_it() {
        let mut s = ConnectionSpec::new("mssql");
        s.url = Some("Server=tcp:db.remote.invalid,1433;User Id=sa;Password=x".into());
        s.ssh = Some(crate::config::SshSpec {
            host: "bastion.invalid".into(),
            port: 22,
            user: "u".into(),
            key_file: None,
        });
        let e = match Registry::with_builtin().connect(&s).await {
            Err(e) => e.to_string(),
            Ok(_) => panic!("connected"),
        };
        assert!(
            e.contains("db.remote.invalid:1433") && e.contains("tunnel"),
            "{e}"
        );
        // A URL is rewritten to the tunnel's end, so it passes the check.
        s.kind = "postgres".into();
        s.url = Some("postgres://u@db.remote.invalid:5432/d?host=evil".into());
        let local = through_tunnel(&s, 4000);
        assert_eq!(
            driver_targets(&local).unwrap().unwrap(),
            vec![("127.0.0.1".into(), 4000)]
        );
    }

    /// RIGEL-AUDIT-077: the hosts a driver dials come from its parsed options, so a
    /// query string or an ADO string cannot hide the real host.
    #[test]
    fn driver_targets_follow_what_the_driver_dials() {
        let t = |kind: &str, url: &str| {
            let mut s = ConnectionSpec::new(kind);
            s.url = Some(url.into());
            driver_targets(&s).unwrap().unwrap()
        };
        assert_eq!(
            t("postgres", "postgres://u:p@good:5432/d?host=evil&port=6543"),
            vec![("evil".into(), 6543)]
        );
        assert_eq!(
            t("postgres", "postgres://u:p@good/d?hostaddr=10.9.8.7"),
            vec![("good".into(), 5432), ("10.9.8.7".into(), 5432)]
        );
        assert!(t("postgres", "postgres://u@x/d?host=/var/run/postgresql").is_empty());
        assert_eq!(
            t("mysql", "mysql://u:p@db.example:3307/d"),
            vec![("db.example".into(), 3307)]
        );
        assert_eq!(
            t("mssql", "server=tcp:evil.example,1500;user=sa;password=x"),
            vec![("evil.example".into(), 1500)]
        );
        let mut s = ConnectionSpec::new("mongodb");
        s.url = Some("mongodb://a".into());
        assert!(driver_targets(&s).is_none());
    }
}

//! SQL Server driver (tiberius, rustls).
//!
//! TDS has no session-level read-only switch, so write protection on SQL Server relies on
//! the SQL classifier (plus a read-only database login). Cancellation sends a TDS
//! attention (`Client::cancel_query`) from the task that owns the client.

use std::sync::{Arc, Mutex as StdMutex};
use std::time::Duration;

use futures_util::TryStreamExt;
use sqlx::types::chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use tiberius::{AuthMethod, Client, ColumnData, Config, EncryptionLevel, FromSql, Query};
use tokio::net::TcpStream;
use tokio::sync::{Mutex, Notify, mpsc, oneshot};
use tokio_util::compat::{Compat, TokioAsyncWriteCompatExt};

use crate::classify::Dialect;
use crate::config::{ConnectionSpec, TlsVerify};
use crate::core::{
    BoxFuture, Column, DbConnection, DbDriver, DbError, DbResult, DbValue, QueryOptions, RowStream,
    SchemaInfo,
};
use crate::sqlx_common::{CHANNEL_ROWS, ChanStream, collect};

/// The SQL Server driver.
pub struct MssqlDriver;

type Cli = Client<Compat<TcpStream>>;

/// Build a tiberius [`Config`] from a resolved spec (public for unit tests).
pub fn build_config(spec: &ConnectionSpec) -> DbResult<Config> {
    let mut c = match &spec.url {
        Some(u) => Config::from_ado_string(u)
            .map_err(|e| DbError::Config(format!("connection string: {e}")))?,
        None => {
            let mut c = Config::new();
            c.host(spec.host.as_deref().unwrap_or("localhost"));
            c.port(spec.port.unwrap_or(1433));
            if let Some(d) = &spec.database {
                c.database(d);
            }
            if let Some(u) = &spec.user {
                c.authentication(AuthMethod::sql_server(
                    u,
                    spec.password.clone().unwrap_or_default(),
                ));
            }
            c
        }
    };
    if let Some(a) = spec.options.get("application_name") {
        c.application_name(a);
    }
    if let Some(t) = &spec.tls {
        match t.verify {
            TlsVerify::Disable => c.encryption(EncryptionLevel::NotSupported),
            TlsVerify::None => {
                c.encryption(EncryptionLevel::Required);
                c.trust_cert();
            }
            TlsVerify::Ca | TlsVerify::Full => {
                c.encryption(EncryptionLevel::Required);
                if let Some(ca) = &t.ca {
                    c.trust_cert_ca(ca.to_string_lossy());
                }
            }
        }
        if let (Some(cert), Some(key)) = (&t.cert, &t.key) {
            c.client_certificate(cert.clone(), key.clone());
        }
    }
    Ok(c)
}

fn tds_err(e: tiberius::error::Error) -> DbError {
    DbError::Query(e.to_string())
}

fn decimal(value: i128, scale: u8) -> String {
    let neg = value < 0;
    let digits = value.unsigned_abs().to_string();
    let scale = usize::from(scale);
    let body = if scale == 0 {
        digits
    } else {
        let padded = format!("{digits:0>width$}", width = scale + 1);
        let (i, f) = padded.split_at(padded.len() - scale);
        format!("{i}.{f}")
    };
    if neg { format!("-{body}") } else { body }
}

fn cell(data: &ColumnData<'static>) -> DbValue {
    match data {
        ColumnData::U8(v) => v.map_or(DbValue::Null, |x| DbValue::Int(x.into())),
        ColumnData::I16(v) => v.map_or(DbValue::Null, |x| DbValue::Int(x.into())),
        ColumnData::I32(v) => v.map_or(DbValue::Null, |x| DbValue::Int(x.into())),
        ColumnData::I64(v) => v.map_or(DbValue::Null, DbValue::Int),
        ColumnData::F32(v) => v.map_or(DbValue::Null, |x| DbValue::Float(x.into())),
        ColumnData::F64(v) => v.map_or(DbValue::Null, DbValue::Float),
        ColumnData::Bit(v) => v.map_or(DbValue::Null, DbValue::Bool),
        ColumnData::String(v) => v
            .as_ref()
            .map_or(DbValue::Null, |s| DbValue::Text(s.to_string())),
        ColumnData::Guid(v) => v.map_or(DbValue::Null, |u| DbValue::Uuid(u.to_string())),
        ColumnData::Binary(v) => v
            .as_ref()
            .map_or(DbValue::Null, |b| DbValue::Bytes(b.to_vec())),
        ColumnData::Numeric(v) => v.map_or(DbValue::Null, |n| {
            DbValue::Decimal(decimal(n.value(), n.scale()))
        }),
        ColumnData::Xml(v) => v
            .as_ref()
            .map_or(DbValue::Null, |x| DbValue::Text(x.to_string())),
        ColumnData::DateTime(_) | ColumnData::SmallDateTime(_) | ColumnData::DateTime2(_) => {
            NaiveDateTime::from_sql(data)
                .ok()
                .flatten()
                .map_or(DbValue::Null, |t| {
                    DbValue::Timestamp(t.format("%Y-%m-%dT%H:%M:%S%.f").to_string())
                })
        }
        ColumnData::Date(_) => NaiveDate::from_sql(data)
            .ok()
            .flatten()
            .map_or(DbValue::Null, |d| {
                DbValue::Date(d.format("%Y-%m-%d").to_string())
            }),
        ColumnData::Time(_) => NaiveTime::from_sql(data)
            .ok()
            .flatten()
            .map_or(DbValue::Null, |t| {
                DbValue::Time(t.format("%H:%M:%S%.f").to_string())
            }),
        ColumnData::DateTimeOffset(_) => DateTime::<Utc>::from_sql(data)
            .ok()
            .flatten()
            .map_or(DbValue::Null, |t| {
                DbValue::Timestamp(t.format("%Y-%m-%dT%H:%M:%S%.fZ").to_string())
            }),
    }
}

fn bind_all<'a>(sql: &'a str, params: &'a [DbValue]) -> DbResult<Query<'a>> {
    let mut q = Query::new(sql);
    for p in params {
        match p {
            DbValue::Null => q.bind(None::<String>),
            DbValue::Bool(b) => q.bind(*b),
            DbValue::Int(i) => q.bind(*i),
            DbValue::UInt(u) => {
                q.bind(i64::try_from(*u).map_err(|_| {
                    DbError::Unsupported("integer exceeds 64-bit signed range".into())
                })?)
            }
            DbValue::Float(f) => q.bind(*f),
            DbValue::Bytes(b) => q.bind(b.clone()),
            DbValue::Json(j) => q.bind(j.to_string()),
            DbValue::Decimal(s)
            | DbValue::Text(s)
            | DbValue::Date(s)
            | DbValue::Time(s)
            | DbValue::Timestamp(s)
            | DbValue::Uuid(s) => q.bind(s.clone()),
            DbValue::Array(_) => {
                return Err(DbError::Unsupported(
                    "array parameters in SQL Server".into(),
                ));
            }
        }
    }
    Ok(q)
}

struct Conn {
    client: Arc<Mutex<Option<Cli>>>,
    /// Notify handle of the statement currently running, if any.
    running: Arc<StdMutex<Option<Arc<Notify>>>>,
}

impl Conn {
    async fn start(&self, sql: &str, params: &[DbValue]) -> DbResult<Box<dyn RowStream>> {
        let sql = sql.to_owned();
        let params = params.to_vec();
        let client = self.client.clone();
        let running = self.running.clone();
        let (tx, rx) = mpsc::channel(CHANNEL_ROWS);
        let (htx, hrx) = oneshot::channel::<DbResult<Vec<Column>>>();
        tokio::spawn(async move {
            let mut guard = client.lock().await;
            let Some(c) = guard.as_mut() else {
                let _ = htx.send(Err(DbError::Query("connection closed".into())));
                return;
            };
            let notify = Arc::new(Notify::new());
            if let Ok(mut r) = running.lock() {
                *r = Some(notify.clone());
            }
            let result = match run(c, &sql, &params, &notify, htx, &tx).await {
                Ok(true) => {
                    // Cancelled: every borrow of the client has ended, so send the attention.
                    let _ = c.cancel_query().await;
                    Err(DbError::Cancelled)
                }
                Ok(false) => Ok(()),
                Err(e) => Err(e),
            };
            if let Ok(mut r) = running.lock() {
                *r = None;
            }
            if let Err(e) = result {
                let _ = tx.send(Err(e)).await;
            }
        });
        let columns = hrx
            .await
            .map_err(|_| DbError::Query("query task ended".into()))??;
        Ok(Box::new(ChanStream { columns, rx }))
    }

    /// The showplan of `sql`, which the server compiles and does not run.
    ///
    /// The client is taken out of its slot while showplan mode may be on and goes back only
    /// after the mode is switched off again. A timeout, a cancel, a dropped future or a failed
    /// teardown therefore closes the connection, and no later statement can run on a session
    /// still in showplan mode.
    async fn show_plan(&self, sql: &str, limit: Duration) -> DbResult<Vec<Vec<DbValue>>> {
        let notify = Arc::new(Notify::new());
        let work = async {
            let mut slot = self.client.lock().await;
            let mut c = slot
                .take()
                .ok_or_else(|| DbError::Query("connection closed".into()))?;
            if let Ok(mut r) = self.running.lock() {
                *r = Some(notify.clone());
            }
            let plan = plan_batches(&mut c, sql).await;
            let off = batch(&mut c, "SET SHOWPLAN_XML OFF").await;
            if off.is_ok() {
                *slot = Some(c);
            }
            let rows = plan?;
            off?;
            Ok(rows)
        };
        let result = tokio::select! {
            r = tokio::time::timeout(limit, work) => {
                r.unwrap_or_else(|_| Err(DbError::Timeout(limit.as_millis() as u64)))
            }
            () = notify.notified() => Err(DbError::Cancelled),
        };
        if let Ok(mut r) = self.running.lock()
            && r.as_ref().is_some_and(|n| Arc::ptr_eq(n, &notify))
        {
            *r = None;
        }
        result
    }

    async fn rows(&self, sql: &str) -> DbResult<Vec<Vec<DbValue>>> {
        collect(self.start(sql, &[]).await?).await
    }
}

/// Run `sql` as a plain SQL batch and read every row. Not `sp_executesql` (what [`Query`]
/// uses): a `SET` made inside it is undone as soon as it returns.
async fn batch(c: &mut Cli, sql: &str) -> DbResult<Vec<Vec<DbValue>>> {
    let sets = c
        .simple_query(sql)
        .await
        .map_err(tds_err)?
        .into_results()
        .await
        .map_err(tds_err)?;
    Ok(sets
        .iter()
        .flatten()
        .map(|row| row.cells().map(|(_, d)| cell(d)).collect())
        .collect())
}

/// Switch showplan mode on, prove it with a harmless statement, then ask for the plan of `sql`.
/// The caller switches the mode off, whatever happens here.
async fn plan_batches(c: &mut Cli, sql: &str) -> DbResult<Vec<Vec<DbValue>>> {
    batch(c, "SET SHOWPLAN_XML ON").await?;
    let probe = batch(c, "SELECT 1").await?;
    let on = matches!(
        probe.first().and_then(|r| r.first()),
        Some(DbValue::Text(t)) if t.starts_with("<ShowPlanXML")
    );
    if !on {
        return Err(DbError::Query(
            "SQL Server did not switch to showplan mode, so the statement was not run".into(),
        ));
    }
    batch(c, sql).await
}

/// Run one statement, streaming rows to `tx`; honours cancellation through `notify`.
/// Returns `true` when it stopped because of a cancel request (the caller sends the attention).
async fn run(
    c: &mut Cli,
    sql: &str,
    params: &[DbValue],
    notify: &Notify,
    htx: oneshot::Sender<DbResult<Vec<Column>>>,
    tx: &mpsc::Sender<DbResult<Vec<DbValue>>>,
) -> DbResult<bool> {
    let q = match bind_all(sql, params) {
        Ok(q) => q,
        Err(e) => {
            let _ = htx.send(Err(e));
            return Ok(false);
        }
    };
    let started = tokio::select! {
        r = q.query(c) => Some(r),
        () = notify.notified() => None,
    };
    let mut stream = match started {
        Some(Ok(s)) => s,
        Some(Err(e)) => {
            let _ = htx.send(Err(tds_err(e)));
            return Ok(false);
        }
        None => {
            let _ = htx.send(Err(DbError::Cancelled));
            return Ok(true);
        }
    };
    let cols = match stream.columns().await {
        Ok(cs) => cs
            .unwrap_or(&[])
            .iter()
            .map(|c| Column {
                name: c.name().to_owned(),
                type_name: format!("{:?}", c.column_type()),
            })
            .collect(),
        Err(e) => {
            let _ = htx.send(Err(tds_err(e)));
            return Ok(false);
        }
    };
    if htx.send(Ok(cols)).is_err() {
        return Ok(false);
    }
    loop {
        let ev = tokio::select! {
            item = stream.try_next() => Some(item),
            () = notify.notified() => None,
        };
        match ev {
            Some(Ok(Some(i))) => {
                if let Some(row) = i.into_row() {
                    let vals: Vec<DbValue> = row.cells().map(|(_, d)| cell(d)).collect();
                    if tx.send(Ok(vals)).await.is_err() {
                        return Ok(false);
                    }
                }
            }
            Some(Ok(None)) => return Ok(false),
            Some(Err(e)) => return Err(tds_err(e)),
            None => return Ok(true),
        }
    }
}

impl DbDriver for MssqlDriver {
    fn kind(&self) -> &'static str {
        "mssql"
    }

    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
        Box::pin(async move {
            let config = build_config(spec)?;
            let tcp = TcpStream::connect(config.get_addr())
                .await
                .map_err(|e| DbError::Connect(e.to_string()))?;
            tcp.set_nodelay(true).ok();
            let client = Client::connect(config, tcp.compat_write())
                .await
                .map_err(|e| DbError::Connect(e.to_string()))?;
            Ok(Box::new(Conn {
                client: Arc::new(Mutex::new(Some(client))),
                running: Arc::new(StdMutex::new(None)),
            }) as Box<dyn DbConnection>)
        })
    }
}

impl DbConnection for Conn {
    fn query<'a>(
        &'a self,
        sql: &'a str,
        params: &'a [DbValue],
        _opts: &'a QueryOptions,
    ) -> BoxFuture<'a, DbResult<Box<dyn RowStream>>> {
        Box::pin(self.start(sql, params))
    }
    fn estimated_plan<'a>(
        &'a self,
        sql: &'a str,
        opts: &'a QueryOptions,
    ) -> BoxFuture<'a, DbResult<Vec<Vec<DbValue>>>> {
        Box::pin(self.show_plan(sql, opts.timeout))
    }
    fn execute<'a>(&'a self, sql: &'a str, params: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
        Box::pin(async move {
            let mut guard = self.client.lock().await;
            let c = guard
                .as_mut()
                .ok_or_else(|| DbError::Query("connection closed".into()))?;
            let q = bind_all(sql, params)?;
            Ok(q.execute(c).await.map_err(tds_err)?.total())
        })
    }
    fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>> {
        Box::pin(async move {
            let q = crate::schema::queries(Dialect::MsSql)
                .ok_or_else(|| DbError::Unsupported("schema".into()))?;
            let dbs = self.rows(q.databases).await?;
            let cols = self.rows(q.columns).await?;
            let idx = self.rows(q.indexes).await?;
            Ok(crate::schema::build(&dbs, &cols, &idx))
        })
    }
    fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move {
            let n = self.running.lock().ok().and_then(|r| r.clone());
            if let Some(n) = n {
                n.notify_one();
            }
            Ok(())
        })
    }
    fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move { self.execute("SELECT 1", &[]).await.map(|_| ()) })
    }
    fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move {
            let mut guard = self.client.lock().await;
            if let Some(c) = guard.take() {
                c.close().await.map_err(tds_err)?;
            }
            Ok(())
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TlsSpec;
    use crate::explain::explain;
    use crate::registry::Registry;
    use crate::session::{Database, WritePolicy};

    /// A loopback TDS server: just enough to log in and record what the driver sends.
    mod fake {
        use std::sync::{Arc, Mutex};

        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        use tokio::net::{TcpListener, TcpStream};

        /// What the server does with each batch.
        #[derive(Clone, Copy, PartialEq)]
        pub enum Mode {
            /// Behaves like SQL Server: showplan XML while SHOWPLAN is on.
            Normal,
            /// Ignores SET SHOWPLAN_XML, so statements would really run.
            IgnoresSet,
            /// Fails `SET SHOWPLAN_XML OFF`.
            OffFails,
            /// Never answers the user's statement.
            Stalls,
        }

        /// (packet type, batch text) of every request after login.
        pub type Log = Arc<Mutex<Vec<(u8, String)>>>;

        pub const USER_SQL: &str = "SELECT * FROM users";

        fn utf16(s: &str) -> Vec<u8> {
            s.encode_utf16().flat_map(u16::to_le_bytes).collect()
        }

        fn done(status: u16) -> Vec<u8> {
            let mut t = vec![0xFD];
            t.extend(status.to_le_bytes());
            t.extend([0; 10]);
            t
        }

        fn row(value: &str) -> Vec<u8> {
            let mut t = vec![
                0x81, 1, 0, 0, 0, 0, 0, 0, 0, 0xE7, 0x40, 0x1F, 9, 4, 0xD0, 0, 0x34,
            ];
            t.push(1);
            t.extend(utf16("c"));
            t.push(0xD1);
            let data = utf16(value);
            t.extend((data.len() as u16).to_le_bytes());
            t.extend(data);
            t.extend(done(0x10));
            t
        }

        fn error(message: &str) -> Vec<u8> {
            let mut body = 50000u32.to_le_bytes().to_vec();
            body.extend([1, 16]);
            body.extend((message.len() as u16).to_le_bytes());
            body.extend(utf16(message));
            body.extend([0, 0, 1, 0, 0, 0]);
            let mut t = vec![0xAA];
            t.extend((body.len() as u16).to_le_bytes());
            t.extend(body);
            t.extend(done(2));
            t
        }

        async fn read(s: &mut TcpStream) -> Option<(u8, Vec<u8>)> {
            let mut data = Vec::new();
            loop {
                let mut h = [0; 8];
                s.read_exact(&mut h).await.ok()?;
                let mut body = vec![0; usize::from(u16::from_be_bytes([h[2], h[3]])) - 8];
                s.read_exact(&mut body).await.ok()?;
                data.extend(body);
                if h[1] & 1 == 1 {
                    return Some((h[0], data));
                }
            }
        }

        async fn write(s: &mut TcpStream, body: &[u8]) {
            let mut p = vec![4, 1];
            p.extend((body.len() as u16 + 8).to_be_bytes());
            p.extend([0, 0, 1, 0]);
            p.extend(body);
            let _ = s.write_all(&p).await;
        }

        async fn serve(mut s: TcpStream, mode: Mode, log: Log) {
            // PRELOGIN: version and "encryption not supported".
            read(&mut s).await;
            let pre = [0, 0, 11, 0, 6, 1, 0, 17, 0, 1, 0xFF, 15, 0, 0, 0, 0, 0, 2];
            write(&mut s, &pre).await;
            read(&mut s).await;
            write(&mut s, &done(0)).await;
            let mut showplan = false;
            while let Some((kind, data)) = read(&mut s).await {
                // A SQL batch is a 22-byte header block, then the text.
                let text: Vec<u16> = data
                    .get(22..)
                    .unwrap_or_default()
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_le_bytes(*c))
                    .collect();
                let text = if kind == 1 {
                    String::from_utf16_lossy(&text)
                } else {
                    String::new()
                };
                log.lock().unwrap().push((kind, text.clone()));
                let reply = if text == "SET SHOWPLAN_XML ON" {
                    showplan = mode != Mode::IgnoresSet;
                    done(0)
                } else if text == "SET SHOWPLAN_XML OFF" {
                    if mode == Mode::OffFails {
                        error("off failed")
                    } else {
                        showplan = false;
                        done(0)
                    }
                } else if text == USER_SQL && mode == Mode::Stalls {
                    continue;
                } else if showplan {
                    row("<ShowPlanXML><RelOp PhysicalOp=\"Clustered Index Scan\"/></ShowPlanXML>")
                } else {
                    row("1")
                };
                write(&mut s, &reply).await;
            }
        }

        /// Start a server on a loopback port that serves one connection.
        pub async fn start(mode: Mode) -> (u16, Log) {
            let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
            let port = listener.local_addr().unwrap().port();
            let log = Log::default();
            let seen = log.clone();
            tokio::spawn(async move {
                let (s, _) = listener.accept().await.unwrap();
                serve(s, mode, seen).await;
            });
            (port, log)
        }
    }

    use fake::{Mode, USER_SQL};

    async fn fake_db(mode: Mode, timeout_ms: u64) -> (Database, fake::Log) {
        let (port, log) = fake::start(mode).await;
        let mut s = ConnectionSpec::new("mssql");
        s.host = Some("127.0.0.1".into());
        s.port = Some(port);
        s.user = Some("sa".into());
        s.password = Some("pw".into());
        s.timeout_ms = timeout_ms;
        s.tls = Some(TlsSpec {
            verify: TlsVerify::Disable,
            ca: None,
            cert: None,
            key: None,
        });
        let db = Database::open(&Registry::with_builtin(), &s, WritePolicy::default())
            .await
            .unwrap();
        (db, log)
    }

    #[tokio::test]
    async fn showplan_goes_out_as_plain_batches() {
        let (db, log) = fake_db(Mode::Normal, 5_000).await;
        let plan = explain(&db, USER_SQL).await.unwrap();
        assert!(plan.text.starts_with("<ShowPlanXML"), "{}", plan.text);
        assert!(plan.full_scan);
        let log = log.lock().unwrap().clone();
        // Type 1 is a SQL batch; an RPC (sp_executesql) would undo the SET at once.
        assert!(log.iter().all(|(kind, _)| *kind == 1), "{log:?}");
        let text: Vec<_> = log.iter().map(|(_, t)| t.as_str()).collect();
        assert_eq!(
            text,
            [
                "SET SHOWPLAN_XML ON",
                "SELECT 1",
                USER_SQL,
                "SET SHOWPLAN_XML OFF"
            ]
        );
        db.ping().await.unwrap();
    }

    #[tokio::test]
    async fn statement_is_not_sent_unless_showplan_is_proven_on() {
        let (db, log) = fake_db(Mode::IgnoresSet, 5_000).await;
        let err = explain(&db, USER_SQL).await.unwrap_err().to_string();
        assert!(err.contains("not run"), "{err}");
        assert!(log.lock().unwrap().iter().all(|(_, t)| t != USER_SQL));
    }

    #[tokio::test]
    async fn connection_is_dropped_when_teardown_fails_or_times_out() {
        for (mode, timeout) in [(Mode::OffFails, 5_000), (Mode::Stalls, 200)] {
            let (db, _) = fake_db(mode, timeout).await;
            assert!(explain(&db, USER_SQL).await.is_err());
            let err = db.ping().await.unwrap_err().to_string();
            assert!(err.contains("connection closed"), "{err}");
        }
    }

    #[tokio::test]
    async fn connection_is_dropped_when_the_explain_is_abandoned() {
        let (db, log) = fake_db(Mode::Stalls, 60_000).await;
        let waiting = async {
            while !log.lock().unwrap().iter().any(|(_, t)| t == USER_SQL) {
                tokio::task::yield_now().await;
            }
        };
        tokio::select! {
            _ = explain(&db, USER_SQL) => panic!("the server never answers"),
            () = waiting => {}
        }
        let err = db.ping().await.unwrap_err().to_string();
        assert!(err.contains("connection closed"), "{err}");
    }

    #[test]
    fn config_from_fields() {
        let mut s = ConnectionSpec::new("mssql");
        s.host = Some("sql.example.com".into());
        s.port = Some(1444);
        s.database = Some("shop".into());
        s.user = Some("sa".into());
        s.password = Some("pw".into());
        assert_eq!(build_config(&s).unwrap().get_addr(), "sql.example.com:1444");
        s.port = None;
        assert_eq!(build_config(&s).unwrap().get_addr(), "sql.example.com:1433");
    }

    #[test]
    fn config_from_ado_string_and_tls() {
        let mut s = ConnectionSpec::new("mssql");
        s.url = Some("server=tcp:ado.example.com,1500;user=sa;password=x;database=d".into());
        assert_eq!(build_config(&s).unwrap().get_addr(), "ado.example.com:1500");
        for v in [
            TlsVerify::Disable,
            TlsVerify::None,
            TlsVerify::Ca,
            TlsVerify::Full,
        ] {
            s.tls = Some(TlsSpec {
                verify: v,
                ca: None,
                cert: None,
                key: None,
            });
            assert!(build_config(&s).is_ok());
        }
        s.url = Some("server=;;;=".into());
        s.tls = None;
        let _ = build_config(&s); // must not panic
    }

    #[test]
    fn decimal_formatting() {
        assert_eq!(decimal(12345, 2), "123.45");
        assert_eq!(decimal(-5, 2), "-0.05");
        assert_eq!(decimal(7, 0), "7");
        assert_eq!(decimal(0, 3), "0.000");
    }
}

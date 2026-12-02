//! SQL Server driver (tiberius, rustls).
//!
//! TDS has no session-level read-only switch, so write protection on SQL Server relies on
//! the SQL classifier (plus a read-only database login). Cancellation sends a TDS
//! attention (`Client::cancel_query`) from the task that owns the client.

use std::sync::{Arc, Mutex as StdMutex};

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

    async fn rows(&self, sql: &str) -> DbResult<Vec<Vec<DbValue>>> {
        collect(self.start(sql, &[]).await?).await
    }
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

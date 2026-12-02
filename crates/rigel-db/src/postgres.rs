//! PostgreSQL driver (sqlx, rustls).
//!
//! With writes off the session starts with `default_transaction_read_only = on`
//! (a startup parameter). Cancellation opens a second connection and calls
//! `pg_cancel_backend(<backend pid>)`.

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use sqlx::postgres::{PgArguments, PgConnectOptions, PgRow, PgSslMode};
use sqlx::query::Query;
use sqlx::types::chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use sqlx::types::{JsonValue, Uuid};
use sqlx::{Connection, PgConnection, Postgres, Row, TypeInfo, ValueRef};

use crate::classify::Dialect;
use crate::config::{ConnectionSpec, TlsVerify};
use crate::core::{
    BoxFuture, DbConnection, DbDriver, DbError, DbResult, DbValue, QueryOptions, RowStream,
    SchemaInfo,
};
use crate::sqlx_common::{CancelFn, sqlx_conn};

/// The PostgreSQL driver.
pub struct PostgresDriver;

type Q<'q> = Query<'q, Postgres, PgArguments>;

/// Build connection options from a resolved spec (public for unit tests).
pub fn build_options(spec: &ConnectionSpec) -> DbResult<PgConnectOptions> {
    let mut o = match &spec.url {
        Some(u) => PgConnectOptions::from_str(u)
            .map_err(|e| DbError::Config(format!("connection string: {e}")))?,
        None => {
            let mut o = PgConnectOptions::new_without_pgpass();
            if let Some(h) = &spec.host {
                o = o.host(h);
            }
            if let Some(p) = spec.port {
                o = o.port(p);
            }
            if let Some(d) = &spec.database {
                o = o.database(d);
            }
            if let Some(u) = &spec.user {
                o = o.username(u);
            }
            if let Some(p) = &spec.password {
                o = o.password(p);
            }
            o
        }
    };
    let mut startup: Vec<(String, String)> = Vec::new();
    for (k, v) in &spec.options {
        if k == "application_name" {
            o = o.application_name(v);
        } else {
            startup.push((k.clone(), v.clone()));
        }
    }
    if !spec.allow_writes {
        startup.push(("default_transaction_read_only".into(), "on".into()));
    }
    if !startup.is_empty() {
        o = o.options(startup);
    }
    if let Some(t) = &spec.tls {
        o = o.ssl_mode(match t.verify {
            TlsVerify::Disable => PgSslMode::Disable,
            TlsVerify::None => PgSslMode::Require,
            TlsVerify::Ca => PgSslMode::VerifyCa,
            TlsVerify::Full => PgSslMode::VerifyFull,
        });
        if let Some(ca) = &t.ca {
            o = o.ssl_root_cert(ca);
        }
        if let Some(c) = &t.cert {
            o = o.ssl_client_cert(c);
        }
        if let Some(k) = &t.key {
            o = o.ssl_client_key(k);
        }
    }
    Ok(o)
}

fn bind<'q>(q: Q<'q>, v: &DbValue) -> DbResult<Q<'q>> {
    let bad = |what: &str, s: &str| DbError::Query(format!("invalid {what} parameter `{s}`"));
    Ok(match v {
        DbValue::Null => q.bind(None::<String>),
        DbValue::Bool(b) => q.bind(*b),
        DbValue::Int(i) => q.bind(*i),
        DbValue::UInt(u) => q.bind(
            i64::try_from(*u)
                .map_err(|_| DbError::Unsupported("integer exceeds 64-bit signed range".into()))?,
        ),
        DbValue::Float(f) => q.bind(*f),
        DbValue::Bytes(b) => q.bind(b.clone()),
        DbValue::Json(j) => q.bind(j.clone()),
        DbValue::Decimal(s) | DbValue::Text(s) => q.bind(s.clone()),
        DbValue::Date(s) => q.bind(NaiveDate::from_str(s).map_err(|_| bad("date", s))?),
        DbValue::Time(s) => q.bind(NaiveTime::from_str(s).map_err(|_| bad("time", s))?),
        DbValue::Timestamp(s) => match DateTime::parse_from_rfc3339(s) {
            Ok(t) => q.bind(t.with_timezone(&Utc)),
            Err(_) => q.bind(NaiveDateTime::from_str(s).map_err(|_| bad("timestamp", s))?),
        },
        DbValue::Uuid(s) => q.bind(Uuid::parse_str(s).map_err(|_| bad("uuid", s))?),
        DbValue::Array(_) => {
            return Err(DbError::Unsupported(
                "array parameters (use ARRAY[...] / string_to_array in SQL)".into(),
            ));
        }
    })
}

/// Decode a binary `numeric` into its exact decimal string.
pub fn decode_numeric(b: &[u8]) -> Option<String> {
    let i16at =
        |o: usize| -> Option<i16> { Some(i16::from_be_bytes(b.get(o..o + 2)?.try_into().ok()?)) };
    let ndigits = usize::try_from(i16at(0)?).ok()?;
    let weight = i32::from(i16at(2)?);
    let sign = u16::from_be_bytes(b.get(4..6)?.try_into().ok()?);
    let dscale = usize::try_from(i16at(6)?).ok()?;
    match sign {
        0xC000 => return Some("NaN".into()),
        0xD000 => return Some("Infinity".into()),
        0xF000 => return Some("-Infinity".into()),
        _ => {}
    }
    let digit = |idx: i32| -> Option<u16> {
        if idx < 0 || idx as usize >= ndigits {
            return Some(0);
        }
        let o = 8 + idx as usize * 2;
        Some(u16::from_be_bytes(b.get(o..o + 2)?.try_into().ok()?))
    };
    let mut s = String::new();
    if sign == 0x4000 {
        s.push('-');
    }
    if weight < 0 {
        s.push('0');
    } else {
        for g in 0..=weight {
            let d = digit(g)?;
            if g == 0 {
                s.push_str(&d.to_string());
            } else {
                s.push_str(&format!("{d:04}"));
            }
        }
    }
    if dscale > 0 {
        s.push('.');
        let mut frac = String::new();
        let mut g = weight + 1;
        while frac.len() < dscale {
            frac.push_str(&format!("{:04}", digit(g)?));
            g += 1;
        }
        frac.truncate(dscale);
        s.push_str(&frac);
    }
    Some(s)
}

macro_rules! array_of {
    ($row:expr, $i:expr, $t:ty, $f:expr) => {
        $row.try_get::<Vec<Option<$t>>, _>($i)
            .ok()
            .map(|v| DbValue::Array(v.into_iter().map(|x| x.map_or(DbValue::Null, $f)).collect()))
    };
}

fn decode(row: &PgRow) -> Vec<DbValue> {
    (0..row.len()).map(|i| decode_cell(row, i)).collect()
}

fn decode_cell(row: &PgRow, i: usize) -> DbValue {
    let Ok(raw) = row.try_get_raw(i) else {
        return DbValue::Null;
    };
    if raw.is_null() {
        return DbValue::Null;
    }
    let name = raw.type_info().name().to_owned();
    let fallback = |raw: sqlx::postgres::PgValueRef<'_>| match raw.as_bytes() {
        Ok(b) => match std::str::from_utf8(b) {
            Ok(s) => DbValue::Text(s.to_owned()),
            Err(_) => DbValue::Bytes(b.to_vec()),
        },
        Err(_) => DbValue::Null,
    };
    let v = match name.as_str() {
        "BOOL" => row.try_get::<bool, _>(i).ok().map(DbValue::Bool),
        "INT2" => row
            .try_get::<i16, _>(i)
            .ok()
            .map(|v| DbValue::Int(v.into())),
        "INT4" => row
            .try_get::<i32, _>(i)
            .ok()
            .map(|v| DbValue::Int(v.into())),
        "INT8" => row.try_get::<i64, _>(i).ok().map(DbValue::Int),
        "OID" => row
            .try_get::<sqlx::postgres::types::Oid, _>(i)
            .ok()
            .map(|v| DbValue::Int(v.0.into())),
        "FLOAT4" => row
            .try_get::<f32, _>(i)
            .ok()
            .map(|v| DbValue::Float(v.into())),
        "FLOAT8" => row.try_get::<f64, _>(i).ok().map(DbValue::Float),
        "NUMERIC" => raw
            .as_bytes()
            .ok()
            .and_then(decode_numeric)
            .map(DbValue::Decimal),
        "TEXT" | "VARCHAR" | "BPCHAR" | "NAME" | "\"CHAR\"" | "CITEXT" | "XML" => {
            row.try_get::<String, _>(i).ok().map(DbValue::Text)
        }
        "BYTEA" => row.try_get::<Vec<u8>, _>(i).ok().map(DbValue::Bytes),
        "JSON" | "JSONB" => row.try_get::<JsonValue, _>(i).ok().map(DbValue::Json),
        "UUID" => row
            .try_get::<Uuid, _>(i)
            .ok()
            .map(|u| DbValue::Uuid(u.to_string())),
        "DATE" => row
            .try_get::<NaiveDate, _>(i)
            .ok()
            .map(|d| DbValue::Date(d.format("%Y-%m-%d").to_string())),
        "TIME" => row
            .try_get::<NaiveTime, _>(i)
            .ok()
            .map(|t| DbValue::Time(t.format("%H:%M:%S%.f").to_string())),
        "TIMESTAMP" => row
            .try_get::<NaiveDateTime, _>(i)
            .ok()
            .map(|t| DbValue::Timestamp(t.format("%Y-%m-%dT%H:%M:%S%.f").to_string())),
        "TIMESTAMPTZ" => row
            .try_get::<DateTime<Utc>, _>(i)
            .ok()
            .map(|t| DbValue::Timestamp(t.format("%Y-%m-%dT%H:%M:%S%.fZ").to_string())),
        "MONEY" => raw
            .as_bytes()
            .ok()
            .and_then(|b| b.try_into().ok())
            .map(|b: [u8; 8]| {
                let c = i64::from_be_bytes(b);
                DbValue::Decimal(format!(
                    "{}{}.{:02}",
                    if c < 0 { "-" } else { "" },
                    c.abs() / 100,
                    c.abs() % 100
                ))
            }),
        "INTERVAL" => raw.as_bytes().ok().filter(|b| b.len() == 16).map(|b| {
            let us = i64::from_be_bytes(b[0..8].try_into().unwrap_or([0; 8]));
            let days = i32::from_be_bytes(b[8..12].try_into().unwrap_or([0; 4]));
            let months = i32::from_be_bytes(b[12..16].try_into().unwrap_or([0; 4]));
            DbValue::Text(format!("P{months}M{days}DT{}S", us as f64 / 1e6))
        }),
        "BOOL[]" => array_of!(row, i, bool, DbValue::Bool),
        "INT2[]" => array_of!(row, i, i16, |x| DbValue::Int(x.into())),
        "INT4[]" => array_of!(row, i, i32, |x| DbValue::Int(x.into())),
        "INT8[]" => array_of!(row, i, i64, DbValue::Int),
        "FLOAT4[]" => array_of!(row, i, f32, |x| DbValue::Float(x.into())),
        "FLOAT8[]" => array_of!(row, i, f64, DbValue::Float),
        "TEXT[]" | "VARCHAR[]" | "BPCHAR[]" | "NAME[]" => array_of!(row, i, String, DbValue::Text),
        "UUID[]" => array_of!(row, i, Uuid, |u| DbValue::Uuid(u.to_string())),
        _ => None,
    };
    v.unwrap_or_else(|| fallback(raw))
}

sqlx_conn! {
    conn = PgConnection,
    query = Q<'_>,
    affected = |r: &sqlx::postgres::PgQueryResult| r.rows_affected()
}

struct Conn {
    inner: SqlxConn,
}

impl DbDriver for PostgresDriver {
    fn kind(&self) -> &'static str {
        "postgres"
    }

    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
        Box::pin(async move {
            let opts = build_options(spec)?;
            let mut conn = PgConnection::connect_with(&opts)
                .await
                .map_err(|e| DbError::Connect(e.to_string()))?;
            let pid: i32 = sqlx::query_scalar("SELECT pg_backend_pid()")
                .fetch_one(&mut conn)
                .await
                .map_err(|e| DbError::Connect(e.to_string()))?;
            let cancel: CancelFn = Arc::new(move || {
                // `options` carries the read-only flag etc.; the side connection only cancels.
                let opts = opts.clone();
                Box::pin(async move {
                    let mut c = tokio::time::timeout(
                        Duration::from_secs(5),
                        PgConnection::connect_with(&opts),
                    )
                    .await
                    .map_err(|_| DbError::Connect("cancel connection timed out".into()))?
                    .map_err(|e| DbError::Connect(e.to_string()))?;
                    sqlx::query("SELECT pg_cancel_backend($1)")
                        .bind(pid)
                        .execute(&mut c)
                        .await
                        .map_err(|e| DbError::Query(e.to_string()))?;
                    let _ = c.close().await;
                    Ok(())
                })
            });
            Ok(Box::new(Conn {
                inner: SqlxConn::new(conn, cancel),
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
        Box::pin(self.inner.start(sql, params))
    }
    fn execute<'a>(&'a self, sql: &'a str, params: &'a [DbValue]) -> BoxFuture<'a, DbResult<u64>> {
        Box::pin(self.inner.run_execute(sql, params))
    }
    fn schema<'a>(&'a self) -> BoxFuture<'a, DbResult<SchemaInfo>> {
        Box::pin(async move {
            let q = crate::schema::queries(Dialect::Postgres)
                .ok_or_else(|| DbError::Unsupported("schema".into()))?;
            let dbs = self.inner.rows(q.databases).await?;
            let cols = self.inner.rows(q.columns).await?;
            let idx = self.inner.rows(q.indexes).await?;
            Ok(crate::schema::build(&dbs, &cols, &idx))
        })
    }
    fn cancel<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        (self.inner.cancel)()
    }
    fn ping<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(async move { self.inner.run_execute("SELECT 1", &[]).await.map(|_| ()) })
    }
    fn close<'a>(&'a self) -> BoxFuture<'a, DbResult<()>> {
        Box::pin(self.inner.close_conn())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::TlsSpec;

    fn spec() -> ConnectionSpec {
        let mut s = ConnectionSpec::new("postgres");
        s.host = Some("db.example.com".into());
        s.port = Some(6543);
        s.database = Some("app".into());
        s.user = Some("alice".into());
        s.password = Some("pw".into());
        s
    }

    #[test]
    fn options_from_fields_are_read_only_by_default() {
        let o = build_options(&spec()).unwrap();
        assert_eq!(o.get_host(), "db.example.com");
        assert_eq!(o.get_port(), 6543);
        assert_eq!(o.get_database(), Some("app"));
        assert_eq!(o.get_username(), "alice");
        assert!(
            o.get_options()
                .unwrap()
                .contains("default_transaction_read_only=on")
        );
        let mut s = spec();
        s.allow_writes = true;
        assert!(build_options(&s).unwrap().get_options().is_none());
    }

    #[test]
    fn options_from_url_and_options_map() {
        let mut s = ConnectionSpec::new("postgres");
        s.url = Some("postgres://bob:secret@h1:5000/db1".into());
        s.options.insert("application_name".into(), "rigel".into());
        s.options.insert("search_path".into(), "app".into());
        let o = build_options(&s).unwrap();
        assert_eq!(o.get_host(), "h1");
        assert_eq!(o.get_port(), 5000);
        assert_eq!(o.get_application_name(), Some("rigel"));
        assert!(o.get_options().unwrap().contains("search_path=app"));
        s.url = Some("not a url".into());
        assert!(build_options(&s).is_err());
    }

    #[test]
    fn tls_modes_map() {
        for (v, m) in [
            (TlsVerify::Disable, PgSslMode::Disable),
            (TlsVerify::None, PgSslMode::Require),
            (TlsVerify::Ca, PgSslMode::VerifyCa),
            (TlsVerify::Full, PgSslMode::VerifyFull),
        ] {
            let mut s = spec();
            s.tls = Some(TlsSpec {
                verify: v,
                ca: None,
                cert: None,
                key: None,
            });
            assert_eq!(
                format!("{:?}", build_options(&s).unwrap().get_ssl_mode()),
                format!("{m:?}")
            );
        }
    }

    #[test]
    fn numeric_binary_decoding() {
        // 12345.6789: ndigits=3 weight=1 sign=0 dscale=4 digits [1, 2345, 6789]
        let b = [0, 3, 0, 1, 0, 0, 0, 4, 0, 1, 9, 41, 26, 133];
        assert_eq!(decode_numeric(&b).unwrap(), "12345.6789");
        // -0.05: ndigits=1 weight=-1 sign=0x4000 dscale=2 digits [500]
        let b = [0, 1, 0xFF, 0xFF, 0x40, 0, 0, 2, 1, 244];
        assert_eq!(decode_numeric(&b).unwrap(), "-0.05");
        // 0 with dscale 2
        let b = [0, 0, 0, 0, 0, 0, 0, 2];
        assert_eq!(decode_numeric(&b).unwrap(), "0.00");
        // 10000: ndigits=1 weight=1 digits [1] -> "1" + "0000"
        let b = [0, 1, 0, 1, 0, 0, 0, 0, 0, 1];
        assert_eq!(decode_numeric(&b).unwrap(), "10000");
        assert_eq!(decode_numeric(&[0, 0, 0, 0, 0xC0, 0, 0, 0]).unwrap(), "NaN");
    }
}

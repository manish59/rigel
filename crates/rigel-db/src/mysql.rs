//! MySQL / MariaDB driver (sqlx, rustls).
//!
//! With writes off the session runs `SET SESSION TRANSACTION READ ONLY`. Cancellation
//! opens a second connection and issues `KILL QUERY <connection id>`.

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use sqlx::mysql::{MySqlArguments, MySqlConnectOptions, MySqlRow, MySqlSslMode};
use sqlx::query::Query;
use sqlx::types::JsonValue;
use sqlx::types::chrono::{DateTime, NaiveDate, NaiveDateTime, NaiveTime, Utc};
use sqlx::{Connection, MySql, MySqlConnection, Row, TypeInfo, ValueRef};

use crate::classify::Dialect;
use crate::config::{ConnectionSpec, TlsVerify};
use crate::core::{
    BoxFuture, DbConnection, DbDriver, DbError, DbResult, DbValue, QueryOptions, RowStream,
    SchemaInfo,
};
use crate::sqlx_common::{CancelFn, sqlx_conn};

/// The MySQL / MariaDB driver.
pub struct MySqlDriver;

type Q<'q> = Query<'q, MySql, MySqlArguments>;

/// Build connection options from a resolved spec (public for unit tests).
pub fn build_options(spec: &ConnectionSpec) -> DbResult<MySqlConnectOptions> {
    let mut o = match &spec.url {
        Some(u) => MySqlConnectOptions::from_str(u)
            .map_err(|e| DbError::Config(format!("connection string: {e}")))?,
        None => {
            let mut o = MySqlConnectOptions::new();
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
    if let Some(cs) = spec.options.get("charset") {
        o = o.charset(cs);
    }
    if let Some(tz) = spec.options.get("timezone") {
        o = o.timezone(Some(tz.clone()));
    }
    if let Some(t) = &spec.tls {
        o = o.ssl_mode(match t.verify {
            TlsVerify::Disable => MySqlSslMode::Disabled,
            TlsVerify::None => MySqlSslMode::Required,
            TlsVerify::Ca => MySqlSslMode::VerifyCa,
            TlsVerify::Full => MySqlSslMode::VerifyIdentity,
        });
        if let Some(ca) = &t.ca {
            o = o.ssl_ca(ca);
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

/// Bind one parameter. MySQL sends each value with its own type, so the statement's type is not needed.
fn bind<'q>(q: Q<'q>, v: &DbValue, _ty: Option<&sqlx::mysql::MySqlTypeInfo>) -> DbResult<Q<'q>> {
    let bad = |what: &str, s: &str| DbError::Query(format!("invalid {what} parameter `{s}`"));
    Ok(match v {
        DbValue::Null => q.bind(None::<String>),
        DbValue::Bool(b) => q.bind(*b),
        DbValue::Int(i) => q.bind(*i),
        DbValue::UInt(u) => q.bind(*u),
        DbValue::Float(f) => q.bind(*f),
        DbValue::Bytes(b) => q.bind(b.clone()),
        DbValue::Json(j) => q.bind(j.clone()),
        DbValue::Decimal(s) | DbValue::Text(s) | DbValue::Uuid(s) => q.bind(s.clone()),
        DbValue::Date(s) => q.bind(NaiveDate::from_str(s).map_err(|_| bad("date", s))?),
        DbValue::Time(s) => q.bind(NaiveTime::from_str(s).map_err(|_| bad("time", s))?),
        DbValue::Timestamp(s) => match DateTime::parse_from_rfc3339(s) {
            Ok(t) => q.bind(t.with_timezone(&Utc)),
            Err(_) => q.bind(NaiveDateTime::from_str(s).map_err(|_| bad("timestamp", s))?),
        },
        DbValue::Array(_) => return Err(DbError::Unsupported("array parameters in MySQL".into())),
    })
}

fn decode(row: &MySqlRow) -> Vec<DbValue> {
    (0..row.len()).map(|i| decode_cell(row, i)).collect()
}

fn decode_cell(row: &MySqlRow, i: usize) -> DbValue {
    let Ok(raw) = row.try_get_raw(i) else {
        return DbValue::Null;
    };
    if raw.is_null() {
        return DbValue::Null;
    }
    let name = raw.type_info().name().to_owned();
    let int = |v: i64| Some(DbValue::Int(v));
    let v = match name.as_str() {
        "BOOLEAN" => row.try_get::<bool, _>(i).ok().map(DbValue::Bool),
        "TINYINT" => row.try_get::<i8, _>(i).ok().and_then(|v| int(v.into())),
        "SMALLINT" => row.try_get::<i16, _>(i).ok().and_then(|v| int(v.into())),
        "MEDIUMINT" | "INT" => row.try_get::<i32, _>(i).ok().and_then(|v| int(v.into())),
        "BIGINT" => row.try_get::<i64, _>(i).ok().and_then(int),
        "TINYINT UNSIGNED" => row.try_get::<u8, _>(i).ok().and_then(|v| int(v.into())),
        "SMALLINT UNSIGNED" | "YEAR" => row.try_get::<u16, _>(i).ok().and_then(|v| int(v.into())),
        "MEDIUMINT UNSIGNED" | "INT UNSIGNED" => {
            row.try_get::<u32, _>(i).ok().and_then(|v| int(v.into()))
        }
        "BIGINT UNSIGNED" => row
            .try_get::<u64, _>(i)
            .ok()
            .map(|v| i64::try_from(v).map_or(DbValue::UInt(v), DbValue::Int)),
        "FLOAT" => row
            .try_get::<f32, _>(i)
            .ok()
            .map(|v| DbValue::Float(v.into())),
        "DOUBLE" => row.try_get::<f64, _>(i).ok().map(DbValue::Float),
        "DECIMAL" | "NEWDECIMAL" => row
            .try_get_unchecked::<String, _>(i)
            .ok()
            .map(DbValue::Decimal),
        "JSON" => row.try_get::<JsonValue, _>(i).ok().map(DbValue::Json),
        "DATE" => row
            .try_get::<NaiveDate, _>(i)
            .ok()
            .map(|d| DbValue::Date(d.format("%Y-%m-%d").to_string())),
        "TIME" => row
            .try_get::<NaiveTime, _>(i)
            .ok()
            .map(|t| DbValue::Time(t.format("%H:%M:%S%.f").to_string())),
        "DATETIME" => row
            .try_get::<NaiveDateTime, _>(i)
            .ok()
            .map(|t| DbValue::Timestamp(t.format("%Y-%m-%dT%H:%M:%S%.f").to_string())),
        "TIMESTAMP" => row
            .try_get::<DateTime<Utc>, _>(i)
            .ok()
            .map(|t| DbValue::Timestamp(t.format("%Y-%m-%dT%H:%M:%S%.fZ").to_string())),
        "BIT" => row
            .try_get_unchecked::<Vec<u8>, _>(i)
            .ok()
            .filter(|b| b.len() <= 8)
            .map(|b| DbValue::Int(b.iter().fold(0i64, |a, x| (a << 8) | i64::from(*x)))),
        // MySQL 8 reports many text columns (information_schema names among them) with
        // the binary collation: show them as text when the bytes read as text.
        "BLOB" | "TINYBLOB" | "MEDIUMBLOB" | "LONGBLOB" | "BINARY" | "VARBINARY" => {
            row.try_get::<Vec<u8>, _>(i).ok().map(bytes_or_text)
        }
        _ => row.try_get::<String, _>(i).ok().map(DbValue::Text),
    };
    v.unwrap_or_else(|| match row.try_get_unchecked::<String, _>(i) {
        Ok(s) => DbValue::Text(s),
        Err(_) => row
            .try_get_unchecked::<Vec<u8>, _>(i)
            .map_or(DbValue::Null, bytes_or_text),
    })
}

/// Bytes that are valid UTF-8 text (no control characters but tab and line breaks) become
/// `Text`; anything else stays `Bytes` and shows as hex.
fn bytes_or_text(b: Vec<u8>) -> DbValue {
    match String::from_utf8(b) {
        Ok(s)
            if !s
                .chars()
                .any(|c| c.is_control() && !matches!(c, '\t' | '\n' | '\r')) =>
        {
            DbValue::Text(s)
        }
        Ok(s) => DbValue::Bytes(s.into_bytes()),
        Err(e) => DbValue::Bytes(e.into_bytes()),
    }
}

sqlx_conn! {
    conn = MySqlConnection,
    query = Q<'_>,
    affected = |r: &sqlx::mysql::MySqlQueryResult| r.rows_affected()
}

struct Conn {
    inner: SqlxConn,
}

impl DbDriver for MySqlDriver {
    fn kind(&self) -> &'static str {
        "mysql"
    }

    fn connect<'a>(
        &'a self,
        spec: &'a ConnectionSpec,
    ) -> BoxFuture<'a, DbResult<Box<dyn DbConnection>>> {
        Box::pin(async move {
            let opts = build_options(spec)?;
            let mut conn = MySqlConnection::connect_with(&opts)
                .await
                .map_err(|e| DbError::Connect(e.to_string()))?;
            if !spec.allow_writes {
                sqlx::query("SET SESSION TRANSACTION READ ONLY")
                    .execute(&mut conn)
                    .await
                    .map_err(|e| DbError::Connect(format!("cannot set read-only session: {e}")))?;
            }
            let id: u64 = sqlx::query_scalar("SELECT CONNECTION_ID()")
                .fetch_one(&mut conn)
                .await
                .map_err(|e| DbError::Connect(e.to_string()))?;
            let cancel: CancelFn = Arc::new(move || {
                let opts = opts.clone();
                Box::pin(async move {
                    let mut c = tokio::time::timeout(
                        Duration::from_secs(5),
                        MySqlConnection::connect_with(&opts),
                    )
                    .await
                    .map_err(|_| DbError::Connect("cancel connection timed out".into()))?
                    .map_err(|e| DbError::Connect(e.to_string()))?;
                    sqlx::query(sqlx::AssertSqlSafe(format!("KILL QUERY {id}")))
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
            let q = crate::schema::queries(Dialect::MySql)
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

    #[test]
    fn binary_columns_holding_text_show_as_text() {
        // `rigel` as information_schema.TABLE_SCHEMA returns it on MySQL 8.
        assert_eq!(
            bytes_or_text(b"rigel".to_vec()),
            DbValue::Text("rigel".into())
        );
        assert_eq!(
            bytes_or_text("café\tok\n".as_bytes().to_vec()),
            DbValue::Text("café\tok\n".into())
        );
        // Real binary data keeps its bytes (shown as hex).
        let png = vec![0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a];
        assert_eq!(bytes_or_text(png.clone()), DbValue::Bytes(png));
        assert_eq!(
            bytes_or_text(vec![0xff, 0xfe, 0x00]),
            DbValue::Bytes(vec![0xff, 0xfe, 0x00])
        );
        // Valid UTF-8 with NUL / control bytes is still binary.
        assert_eq!(
            bytes_or_text(vec![0x00, 0x01, 0x02]),
            DbValue::Bytes(vec![0x00, 0x01, 0x02])
        );
        assert_eq!(bytes_or_text(Vec::new()), DbValue::Text(String::new()));
    }

    #[test]
    fn options_from_fields() {
        let mut s = ConnectionSpec::new("mysql");
        s.host = Some("m.example.com".into());
        s.port = Some(3307);
        s.database = Some("shop".into());
        s.user = Some("root".into());
        s.password = Some("pw".into());
        s.options.insert("charset".into(), "utf8mb4".into());
        let o = build_options(&s).unwrap();
        assert_eq!(o.get_host(), "m.example.com");
        assert_eq!(o.get_port(), 3307);
        assert_eq!(o.get_database(), Some("shop"));
        assert_eq!(o.get_username(), "root");
        assert_eq!(o.get_charset(), "utf8mb4");
    }

    #[test]
    fn options_from_url_and_tls() {
        let mut s = ConnectionSpec::new("mysql");
        s.url = Some("mysql://u:p@h:3999/d".into());
        let o = build_options(&s).unwrap();
        assert_eq!((o.get_host(), o.get_port()), ("h", 3999));
        for (v, m) in [
            (TlsVerify::Disable, MySqlSslMode::Disabled),
            (TlsVerify::None, MySqlSslMode::Required),
            (TlsVerify::Ca, MySqlSslMode::VerifyCa),
            (TlsVerify::Full, MySqlSslMode::VerifyIdentity),
        ] {
            s.tls = Some(TlsSpec {
                verify: v,
                ca: Some("/ca.pem".into()),
                cert: None,
                key: None,
            });
            assert_eq!(
                format!("{:?}", build_options(&s).unwrap().get_ssl_mode()),
                format!("{m:?}")
            );
        }
        s.url = Some("::bad".into());
        assert!(build_options(&s).is_err());
    }
}

//! PostgreSQL driver (sqlx, rustls).
//!
//! With writes off the session starts with `default_transaction_read_only = on`
//! (a startup parameter). Cancellation opens a second connection and calls
//! `pg_cancel_backend(<backend pid>)`.

use std::str::FromStr;
use std::sync::Arc;
use std::time::Duration;

use sqlx::postgres::{PgArguments, PgConnectOptions, PgRow, PgSslMode, PgTypeInfo, PgTypeKind};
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

/// Bind one parameter. `ty` is the type Postgres gave the parameter when the statement was
/// prepared; the statement is cached by its text, so the value must be encoded as that type
/// (an `i64` sent for an `int4` placeholder is rejected, and one sent for a `numeric`
/// placeholder is read as a wrong number). Without a known type the value's own type is used.
fn bind<'q>(q: Q<'q>, v: &DbValue, ty: Option<&PgTypeInfo>) -> DbResult<Q<'q>> {
    match ty {
        Some(t) if !matches!(v, DbValue::Null) => bind_as(q, v, t),
        _ => bind_native(q, v),
    }
}

/// The value as text, for coercion (`None` for null, bytes and arrays).
fn scalar_text(v: &DbValue) -> Option<String> {
    match v {
        DbValue::Text(s)
        | DbValue::Decimal(s)
        | DbValue::Date(s)
        | DbValue::Time(s)
        | DbValue::Timestamp(s)
        | DbValue::Uuid(s) => Some(s.clone()),
        DbValue::Int(i) => Some(i.to_string()),
        DbValue::UInt(u) => Some(u.to_string()),
        DbValue::Float(f) => Some(f.to_string()),
        DbValue::Bool(b) => Some(b.to_string()),
        DbValue::Json(serde_json::Value::String(s)) => Some(s.clone()),
        DbValue::Json(j) => Some(j.to_string()),
        DbValue::Null | DbValue::Bytes(_) | DbValue::Array(_) => None,
    }
}

fn mismatch(v: &DbValue, ty: &str) -> DbError {
    DbError::Query(format!(
        "parameter `{}` cannot be sent as {ty}; pass a matching value or cast the placeholder in the SQL (for example `$1::text`)",
        v.display()
    ))
}

fn int_of(v: &DbValue, ty: &str) -> DbResult<i64> {
    let r = match v {
        DbValue::Int(i) => Some(*i),
        DbValue::UInt(u) => i64::try_from(*u).ok(),
        // Whole floats only; the range check is the `as` round trip.
        DbValue::Float(f) if f.fract() == 0.0 && (*f as i64) as f64 == *f => Some(*f as i64),
        DbValue::Float(_) => None,
        _ => scalar_text(v).and_then(|s| s.trim().parse::<i64>().ok()),
    };
    r.ok_or_else(|| mismatch(v, ty))
}

fn narrow<T: TryFrom<i64>>(i: i64, v: &DbValue, ty: &str) -> DbResult<T> {
    T::try_from(i).map_err(|_| mismatch(v, ty))
}

fn float_of(v: &DbValue, ty: &str) -> DbResult<f64> {
    let r = match v {
        DbValue::Int(i) => Some(*i as f64),
        DbValue::UInt(u) => Some(*u as f64),
        DbValue::Float(f) => Some(*f),
        _ => scalar_text(v).and_then(|s| s.trim().parse::<f64>().ok()),
    };
    r.ok_or_else(|| mismatch(v, ty))
}

fn bool_of(v: &DbValue, ty: &str) -> DbResult<bool> {
    let r = match v {
        DbValue::Bool(b) => Some(*b),
        DbValue::Int(0) | DbValue::UInt(0) => Some(false),
        DbValue::Int(1) | DbValue::UInt(1) => Some(true),
        _ => match scalar_text(v)
            .map(|s| s.trim().to_ascii_lowercase())
            .as_deref()
        {
            Some("true" | "t" | "yes" | "y" | "on" | "1") => Some(true),
            Some("false" | "f" | "no" | "n" | "off" | "0") => Some(false),
            _ => None,
        },
    };
    r.ok_or_else(|| mismatch(v, ty))
}

fn naive_ts(s: &str) -> Option<NaiveDateTime> {
    let s = s.trim();
    DateTime::parse_from_rfc3339(s)
        .map(|t| t.naive_utc())
        .ok()
        .or_else(|| NaiveDateTime::from_str(s).ok())
        .or_else(|| NaiveDateTime::parse_from_str(s, "%Y-%m-%d %H:%M:%S%.f").ok())
        .or_else(|| {
            NaiveDate::from_str(s)
                .ok()
                .and_then(|d| d.and_hms_opt(0, 0, 0))
        })
}

fn json_of(v: &DbValue) -> JsonValue {
    match v {
        DbValue::Json(j) => j.clone(),
        DbValue::Int(i) => JsonValue::from(*i),
        DbValue::UInt(u) => JsonValue::from(*u),
        DbValue::Float(f) => JsonValue::from(*f),
        DbValue::Bool(b) => JsonValue::Bool(*b),
        // Text that is JSON is sent as that document; other text as a JSON string.
        _ => {
            let s = scalar_text(v).unwrap_or_default();
            serde_json::from_str(&s).unwrap_or(JsonValue::String(s))
        }
    }
}

/// Encode `v` as the parameter type `t` (see [`bind`]).
fn bind_as<'q>(q: Q<'q>, v: &DbValue, t: &PgTypeInfo) -> DbResult<Q<'q>> {
    let name = t.name();
    let text = || scalar_text(v).ok_or_else(|| mismatch(v, name));
    Ok(match name {
        "INT2" => q.bind(narrow::<i16>(int_of(v, name)?, v, name)?),
        "INT4" => q.bind(narrow::<i32>(int_of(v, name)?, v, name)?),
        "INT8" => q.bind(int_of(v, name)?),
        "OID" => q.bind(sqlx::postgres::types::Oid(narrow::<u32>(
            int_of(v, name)?,
            v,
            name,
        )?)),
        "FLOAT4" => q.bind(float_of(v, name)? as f32),
        "FLOAT8" => q.bind(float_of(v, name)?),
        "NUMERIC" => q.bind(PgNumeric(
            encode_numeric(&text()?).ok_or_else(|| mismatch(v, name))?,
        )),
        "BOOL" => q.bind(bool_of(v, name)?),
        "TEXT" | "VARCHAR" | "BPCHAR" | "NAME" | "CHAR" | "UNKNOWN" | "XML" | "CITEXT" => {
            q.bind(text()?)
        }
        "UUID" => q.bind(Uuid::parse_str(text()?.trim()).map_err(|_| mismatch(v, name))?),
        "DATE" => q.bind(NaiveDate::from_str(text()?.trim()).map_err(|_| mismatch(v, name))?),
        "TIME" => q.bind(NaiveTime::from_str(text()?.trim()).map_err(|_| mismatch(v, name))?),
        "TIMESTAMP" => q.bind(naive_ts(&text()?).ok_or_else(|| mismatch(v, name))?),
        "TIMESTAMPTZ" => {
            let s = text()?;
            let t = match DateTime::parse_from_rfc3339(s.trim()) {
                Ok(t) => t.with_timezone(&Utc),
                // A time without an offset is taken as UTC.
                Err(_) => naive_ts(&s).ok_or_else(|| mismatch(v, name))?.and_utc(),
            };
            q.bind(t)
        }
        // `json` is sent as text; `jsonb` with its version byte (sqlx's JsonValue encoding).
        "JSON" => q.bind(json_of(v).to_string()),
        "JSONB" => q.bind(json_of(v)),
        "BYTEA" => match v {
            DbValue::Bytes(b) => q.bind(b.clone()),
            _ => q.bind(text()?.into_bytes()),
        },
        // An enum's binary form is its label.
        _ if matches!(t.kind(), PgTypeKind::Enum(_)) => q.bind(text()?),
        _ => {
            return Err(DbError::Query(format!(
                "parameter `{}`: placeholders of type {name} are not supported; cast it in the SQL (for example `$1::text::{}`)",
                v.display(),
                name.to_ascii_lowercase()
            )));
        }
    })
}

/// A `numeric` parameter in Postgres' binary form (see [`encode_numeric`]).
struct PgNumeric(Vec<u8>);

impl sqlx::Type<Postgres> for PgNumeric {
    fn type_info() -> PgTypeInfo {
        PgTypeInfo::with_oid(sqlx::postgres::types::Oid(1700))
    }
}

impl sqlx::Encode<'_, Postgres> for PgNumeric {
    fn encode_by_ref(
        &self,
        buf: &mut sqlx::postgres::PgArgumentBuffer,
    ) -> Result<sqlx::encode::IsNull, sqlx::error::BoxDynError> {
        buf.extend_from_slice(&self.0);
        Ok(sqlx::encode::IsNull::No)
    }
}

/// Encode a decimal string (`-12.50`, `0.0005`, `NaN`) as a binary `numeric`: ndigits, weight,
/// sign, dscale, then base-10000 digits. `None` for anything else (exponents, infinity).
pub fn encode_numeric(s: &str) -> Option<Vec<u8>> {
    let s = s.trim();
    let mut out = Vec::with_capacity(16);
    let header = |out: &mut Vec<u8>, nd: i16, w: i16, sign: u16, ds: i16| {
        out.extend_from_slice(&nd.to_be_bytes());
        out.extend_from_slice(&w.to_be_bytes());
        out.extend_from_slice(&sign.to_be_bytes());
        out.extend_from_slice(&ds.to_be_bytes());
    };
    if s.eq_ignore_ascii_case("nan") {
        header(&mut out, 0, 0, 0xC000, 0);
        return Some(out);
    }
    let (neg, body) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let (int, frac) = body.split_once('.').unwrap_or((body, ""));
    let digits = |p: &str| p.bytes().all(|b| b.is_ascii_digit());
    if (int.is_empty() && frac.is_empty()) || !digits(int) || !digits(frac) {
        return None;
    }
    let int = int.trim_start_matches('0');
    let lead = (4 - int.len() % 4) % 4;
    let tail = (4 - frac.len() % 4) % 4;
    let mut all = String::with_capacity(lead + int.len() + frac.len() + tail);
    all.extend(std::iter::repeat_n('0', lead));
    all.push_str(int);
    all.push_str(frac);
    all.extend(std::iter::repeat_n('0', tail));
    let mut groups: Vec<i16> = all
        .as_bytes()
        .chunks(4)
        .map(|c| std::str::from_utf8(c).ok()?.parse().ok())
        .collect::<Option<_>>()?;
    let mut weight = i32::try_from((lead + int.len()) / 4).ok()? - 1;
    let first = groups.iter().position(|g| *g != 0).unwrap_or(groups.len());
    groups.drain(..first);
    weight -= i32::try_from(first).ok()?;
    while groups.last() == Some(&0) {
        groups.pop();
    }
    if groups.is_empty() {
        weight = 0;
    }
    let sign = if neg && !groups.is_empty() { 0x4000 } else { 0 };
    header(
        &mut out,
        i16::try_from(groups.len()).ok()?,
        i16::try_from(weight).ok()?,
        sign,
        i16::try_from(frac.len()).ok()?,
    );
    for g in groups {
        out.extend_from_slice(&g.to_be_bytes());
    }
    Some(out)
}

/// Bind with the value's own type (no prepared parameter type known).
fn bind_native<'q>(q: Q<'q>, v: &DbValue) -> DbResult<Q<'q>> {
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
    fn numeric_encoding_round_trips_through_the_decoder() {
        for (input, back) in [
            ("7.25", "7.25"),
            ("-12.50", "-12.50"),
            ("0.0005", "0.0005"),
            ("12345.6", "12345.6"),
            ("100000000", "100000000"),
            ("0", "0"),
            ("-0.0", "0.0"),
            ("+42", "42"),
            ("007", "7"),
            (".5", "0.5"),
            ("NaN", "NaN"),
        ] {
            let b = encode_numeric(input).unwrap_or_else(|| panic!("{input}"));
            assert_eq!(decode_numeric(&b).as_deref(), Some(back), "{input}");
        }
        for bad in ["", "-", "1e5", "inf", "1.2.3", "12a", " - 1"] {
            assert!(encode_numeric(bad).is_none(), "{bad:?}");
        }
        // 7.25 = [7, 2500] base 10000, weight 0, dscale 2.
        assert_eq!(
            encode_numeric("7.25").unwrap(),
            [0, 2, 0, 0, 0, 0, 0, 2, 0, 7, 0x09, 0xC4]
        );
    }

    #[test]
    fn parameter_coercion_follows_the_placeholder_type() {
        let v = DbValue::Text(" 42 ".into());
        assert_eq!(int_of(&v, "INT4").unwrap(), 42);
        assert!(int_of(&DbValue::Text("4.5".into()), "INT4").is_err());
        assert_eq!(int_of(&DbValue::Float(3.0), "INT4").unwrap(), 3);
        assert!(int_of(&DbValue::Float(3.5), "INT4").is_err());
        assert!(narrow::<i16>(70_000, &v, "INT2").is_err());
        assert_eq!(
            float_of(&DbValue::Text("2.5".into()), "FLOAT8").unwrap(),
            2.5
        );
        assert!(bool_of(&DbValue::Text("Yes".into()), "BOOL").unwrap());
        assert!(!bool_of(&DbValue::Int(0), "BOOL").unwrap());
        assert!(bool_of(&DbValue::Text("maybe".into()), "BOOL").is_err());
        assert_eq!(
            json_of(&DbValue::Text("{\"a\":1}".into())),
            serde_json::json!({"a": 1})
        );
        assert_eq!(json_of(&DbValue::Text("plain".into())), "plain");
        assert_eq!(
            naive_ts("2024-01-02 03:04:05").unwrap().to_string(),
            "2024-01-02 03:04:05"
        );
        assert_eq!(
            naive_ts("2024-01-02T03:04:05+02:00").unwrap().to_string(),
            "2024-01-02 01:04:05"
        );
        let e = int_of(&DbValue::Text("abc".into()), "INT4").unwrap_err();
        assert!(e.to_string().contains("cast"), "{e}");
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

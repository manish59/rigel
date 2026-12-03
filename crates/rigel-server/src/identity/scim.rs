//! SCIM 2.0 provisioning (`/scim/v2/Users`, `/Groups`) with one hashed bearer token per org.
//!
//! * every query is scoped by the org that the bearer token belongs to;
//! * users are created only for email domains the org has verified, and an existing
//!   account with the same email is a conflict (never adopted, never linked by email);
//! * deprovisioning removes the org membership and group memberships and revokes the
//!   user's sessions and API tokens;
//! * only groups with source `scim` are visible through this API.

use axum::Json;
use axum::body::Bytes;
use axum::extract::{FromRequestParts, Path, Query, State};
use axum::http::request::Parts;
use axum::http::{HeaderValue, StatusCode, header};
use axum::response::{IntoResponse, Response};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::Row;
use uuid::Uuid;

use super::groups;
use crate::app::{AuditSlot, Shared};
use crate::auth::{self, AuthCtx};
use crate::crypto;
use crate::error::{ApiResult, AppError};
use crate::rbac::{self, Action, OrgRole, ResourceRef};

const SCHEMA_USER: &str = "urn:ietf:params:scim:schemas:core:2.0:User";
const SCHEMA_GROUP: &str = "urn:ietf:params:scim:schemas:core:2.0:Group";
const SCHEMA_LIST: &str = "urn:ietf:params:scim:api:messages:2.0:ListResponse";
const SCHEMA_ERROR: &str = "urn:ietf:params:scim:api:messages:2.0:Error";
const SCHEMA_PATCH: &str = "urn:ietf:params:scim:api:messages:2.0:PatchOp";
const MAX_PAGE: i64 = 200;

/// A SCIM error response.
#[derive(Debug)]
pub struct ScimError {
    status: StatusCode,
    scim_type: Option<&'static str>,
    detail: String,
}

impl ScimError {
    fn new(status: StatusCode, scim_type: Option<&'static str>, detail: &str) -> Self {
        ScimError {
            status,
            scim_type,
            detail: detail.to_string(),
        }
    }
    fn invalid(detail: &str) -> Self {
        Self::new(StatusCode::BAD_REQUEST, Some("invalidValue"), detail)
    }
    fn not_found() -> Self {
        Self::new(StatusCode::NOT_FOUND, None, "resource not found")
    }
    fn conflict(detail: &str) -> Self {
        Self::new(StatusCode::CONFLICT, Some("uniqueness"), detail)
    }
}

impl From<sqlx::Error> for ScimError {
    fn from(e: sqlx::Error) -> Self {
        tracing::error!(error = %e, "scim database error");
        if let sqlx::Error::Database(d) = &e
            && d.is_unique_violation()
        {
            return ScimError::conflict("already exists");
        }
        ScimError::new(StatusCode::INTERNAL_SERVER_ERROR, None, "internal error")
    }
}

impl From<AppError> for ScimError {
    fn from(e: AppError) -> Self {
        match e {
            AppError::NotFound => ScimError::not_found(),
            AppError::Conflict(m) => ScimError::conflict(&m),
            AppError::BadRequest(m) => ScimError::invalid(&m),
            _ => ScimError::new(StatusCode::INTERNAL_SERVER_ERROR, None, "internal error"),
        }
    }
}

impl IntoResponse for ScimError {
    fn into_response(self) -> Response {
        let mut body = json!({
            "schemas": [SCHEMA_ERROR],
            "status": self.status.as_u16().to_string(),
            "detail": self.detail,
        });
        if let Some(t) = self.scim_type {
            body["scimType"] = json!(t);
        }
        scim_json(self.status, &body)
    }
}

type SResult<T> = Result<T, ScimError>;

fn scim_json(status: StatusCode, body: &Value) -> Response {
    let mut r = (status, body.to_string()).into_response();
    r.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/scim+json"),
    );
    r
}

/// The org a SCIM bearer token belongs to.
pub struct ScimOrg {
    org: Uuid,
}

impl FromRequestParts<Shared> for ScimOrg {
    type Rejection = ScimError;

    async fn from_request_parts(parts: &mut Parts, st: &Shared) -> Result<Self, ScimError> {
        let unauth = || ScimError::new(StatusCode::UNAUTHORIZED, None, "invalid bearer token");
        let tok = parts
            .headers
            .get(header::AUTHORIZATION)
            .and_then(|h| h.to_str().ok())
            .and_then(|s| s.strip_prefix("Bearer "))
            .filter(|t| t.starts_with("scim_"))
            .ok_or_else(unauth)?;
        let row = sqlx::query(
            "SELECT t.id, t.org_id, t.prefix FROM scim_tokens t
             LEFT JOIN org_scim s ON s.org_id = t.org_id
             WHERE t.token_hash = $1 AND (t.expires_at IS NULL OR t.expires_at > now())
               AND coalesce(s.enabled, true)",
        )
        .bind(crypto::sha256(tok))
        .fetch_optional(&st.db)
        .await?
        .ok_or_else(unauth)?;
        let id: Uuid = row.try_get("id")?;
        let org: Uuid = row.try_get("org_id")?;
        let prefix: String = row.try_get("prefix")?;
        sqlx::query(
            "UPDATE scim_tokens SET last_used_at = now()
             WHERE id = $1 AND (last_used_at IS NULL OR last_used_at < now() - interval '1 minute')",
        )
        .bind(id)
        .execute(&st.db)
        .await?;
        if let Some(slot) = parts.extensions.get::<AuditSlot>() {
            slot.update(|a| {
                a.chains = vec![org];
                a.actor = Some(format!("scim token {prefix}"));
            });
        }
        Ok(ScimOrg { org })
    }
}

fn audit(slot: &AuditSlot, action: &str, id: Uuid) {
    slot.update(|a| {
        a.force = true;
        a.action = Some(action.into());
        a.detail = Some(json!({ "scim_id": id }));
    });
}

// ------------------------------------------------------------ filters

/// `attr eq "value"` (the only filter form supported).
fn parse_filter(f: &str) -> SResult<(String, String)> {
    let bad = || {
        ScimError::new(
            StatusCode::BAD_REQUEST,
            Some("invalidFilter"),
            "unsupported filter: use `attr eq \"value\"`",
        )
    };
    let f = f.trim();
    let (attr, rest) = f.split_once(char::is_whitespace).ok_or_else(bad)?;
    let rest = rest.trim_start();
    let rest = rest
        .get(..2)
        .filter(|op| op.eq_ignore_ascii_case("eq"))
        .map(|_| rest[2..].trim())
        .ok_or_else(bad)?;
    let inner = rest
        .strip_prefix('"')
        .and_then(|r| r.strip_suffix('"'))
        .ok_or_else(bad)?;
    let mut val = String::new();
    let mut chars = inner.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => val.push(chars.next().ok_or_else(bad)?),
            '"' => return Err(bad()),
            c => val.push(c),
        }
    }
    Ok((attr.to_string(), val))
}

/// Pagination and filter query.
#[derive(Debug, Deserialize)]
pub struct ListQuery {
    filter: Option<String>,
    #[serde(rename = "startIndex")]
    start_index: Option<i64>,
    count: Option<i64>,
}

fn page(q: &ListQuery) -> (i64, i64) {
    let start = q.start_index.unwrap_or(1).max(1);
    let count = q.count.unwrap_or(100).clamp(0, MAX_PAGE);
    (start, count)
}

fn list_response(total: i64, start: i64, items: Vec<Value>) -> Response {
    scim_json(
        StatusCode::OK,
        &json!({
            "schemas": [SCHEMA_LIST],
            "totalResults": total,
            "startIndex": start,
            "itemsPerPage": items.len(),
            "Resources": items,
        }),
    )
}

// ------------------------------------------------------------ users

struct UserRow {
    id: Uuid,
    user_id: Uuid,
    user_name: String,
    external_id: Option<String>,
    active: bool,
    created_user: bool,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
    email: String,
    name: String,
}

const USER_SELECT: &str =
    "SELECT s.id, s.user_id, s.user_name, s.external_id, s.active, s.created_user,
        s.created_at, s.updated_at, u.email, u.name
    FROM scim_users s JOIN users u ON u.id = s.user_id";

fn user_row(r: &sqlx::postgres::PgRow) -> Result<UserRow, sqlx::Error> {
    Ok(UserRow {
        id: r.try_get("id")?,
        user_id: r.try_get("user_id")?,
        user_name: r.try_get("user_name")?,
        external_id: r.try_get("external_id")?,
        active: r.try_get("active")?,
        created_user: r.try_get("created_user")?,
        created_at: r.try_get("created_at")?,
        updated_at: r.try_get("updated_at")?,
        email: r.try_get("email")?,
        name: r.try_get("name")?,
    })
}

fn location(st: &Shared, kind: &str, id: Uuid) -> String {
    format!(
        "{}/scim/v2/{kind}/{id}",
        st.cfg.public_url.trim_end_matches('/')
    )
}

async fn user_json(st: &Shared, org: Uuid, u: &UserRow) -> SResult<Value> {
    let groups = sqlx::query(
        "SELECT g.id, g.name FROM org_group_members m JOIN org_groups g ON g.id = m.group_id
         WHERE g.org_id = $1 AND g.source = 'scim' AND m.user_id = $2",
    )
    .bind(org)
    .bind(u.user_id)
    .fetch_all(&st.db)
    .await?;
    let groups: Vec<Value> = groups
        .iter()
        .filter_map(|r| {
            Some(json!({
                "value": r.try_get::<Uuid, _>("id").ok()?,
                "display": r.try_get::<String, _>("name").ok()?,
            }))
        })
        .collect();
    let mut v = json!({
        "schemas": [SCHEMA_USER],
        "id": u.id,
        "userName": u.user_name,
        "name": { "formatted": u.name },
        "displayName": u.name,
        "emails": [{ "value": u.email, "primary": true }],
        "active": u.active,
        "groups": groups,
        "meta": {
            "resourceType": "User",
            "created": u.created_at,
            "lastModified": u.updated_at,
            "location": location(st, "Users", u.id),
        },
    });
    if let Some(e) = &u.external_id {
        v["externalId"] = json!(e);
    }
    Ok(v)
}

/// The writable attributes of a user.
struct UserState {
    user_name: String,
    external_id: Option<String>,
    display_name: Option<String>,
    email: Option<String>,
    active: bool,
}

fn as_bool(v: &Value) -> Option<bool> {
    match v {
        Value::Bool(b) => Some(*b),
        Value::String(s) if s.eq_ignore_ascii_case("true") => Some(true),
        Value::String(s) if s.eq_ignore_ascii_case("false") => Some(false),
        _ => None,
    }
}

fn name_from(v: &Value) -> Option<String> {
    if let Some(f) = v.get("formatted").and_then(Value::as_str) {
        return Some(f.to_string());
    }
    let g = v.get("givenName").and_then(Value::as_str).unwrap_or("");
    let f = v.get("familyName").and_then(Value::as_str).unwrap_or("");
    let n = format!("{g} {f}").trim().to_string();
    (!n.is_empty()).then_some(n)
}

fn email_from(v: &Value) -> Option<String> {
    let arr = v.as_array()?;
    let pick = arr
        .iter()
        .find(|e| e.get("primary").and_then(Value::as_bool) == Some(true))
        .or_else(|| arr.first())?;
    pick.get("value")
        .and_then(Value::as_str)
        .map(str::to_string)
}

/// Set one attribute on `s` (shared by PUT bodies, PATCH paths and PATCH object values).
fn set_attr(s: &mut UserState, key: &str, val: &Value) -> SResult<()> {
    let k = key.to_ascii_lowercase();
    match k.as_str() {
        "username" => {
            s.user_name = val
                .as_str()
                .ok_or_else(|| ScimError::invalid("userName must be a string"))?
                .to_string();
        }
        "externalid" => s.external_id = val.as_str().map(str::to_string),
        "displayname" | "name.formatted" => s.display_name = val.as_str().map(str::to_string),
        "name" => s.display_name = name_from(val).or_else(|| s.display_name.clone()),
        "name.givenname" | "name.familyname" => {
            // Kept simple: the display name is the formatted name.
        }
        "active" => {
            s.active =
                as_bool(val).ok_or_else(|| ScimError::invalid("active must be a boolean"))?;
        }
        _ if k.starts_with("emails") => {
            s.email = match val {
                Value::Array(_) => email_from(val),
                Value::String(e) => Some(e.clone()),
                _ => val.get("value").and_then(Value::as_str).map(str::to_string),
            };
        }
        _ => {}
    }
    Ok(())
}

fn state_from_body(b: &Value) -> SResult<UserState> {
    let user_name = b
        .get("userName")
        .and_then(Value::as_str)
        .filter(|s| !s.trim().is_empty() && s.len() <= 254)
        .ok_or_else(|| ScimError::invalid("userName is required"))?
        .to_string();
    let mut s = UserState {
        user_name,
        external_id: None,
        display_name: None,
        email: None,
        active: true,
    };
    if let Some(obj) = b.as_object() {
        for (k, v) in obj {
            if k != "userName" {
                set_attr(&mut s, k, v)?;
            }
        }
    }
    Ok(s)
}

async fn scim_default_role(st: &Shared, org: Uuid) -> SResult<OrgRole> {
    let r: Option<String> =
        sqlx::query_scalar("SELECT default_role FROM org_scim WHERE org_id = $1")
            .bind(org)
            .fetch_optional(&st.db)
            .await?;
    Ok(r.and_then(|s| OrgRole::parse(&s))
        .unwrap_or(OrgRole::Viewer))
}

/// Email for a user state, only for a domain the org has verified.
async fn resolve_email(st: &Shared, org: Uuid, s: &UserState) -> SResult<String> {
    let raw = s
        .email
        .clone()
        .or_else(|| s.user_name.contains('@').then(|| s.user_name.clone()))
        .ok_or_else(|| ScimError::invalid("an email address is required (emails or userName)"))?;
    let email =
        auth::normalize_email(&raw).map_err(|_| ScimError::invalid("invalid email address"))?;
    let domain = email.rsplit('@').next().unwrap_or_default();
    let ok: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM org_domains WHERE org_id = $1 AND domain = $2 AND verified_at IS NOT NULL",
    )
    .bind(org)
    .bind(domain)
    .fetch_optional(&st.db)
    .await?;
    if ok.is_none() {
        return Err(ScimError::invalid(
            "the email domain is not a verified domain of this organization",
        ));
    }
    Ok(email)
}

/// Remove access: membership, group memberships, sessions and tokens.
async fn deprovision(st: &Shared, org: Uuid, user: Uuid, created_user: bool) -> SResult<()> {
    let mut tx = st.db.begin().await?;
    sqlx::query("DELETE FROM org_group_members WHERE org_id = $1 AND user_id = $2")
        .bind(org)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM org_members WHERE org_id = $1 AND user_id = $2")
        .bind(org)
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM sessions WHERE user_id = $1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM api_tokens WHERE user_id = $1")
        .bind(user)
        .execute(&mut *tx)
        .await?;
    if created_user {
        sqlx::query(
            "UPDATE users SET disabled = true WHERE id = $1
             AND NOT EXISTS (SELECT 1 FROM org_members WHERE user_id = $1)",
        )
        .bind(user)
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    Ok(())
}

async fn reprovision(st: &Shared, org: Uuid, user: Uuid, created_user: bool) -> SResult<()> {
    let role = scim_default_role(st, org).await?;
    if created_user {
        sqlx::query("UPDATE users SET disabled = false WHERE id = $1")
            .bind(user)
            .execute(&st.db)
            .await?;
    }
    sqlx::query(
        "INSERT INTO org_members (org_id, user_id, role, source) VALUES ($1,$2,$3,'scim')
         ON CONFLICT DO NOTHING",
    )
    .bind(org)
    .bind(user)
    .bind(role.as_str())
    .execute(&st.db)
    .await?;
    Ok(())
}

async fn load_user(st: &Shared, org: Uuid, id: &str) -> SResult<UserRow> {
    let id: Uuid = id.parse().map_err(|_| ScimError::not_found())?;
    let r = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{USER_SELECT} WHERE s.org_id = $1 AND s.id = $2"
    )))
    .bind(org)
    .bind(id)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ScimError::not_found)?;
    Ok(user_row(&r)?)
}

/// `POST /Users`.
pub async fn create_user(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    ScimOrg { org }: ScimOrg,
    body: Bytes,
) -> SResult<Response> {
    let b: Value =
        serde_json::from_slice(&body).map_err(|_| ScimError::invalid("body is not valid JSON"))?;
    let s = state_from_body(&b)?;
    let email = resolve_email(&st, org, &s).await?;
    let dup: Option<i32> = sqlx::query_scalar(
        "SELECT 1 FROM scim_users WHERE org_id = $1 AND lower(user_name) = lower($2)",
    )
    .bind(org)
    .bind(&s.user_name)
    .fetch_optional(&st.db)
    .await?;
    if dup.is_some() {
        return Err(ScimError::conflict("userName already exists"));
    }
    let exists: Option<i32> = sqlx::query_scalar("SELECT 1 FROM users WHERE email = $1")
        .bind(&email)
        .fetch_optional(&st.db)
        .await?;
    if exists.is_some() {
        return Err(ScimError::conflict(
            "an account with this email already exists; accounts are never linked by email",
        ));
    }
    let uid = Uuid::new_v4();
    let sid = Uuid::new_v4();
    let name: String = s
        .display_name
        .clone()
        .unwrap_or_else(|| s.user_name.clone())
        .chars()
        .take(100)
        .collect();
    let role = scim_default_role(&st, org).await?;
    let mut tx = st.db.begin().await?;
    sqlx::query(
        "INSERT INTO users (id, email, name, email_verified, disabled) VALUES ($1,$2,$3,true,$4)",
    )
    .bind(uid)
    .bind(&email)
    .bind(&name)
    .bind(!s.active)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO scim_users (id, org_id, user_id, user_name, external_id, active, created_user)
         VALUES ($1,$2,$3,$4,$5,$6,true)",
    )
    .bind(sid)
    .bind(org)
    .bind(uid)
    .bind(&s.user_name)
    .bind(&s.external_id)
    .bind(s.active)
    .execute(&mut *tx)
    .await?;
    if s.active {
        sqlx::query(
            "INSERT INTO org_members (org_id, user_id, role, source) VALUES ($1,$2,$3,'scim')",
        )
        .bind(org)
        .bind(uid)
        .bind(role.as_str())
        .execute(&mut *tx)
        .await?;
    }
    tx.commit().await?;
    audit(&slot, "scim.user.create", sid);
    let u = load_user(&st, org, &sid.to_string()).await?;
    let mut resp = scim_json(StatusCode::CREATED, &user_json(&st, org, &u).await?);
    if let Ok(l) = HeaderValue::from_str(&location(&st, "Users", sid)) {
        resp.headers_mut().insert(header::LOCATION, l);
    }
    Ok(resp)
}

/// `GET /Users`.
pub async fn list_users(
    State(st): State<Shared>,
    ScimOrg { org }: ScimOrg,
    Query(q): Query<ListQuery>,
) -> SResult<Response> {
    let (start, count) = page(&q);
    let (clause, arg): (&str, Option<String>) = match &q.filter {
        None => ("", None),
        Some(f) => {
            let (attr, val) = parse_filter(f)?;
            match attr.to_ascii_lowercase().as_str() {
                "username" => (" AND lower(s.user_name) = lower($2)", Some(val)),
                "externalid" => (" AND s.external_id = $2", Some(val)),
                "emails.value" => (" AND u.email = lower($2)", Some(val)),
                _ => {
                    return Err(ScimError::new(
                        StatusCode::BAD_REQUEST,
                        Some("invalidFilter"),
                        "filterable attributes: userName, externalId, emails.value",
                    ));
                }
            }
        }
    };
    let bind_arg = arg.unwrap_or_default();
    let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT count(*) FROM scim_users s JOIN users u ON u.id = s.user_id
         WHERE s.org_id = $1{clause}{}",
        if clause.is_empty() {
            " AND $2 = $2"
        } else {
            ""
        }
    )))
    .bind(org)
    .bind(&bind_arg)
    .fetch_one(&st.db)
    .await?;
    let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{USER_SELECT} WHERE s.org_id = $1{clause}{} ORDER BY s.created_at, s.id LIMIT $3 OFFSET $4",
        if clause.is_empty() { " AND $2 = $2" } else { "" }
    )))
    .bind(org)
    .bind(&bind_arg)
    .bind(count)
    .bind(start - 1)
    .fetch_all(&st.db)
    .await?;
    let mut items = vec![];
    for r in &rows {
        items.push(user_json(&st, org, &user_row(r)?).await?);
    }
    Ok(list_response(total, start, items))
}

/// `GET /Users/{id}`.
pub async fn get_user(
    State(st): State<Shared>,
    ScimOrg { org }: ScimOrg,
    Path(id): Path<String>,
) -> SResult<Response> {
    let u = load_user(&st, org, &id).await?;
    Ok(scim_json(StatusCode::OK, &user_json(&st, org, &u).await?))
}

async fn persist_user(
    st: &Shared,
    slot: &AuditSlot,
    org: Uuid,
    cur: &UserRow,
    s: UserState,
    action: &str,
) -> SResult<Response> {
    let email = if s.email.is_some() || s.user_name != cur.user_name {
        // Re-validate whenever the identity attributes may have changed.
        let e = resolve_email(st, org, &s).await?;
        if e != cur.email {
            let taken: Option<i32> =
                sqlx::query_scalar("SELECT 1 FROM users WHERE email = $1 AND id <> $2")
                    .bind(&e)
                    .bind(cur.user_id)
                    .fetch_optional(&st.db)
                    .await?;
            if taken.is_some() {
                return Err(ScimError::conflict(
                    "email already belongs to another account",
                ));
            }
        }
        e
    } else {
        cur.email.clone()
    };
    let name: String = s
        .display_name
        .clone()
        .unwrap_or_else(|| cur.name.clone())
        .chars()
        .take(100)
        .collect();
    sqlx::query("UPDATE users SET email = $1, name = $2 WHERE id = $3")
        .bind(&email)
        .bind(&name)
        .bind(cur.user_id)
        .execute(&st.db)
        .await?;
    sqlx::query(
        "UPDATE scim_users SET user_name = $1, external_id = $2, active = $3, updated_at = now()
         WHERE id = $4 AND org_id = $5",
    )
    .bind(&s.user_name)
    .bind(&s.external_id)
    .bind(s.active)
    .bind(cur.id)
    .bind(org)
    .execute(&st.db)
    .await?;
    if cur.active && !s.active {
        deprovision(st, org, cur.user_id, cur.created_user).await?;
    } else if !cur.active && s.active {
        reprovision(st, org, cur.user_id, cur.created_user).await?;
    }
    audit(slot, action, cur.id);
    let u = load_user(st, org, &cur.id.to_string()).await?;
    Ok(scim_json(StatusCode::OK, &user_json(st, org, &u).await?))
}

/// `PUT /Users/{id}`.
pub async fn replace_user(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    ScimOrg { org }: ScimOrg,
    Path(id): Path<String>,
    body: Bytes,
) -> SResult<Response> {
    let cur = load_user(&st, org, &id).await?;
    let b: Value =
        serde_json::from_slice(&body).map_err(|_| ScimError::invalid("body is not valid JSON"))?;
    let s = state_from_body(&b)?;
    persist_user(&st, &slot, org, &cur, s, "scim.user.replace").await
}

/// Apply PATCH operations to `state` (users) using `set`.
fn patch_ops(body: &Value) -> SResult<&Vec<Value>> {
    let schemas_ok = body
        .get("schemas")
        .and_then(Value::as_array)
        .is_some_and(|a| a.iter().any(|s| s == SCHEMA_PATCH));
    if !schemas_ok {
        return Err(ScimError::invalid("missing PatchOp schema"));
    }
    body.get("Operations")
        .and_then(Value::as_array)
        .ok_or_else(|| ScimError::invalid("Operations is required"))
}

/// `PATCH /Users/{id}`.
pub async fn patch_user(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    ScimOrg { org }: ScimOrg,
    Path(id): Path<String>,
    body: Bytes,
) -> SResult<Response> {
    let cur = load_user(&st, org, &id).await?;
    let b: Value =
        serde_json::from_slice(&body).map_err(|_| ScimError::invalid("body is not valid JSON"))?;
    let mut s = UserState {
        user_name: cur.user_name.clone(),
        external_id: cur.external_id.clone(),
        display_name: None,
        email: None,
        active: cur.active,
    };
    for op in patch_ops(&b)? {
        let kind = op
            .get("op")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let path = op.get("path").and_then(Value::as_str);
        let val = op.get("value");
        match (kind.as_str(), path, val) {
            ("add" | "replace", Some(p), Some(v)) => set_attr(&mut s, p, v)?,
            ("add" | "replace", None, Some(Value::Object(o))) => {
                for (k, v) in o {
                    set_attr(&mut s, k, v)?;
                }
            }
            ("remove", Some(p), _) => match p.to_ascii_lowercase().as_str() {
                "externalid" => s.external_id = None,
                "displayname" | "name.formatted" => {}
                _ => return Err(ScimError::invalid("this attribute cannot be removed")),
            },
            _ => return Err(ScimError::invalid("unsupported patch operation")),
        }
    }
    persist_user(&st, &slot, org, &cur, s, "scim.user.patch").await
}

/// `DELETE /Users/{id}`: deprovision and forget the SCIM record.
pub async fn delete_user(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    ScimOrg { org }: ScimOrg,
    Path(id): Path<String>,
) -> SResult<StatusCode> {
    let cur = load_user(&st, org, &id).await?;
    deprovision(&st, org, cur.user_id, cur.created_user).await?;
    sqlx::query("DELETE FROM scim_users WHERE id = $1 AND org_id = $2")
        .bind(cur.id)
        .bind(org)
        .execute(&st.db)
        .await?;
    audit(&slot, "scim.user.delete", cur.id);
    Ok(StatusCode::NO_CONTENT)
}

// ------------------------------------------------------------ groups

async fn group_json(st: &Shared, org: Uuid, id: Uuid) -> SResult<Value> {
    let g = sqlx::query(
        "SELECT id, name, external_id FROM org_groups WHERE id = $1 AND org_id = $2 AND source = 'scim'",
    )
    .bind(id)
    .bind(org)
    .fetch_optional(&st.db)
    .await?
    .ok_or_else(ScimError::not_found)?;
    let members = sqlx::query(
        "SELECT s.id, u.name FROM org_group_members m
         JOIN scim_users s ON s.user_id = m.user_id AND s.org_id = m.org_id
         JOIN users u ON u.id = m.user_id
         WHERE m.group_id = $1 AND m.org_id = $2 ORDER BY s.created_at",
    )
    .bind(id)
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let members: Vec<Value> = members
        .iter()
        .filter_map(|r| {
            Some(json!({
                "value": r.try_get::<Uuid, _>("id").ok()?,
                "display": r.try_get::<String, _>("name").ok()?,
            }))
        })
        .collect();
    let mut v = json!({
        "schemas": [SCHEMA_GROUP],
        "id": id,
        "displayName": g.try_get::<String, _>("name")?,
        "members": members,
        "meta": { "resourceType": "Group", "location": location(st, "Groups", id) },
    });
    if let Some(e) = g.try_get::<Option<String>, _>("external_id")? {
        v["externalId"] = json!(e);
    }
    Ok(v)
}

/// Map SCIM user ids (of this org) to user ids.
async fn member_ids(st: &Shared, org: Uuid, vals: &[Value]) -> SResult<Vec<Uuid>> {
    let mut out = vec![];
    for m in vals {
        let sid: Uuid = m
            .get("value")
            .and_then(Value::as_str)
            .and_then(|s| s.parse().ok())
            .ok_or_else(|| ScimError::invalid("member value must be a SCIM user id"))?;
        let uid: Uuid =
            sqlx::query_scalar("SELECT user_id FROM scim_users WHERE id = $1 AND org_id = $2")
                .bind(sid)
                .bind(org)
                .fetch_optional(&st.db)
                .await?
                .ok_or_else(|| ScimError::invalid("unknown member"))?;
        out.push(uid);
    }
    Ok(out)
}

async fn add_members(st: &Shared, org: Uuid, gid: Uuid, users: &[Uuid]) -> SResult<()> {
    for u in users {
        sqlx::query(
            "INSERT INTO org_group_members (group_id, user_id, org_id, source) VALUES ($1,$2,$3,'scim')
             ON CONFLICT DO NOTHING",
        )
        .bind(gid)
        .bind(u)
        .bind(org)
        .execute(&st.db)
        .await?;
        groups::reconcile_member(&st.db, org, *u).await?;
    }
    Ok(())
}

async fn remove_members(st: &Shared, org: Uuid, gid: Uuid, users: &[Uuid]) -> SResult<()> {
    for u in users {
        sqlx::query(
            "DELETE FROM org_group_members WHERE group_id = $1 AND user_id = $2 AND org_id = $3",
        )
        .bind(gid)
        .bind(u)
        .bind(org)
        .execute(&st.db)
        .await?;
        groups::reconcile_member(&st.db, org, *u).await?;
    }
    Ok(())
}

async fn current_members(st: &Shared, gid: Uuid) -> SResult<Vec<Uuid>> {
    Ok(
        sqlx::query_scalar("SELECT user_id FROM org_group_members WHERE group_id = $1")
            .bind(gid)
            .fetch_all(&st.db)
            .await?,
    )
}

fn group_name(v: &Value) -> SResult<String> {
    v.get("displayName")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.chars().count() <= 200)
        .map(str::to_string)
        .ok_or_else(|| ScimError::invalid("displayName is required"))
}

/// `POST /Groups`.
pub async fn create_group(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    ScimOrg { org }: ScimOrg,
    body: Bytes,
) -> SResult<Response> {
    let b: Value =
        serde_json::from_slice(&body).map_err(|_| ScimError::invalid("body is not valid JSON"))?;
    let name = group_name(&b)?;
    let gid = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO org_groups (id, org_id, name, source, external_id) VALUES ($1,$2,$3,'scim',$4)",
    )
    .bind(gid)
    .bind(org)
    .bind(&name)
    .bind(b.get("externalId").and_then(Value::as_str))
    .execute(&st.db)
    .await?;
    if let Some(m) = b.get("members").and_then(Value::as_array) {
        let users = member_ids(&st, org, m).await?;
        add_members(&st, org, gid, &users).await?;
    }
    audit(&slot, "scim.group.create", gid);
    let mut resp = scim_json(StatusCode::CREATED, &group_json(&st, org, gid).await?);
    if let Ok(l) = HeaderValue::from_str(&location(&st, "Groups", gid)) {
        resp.headers_mut().insert(header::LOCATION, l);
    }
    Ok(resp)
}

/// `GET /Groups`.
pub async fn list_groups(
    State(st): State<Shared>,
    ScimOrg { org }: ScimOrg,
    Query(q): Query<ListQuery>,
) -> SResult<Response> {
    let (start, count) = page(&q);
    let name = match &q.filter {
        None => None,
        Some(f) => {
            let (attr, val) = parse_filter(f)?;
            if !attr.eq_ignore_ascii_case("displayName") {
                return Err(ScimError::new(
                    StatusCode::BAD_REQUEST,
                    Some("invalidFilter"),
                    "filterable attribute: displayName",
                ));
            }
            Some(val)
        }
    };
    let total: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM org_groups WHERE org_id = $1 AND source = 'scim'
         AND ($2::text IS NULL OR lower(name) = lower($2))",
    )
    .bind(org)
    .bind(&name)
    .fetch_one(&st.db)
    .await?;
    let ids: Vec<Uuid> = sqlx::query_scalar(
        "SELECT id FROM org_groups WHERE org_id = $1 AND source = 'scim'
         AND ($2::text IS NULL OR lower(name) = lower($2))
         ORDER BY created_at, id LIMIT $3 OFFSET $4",
    )
    .bind(org)
    .bind(&name)
    .bind(count)
    .bind(start - 1)
    .fetch_all(&st.db)
    .await?;
    let mut items = vec![];
    for id in ids {
        items.push(group_json(&st, org, id).await?);
    }
    Ok(list_response(total, start, items))
}

fn gid(id: &str) -> SResult<Uuid> {
    id.parse().map_err(|_| ScimError::not_found())
}

/// `GET /Groups/{id}`.
pub async fn get_group(
    State(st): State<Shared>,
    ScimOrg { org }: ScimOrg,
    Path(id): Path<String>,
) -> SResult<Response> {
    Ok(scim_json(
        StatusCode::OK,
        &group_json(&st, org, gid(&id)?).await?,
    ))
}

/// `PUT /Groups/{id}`.
pub async fn replace_group(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    ScimOrg { org }: ScimOrg,
    Path(id): Path<String>,
    body: Bytes,
) -> SResult<Response> {
    let gid = gid(&id)?;
    group_json(&st, org, gid).await?;
    let b: Value =
        serde_json::from_slice(&body).map_err(|_| ScimError::invalid("body is not valid JSON"))?;
    let name = group_name(&b)?;
    sqlx::query("UPDATE org_groups SET name = $1, external_id = $2 WHERE id = $3 AND org_id = $4")
        .bind(&name)
        .bind(b.get("externalId").and_then(Value::as_str))
        .bind(gid)
        .bind(org)
        .execute(&st.db)
        .await?;
    let want = member_ids(
        &st,
        org,
        b.get("members")
            .and_then(Value::as_array)
            .map_or(&[][..], |v| &v[..]),
    )
    .await?;
    let have = current_members(&st, gid).await?;
    let gone: Vec<Uuid> = have.iter().filter(|u| !want.contains(u)).copied().collect();
    remove_members(&st, org, gid, &gone).await?;
    add_members(&st, org, gid, &want).await?;
    audit(&slot, "scim.group.replace", gid);
    Ok(scim_json(StatusCode::OK, &group_json(&st, org, gid).await?))
}

/// `PATCH /Groups/{id}`.
pub async fn patch_group(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    ScimOrg { org }: ScimOrg,
    Path(id): Path<String>,
    body: Bytes,
) -> SResult<Response> {
    let gid = gid(&id)?;
    group_json(&st, org, gid).await?;
    let b: Value =
        serde_json::from_slice(&body).map_err(|_| ScimError::invalid("body is not valid JSON"))?;
    for op in patch_ops(&b)? {
        let kind = op
            .get("op")
            .and_then(Value::as_str)
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        let path = op.get("path").and_then(Value::as_str).unwrap_or("");
        let val = op.get("value");
        let lp = path.to_ascii_lowercase();
        match (kind.as_str(), lp.as_str()) {
            ("add" | "replace", "displayname") => {
                let n = val
                    .and_then(Value::as_str)
                    .filter(|s| !s.trim().is_empty() && s.chars().count() <= 200)
                    .ok_or_else(|| ScimError::invalid("displayName must be a non-empty string"))?;
                sqlx::query("UPDATE org_groups SET name = $1 WHERE id = $2 AND org_id = $3")
                    .bind(n.trim())
                    .bind(gid)
                    .bind(org)
                    .execute(&st.db)
                    .await?;
            }
            ("add", "members") => {
                let arr = val
                    .and_then(Value::as_array)
                    .ok_or_else(|| ScimError::invalid("members must be an array"))?;
                let users = member_ids(&st, org, arr).await?;
                add_members(&st, org, gid, &users).await?;
            }
            ("replace", "members") => {
                let arr = val
                    .and_then(Value::as_array)
                    .ok_or_else(|| ScimError::invalid("members must be an array"))?;
                let want = member_ids(&st, org, arr).await?;
                let have = current_members(&st, gid).await?;
                let gone: Vec<Uuid> = have.iter().filter(|u| !want.contains(u)).copied().collect();
                remove_members(&st, org, gid, &gone).await?;
                add_members(&st, org, gid, &want).await?;
            }
            ("remove", "members") => {
                // Without a value filter this removes every member.
                let have = current_members(&st, gid).await?;
                let users = match val.and_then(Value::as_array) {
                    Some(arr) => member_ids(&st, org, arr).await?,
                    None => have,
                };
                remove_members(&st, org, gid, &users).await?;
            }
            ("remove", p) if p.starts_with("members[") => {
                // members[value eq "<id>"]
                let inner = path
                    .split_once('[')
                    .and_then(|(_, r)| r.strip_suffix(']'))
                    .unwrap_or("");
                let (attr, val) = parse_filter(inner)?;
                if !attr.eq_ignore_ascii_case("value") {
                    return Err(ScimError::invalid("unsupported members filter"));
                }
                let users = member_ids(&st, org, &[json!({ "value": val })]).await?;
                remove_members(&st, org, gid, &users).await?;
            }
            ("add" | "replace", "") => {
                // Object value without a path: { displayName, members }.
                if let Some(v) = val {
                    if let Ok(n) = group_name(v) {
                        sqlx::query(
                            "UPDATE org_groups SET name = $1 WHERE id = $2 AND org_id = $3",
                        )
                        .bind(n)
                        .bind(gid)
                        .bind(org)
                        .execute(&st.db)
                        .await?;
                    }
                    if let Some(arr) = v.get("members").and_then(Value::as_array) {
                        let users = member_ids(&st, org, arr).await?;
                        add_members(&st, org, gid, &users).await?;
                    }
                }
            }
            _ => return Err(ScimError::invalid("unsupported patch operation")),
        }
    }
    audit(&slot, "scim.group.patch", gid);
    Ok(scim_json(StatusCode::OK, &group_json(&st, org, gid).await?))
}

/// `DELETE /Groups/{id}`.
pub async fn delete_group(
    State(st): State<Shared>,
    axum::Extension(slot): axum::Extension<AuditSlot>,
    ScimOrg { org }: ScimOrg,
    Path(id): Path<String>,
) -> SResult<StatusCode> {
    let gid = gid(&id)?;
    group_json(&st, org, gid).await?;
    let members = current_members(&st, gid).await?;
    sqlx::query("DELETE FROM org_groups WHERE id = $1 AND org_id = $2 AND source = 'scim'")
        .bind(gid)
        .bind(org)
        .execute(&st.db)
        .await?;
    for u in members {
        groups::reconcile_member(&st.db, org, u).await?;
    }
    audit(&slot, "scim.group.delete", gid);
    Ok(StatusCode::NO_CONTENT)
}

/// `GET /ServiceProviderConfig`.
pub async fn service_provider_config(ScimOrg { .. }: ScimOrg) -> Response {
    scim_json(
        StatusCode::OK,
        &json!({
            "schemas": ["urn:ietf:params:scim:schemas:core:2.0:ServiceProviderConfig"],
            "patch": { "supported": true },
            "bulk": { "supported": false, "maxOperations": 0, "maxPayloadSize": 0 },
            "filter": { "supported": true, "maxResults": MAX_PAGE },
            "changePassword": { "supported": false },
            "sort": { "supported": false },
            "etag": { "supported": false },
            "authenticationSchemes": [{
                "type": "oauthbearertoken", "name": "Bearer token",
                "description": "Per-organization SCIM bearer token", "primary": true
            }],
        }),
    )
}

// ------------------------------------------------------------ admin API

/// SCIM settings of an org.
#[derive(Debug, Serialize, Deserialize)]
pub struct ScimConfig {
    /// Whether tokens are accepted.
    pub enabled: bool,
    /// Role of newly provisioned users (admin, member or viewer).
    pub default_role: String,
    /// Base URL for the IdP's SCIM connector.
    #[serde(default, skip_deserializing)]
    pub base_url: String,
}

/// Read the org's SCIM settings (owner only).
pub async fn get_config(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<ScimConfig>> {
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    let r = sqlx::query("SELECT enabled, default_role FROM org_scim WHERE org_id = $1")
        .bind(org)
        .fetch_optional(&st.db)
        .await?;
    let (enabled, default_role) = match r {
        Some(r) => (r.try_get("enabled")?, r.try_get("default_role")?),
        None => (false, "viewer".to_string()),
    };
    Ok(Json(ScimConfig {
        enabled,
        default_role,
        base_url: format!("{}/scim/v2", st.cfg.public_url.trim_end_matches('/')),
    }))
}

/// Update the org's SCIM settings (owner only).
pub async fn put_config(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<ScimConfig>,
) -> ApiResult<Json<ScimConfig>> {
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    ctx.require_session()?;
    groups::parse_grant(&req.default_role)?;
    sqlx::query(
        "INSERT INTO org_scim (org_id, enabled, default_role) VALUES ($1,$2,$3)
         ON CONFLICT (org_id) DO UPDATE SET enabled = EXCLUDED.enabled, default_role = EXCLUDED.default_role",
    )
    .bind(org)
    .bind(req.enabled)
    .bind(&req.default_role)
    .execute(&st.db)
    .await?;
    ctx.slot.update(|a| {
        a.action = Some("scim.config.put".into());
        a.detail = Some(json!({ "enabled": req.enabled, "default_role": req.default_role }));
    });
    Ok(Json(ScimConfig {
        base_url: format!("{}/scim/v2", st.cfg.public_url.trim_end_matches('/')),
        ..req
    }))
}

/// Create-token request.
#[derive(Debug, Deserialize)]
pub struct NewToken {
    /// Label.
    pub name: String,
    /// Lifetime in days (1 to 730); omit for no expiry.
    pub expires_in_days: Option<i64>,
}

/// A SCIM token (the secret is present only on creation).
#[derive(Debug, Serialize)]
pub struct TokenOut {
    /// Token id.
    pub id: Uuid,
    /// Label.
    pub name: String,
    /// Public prefix.
    pub prefix: String,
    /// Expiry.
    pub expires_at: Option<DateTime<Utc>>,
    /// Last use.
    pub last_used_at: Option<DateTime<Utc>>,
    /// The secret (shown once).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
}

/// Create a SCIM bearer token (owner only, interactive session).
pub async fn create_token(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
    Json(req): Json<NewToken>,
) -> ApiResult<(StatusCode, Json<TokenOut>)> {
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    ctx.require_session()?;
    let name = req.name.trim().to_string();
    if name.is_empty() || name.chars().count() > 100 {
        return Err(AppError::bad("name must be 1 to 100 characters"));
    }
    let expires_at = match req.expires_in_days {
        None => None,
        Some(d) if (1..=730).contains(&d) => Some(Utc::now() + chrono::Duration::days(d)),
        Some(_) => return Err(AppError::bad("expires_in_days must be between 1 and 730")),
    };
    let secret = format!("scim_{}", crypto::random_token(32));
    let prefix: String = secret.chars().take(12).collect();
    let id = Uuid::new_v4();
    sqlx::query(
        "INSERT INTO scim_tokens (id, org_id, name, prefix, token_hash, created_by, expires_at)
         VALUES ($1,$2,$3,$4,$5,$6,$7)",
    )
    .bind(id)
    .bind(org)
    .bind(&name)
    .bind(&prefix)
    .bind(crypto::sha256(&secret))
    .bind(ctx.user_id)
    .bind(expires_at)
    .execute(&st.db)
    .await?;
    sqlx::query("INSERT INTO org_scim (org_id) VALUES ($1) ON CONFLICT DO NOTHING")
        .bind(org)
        .execute(&st.db)
        .await?;
    ctx.slot.update(|a| {
        a.action = Some("scim.token.create".into());
        a.detail = Some(json!({ "token_id": id, "prefix": prefix }));
    });
    Ok((
        StatusCode::CREATED,
        Json(TokenOut {
            id,
            name,
            prefix,
            expires_at,
            last_used_at: None,
            token: Some(secret),
        }),
    ))
}

/// List the org's SCIM tokens (owner only).
pub async fn list_tokens(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path(org): Path<Uuid>,
) -> ApiResult<Json<Vec<TokenOut>>> {
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    let rows = sqlx::query(
        "SELECT id, name, prefix, expires_at, last_used_at FROM scim_tokens WHERE org_id = $1 ORDER BY created_at",
    )
    .bind(org)
    .fetch_all(&st.db)
    .await?;
    let mut out = vec![];
    for r in &rows {
        out.push(TokenOut {
            id: r.try_get("id")?,
            name: r.try_get("name")?,
            prefix: r.try_get("prefix")?,
            expires_at: r.try_get("expires_at")?,
            last_used_at: r.try_get("last_used_at")?,
            token: None,
        });
    }
    Ok(Json(out))
}

/// Revoke a SCIM token (owner only).
pub async fn revoke_token(
    State(st): State<Shared>,
    ctx: AuthCtx,
    Path((org, id)): Path<(Uuid, Uuid)>,
) -> ApiResult<StatusCode> {
    rbac::authorize(&st, &ctx, Action::OidcManage, &ResourceRef::org(org)).await?;
    let r = sqlx::query("DELETE FROM scim_tokens WHERE id = $1 AND org_id = $2")
        .bind(id)
        .bind(org)
        .execute(&st.db)
        .await?;
    if r.rows_affected() == 0 {
        return Err(AppError::NotFound);
    }
    ctx.slot.update(|a| {
        a.action = Some("scim.token.revoke".into());
        a.detail = Some(json!({ "token_id": id }));
    });
    Ok(StatusCode::NO_CONTENT)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filter_parsing() {
        assert_eq!(
            parse_filter("userName eq \"a@b.c\"").unwrap(),
            ("userName".into(), "a@b.c".into())
        );
        assert_eq!(
            parse_filter("userName EQ \"a\\\"b\"").unwrap().1,
            "a\"b".to_string()
        );
        assert!(parse_filter("userName co \"a\"").is_err());
        assert!(parse_filter("userName eq a").is_err());
        assert!(parse_filter("userName eq \"a\" or x").is_err());
    }
}

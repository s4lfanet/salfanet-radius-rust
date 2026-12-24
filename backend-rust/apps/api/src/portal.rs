//! Sign-in for the collector and technician portals: login, session and
//! logout, with the same answers, cookies and tokens as the legacy routes
//! (`/api/collector/auth/*`, `/api/technician/auth/*`).
//!
//! Both portals use one token kind: HS256, signed with `JWT_SECRET`, kept in
//! an HttpOnly cookie for seven days. The account is checked in the database on
//! every request, so a token outlives neither a deactivated account nor a
//! changed role.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, HeaderName, HeaderValue, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use salfanet_auth::PortalToken;
use salfanet_platform::time::now_utc_ms;
use serde_json::{Map, Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row};

use crate::{
    AppState,
    body::{Body, truthy},
    rate_limit::{self, Preset},
};

/// `RateLimitPresets.strict`: 5 per minute.
const STRICT: Preset = Preset {
    max: 5,
    window_ms: 60_000,
};
const WEEK_SECONDS: u64 = 7 * 24 * 3600;
const SERVER_ERROR: &str = "Terjadi kesalahan server";

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn server_error() -> Response {
    reply(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({ "error": SERVER_ERROR }),
    )
}

fn with_cookie(mut response: Response, cookie: &str) -> Response {
    if let Ok(value) = HeaderValue::from_str(cookie) {
        response
            .headers_mut()
            .insert(HeaderName::from_static("set-cookie"), value);
    }
    response
}

/// `isSecureRequest`: the scheme the browser used, as the proxy reports it.
fn secure(headers: &HeaderMap) -> bool {
    headers
        .get("x-forwarded-proto")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split(',').next())
        .map(str::trim)
        .filter(|v| !v.is_empty())
        .is_some_and(|v| v == "https")
}

fn login_cookie(name: &str, token: &str, secure: bool) -> String {
    let expires = chrono::Utc::now() + chrono::Duration::seconds(WEEK_SECONDS as i64);
    login_cookie_at(name, token, secure, expires)
}

/// The attributes in the order Next writes them, with `Expires` set because a
/// `maxAge` was given.
fn login_cookie_at(
    name: &str,
    token: &str,
    secure: bool,
    expires: chrono::DateTime<chrono::Utc>,
) -> String {
    format!(
        "{name}={token}; Path=/; Expires={}; Max-Age={WEEK_SECONDS}{}; HttpOnly; SameSite=lax",
        expires.format("%a, %d %b %Y %H:%M:%S GMT"),
        if secure { "; Secure" } else { "" }
    )
}

fn logout_cookie(name: &str) -> String {
    format!("{name}=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT")
}

/// JavaScript's `trim()`, which also strips the byte order mark.
fn js_trim(text: &str) -> &str {
    text.trim_matches(|c: char| c.is_whitespace() || c == '\u{feff}')
}

fn cookie_header(headers: &HeaderMap) -> &str {
    headers
        .get(header::COOKIE)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
}

pub(crate) async fn check_password(password: String, hash: String) -> bool {
    // bcrypt is slow on purpose; keep it off the async workers.
    tokio::task::spawn_blocking(move || bcrypt::verify(password, &hash))
        .await
        .ok()
        .and_then(Result::ok)
        .unwrap_or(false)
}

fn limited(state: &AppState, peer: SocketAddr, headers: &HeaderMap, uri: &Uri) -> bool {
    state.limiter.limited(
        headers,
        Some(peer.ip()),
        uri.path(),
        STRICT,
        rate_limit::now_ms(),
    )
}

fn token_claims(pairs: &[(&str, Value)]) -> Map<String, Value> {
    pairs
        .iter()
        .map(|(k, v)| ((*k).to_owned(), v.clone()))
        .collect()
}

fn opt(value: Option<String>) -> Value {
    value.map_or(Value::Null, Value::String)
}

// ---------------------------------------------------------------- collector

pub async fn collector_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Response {
    if limited(&state, peer, &headers, &uri) {
        return reply(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "error": "Too many attempts. Try again later." }),
        );
    }
    let Some(body) = Body::parse(&bytes) else {
        return server_error();
    };
    if !body.has("username") || !body.has("password") {
        return reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Username dan password wajib diisi" }),
        );
    }
    // A truthy username that is not a string is rejected by Prisma: a 500.
    let Some(username) = body.get("username").and_then(Value::as_str) else {
        return server_error();
    };
    let row = sqlx::query(
        "SELECT id, username, name, phone, email, CAST(role AS CHAR) AS role, password, isActive
           FROM admin_users WHERE username = ?",
    )
    .bind(username)
    .fetch_optional(&state.pool)
    .await;
    let row = match row {
        Ok(row) => row,
        Err(error) => {
            tracing::error!(%error, "collector login lookup failed");
            return server_error();
        }
    };
    let wrong = || {
        reply(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "Username atau password salah" }),
        )
    };
    let Some(row) = row else { return wrong() };
    let get = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
    if get("role").as_deref() != Some("COLLECTOR") {
        return wrong();
    }
    // bcrypt.compare throws on a password that is not a string: a 500.
    let Some(password) = body.get("password").and_then(Value::as_str) else {
        return server_error();
    };
    let (Some(id), Some(user), Some(name)) = (get("id"), get("username"), get("name")) else {
        return server_error();
    };
    let valid = match get("password") {
        Some(hash) => check_password(password.to_owned(), hash).await,
        None => false,
    };
    if !valid {
        return wrong();
    }
    if !row.try_get::<bool, _>("isActive").unwrap_or(false) {
        return reply(
            StatusCode::FORBIDDEN,
            json!({ "error": "Akun tidak aktif" }),
        );
    }
    if let Err(error) = sqlx::query("UPDATE admin_users SET lastLogin = ? WHERE id = ?")
        .bind(now_utc_ms())
        .bind(&id)
        .execute(&state.pool)
        .await
    {
        tracing::error!(%error, "cannot save lastLogin");
        return server_error();
    }
    let (phone, email) = (get("phone"), get("email"));
    let claims = token_claims(&[
        ("id", json!(id)),
        ("username", json!(user)),
        ("name", json!(name)),
        ("phone", opt(phone.clone())),
        ("role", json!("collector")),
        ("type", json!("admin_user")),
    ]);
    let Some(token) = state.auth.sign_portal(claims) else {
        return server_error();
    };
    with_cookie(
        Json(json!({
            "success": true,
            "message": "Login berhasil",
            "user": { "id": id, "username": user, "name": name, "phone": phone, "email": email },
        }))
        .into_response(),
        &login_cookie("collector-token", &token, secure(&headers)),
    )
}

pub async fn collector_logout() -> Response {
    with_cookie(
        Json(json!({ "success": true, "message": "Logout berhasil" })).into_response(),
        &logout_cookie("collector-token"),
    )
}

pub async fn collector_session(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Response {
    let claims = match state
        .auth
        .portal_token(cookie_header(&headers), "collector-token")
    {
        PortalToken::Missing => {
            return reply(
                StatusCode::UNAUTHORIZED,
                json!({ "error": "Not authenticated" }),
            );
        }
        PortalToken::Invalid => return invalid_session(),
        PortalToken::Valid(claims) => claims,
    };
    if claims.get("type").and_then(Value::as_str) != Some("admin_user")
        || claims.get("role").and_then(Value::as_str) != Some("collector")
    {
        return reply(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "Invalid token type" }),
        );
    }
    match collector_session_body(&state.pool, claims.get("id")).await {
        Ok(Some(body)) => Json(body).into_response(),
        Ok(None) => reply(
            StatusCode::NOT_FOUND,
            json!({ "error": "User not found or inactive" }),
        ),
        // Every failure after the token check ends in the legacy catch block.
        Err(_) => invalid_session(),
    }
}

fn invalid_session() -> Response {
    reply(
        StatusCode::UNAUTHORIZED,
        json!({ "error": "Invalid or expired session" }),
    )
}

struct Scope {
    area_id: Option<String>,
    router_ids: Vec<String>,
}

/// `parseRouterIds`: the strings in a JSON array, without the empty ones.
pub(crate) fn router_ids(raw: Option<String>) -> Vec<String> {
    let Some(Value::Array(items)) = raw.and_then(|r| serde_json::from_str(&r).ok()) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|v| match v {
            Value::String(s) if !s.is_empty() => Some(s),
            _ => None,
        })
        .collect()
}

async fn collector_session_body(
    pool: &MySqlPool,
    id: Option<&Value>,
) -> Result<Option<Value>, sqlx::Error> {
    // An id that is not a string makes Prisma throw.
    let Some(id) = id.and_then(Value::as_str) else {
        return Err(sqlx::Error::RowNotFound);
    };
    let Some(row) = sqlx::query(
        "SELECT id, name, username, phone, email, isActive, CAST(role AS CHAR) AS role,
                area_id, CAST(collector_router_ids AS CHAR) AS routers
           FROM admin_users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(None);
    };
    let get = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
    if !row.try_get::<bool, _>("isActive").unwrap_or(false)
        || get("role").as_deref() != Some("COLLECTOR")
    {
        return Ok(None);
    }
    let area_id = get("area_id");
    let scope = Scope {
        area_id: area_id.clone().filter(|a| !a.is_empty()),
        router_ids: router_ids(get("routers")),
    };
    let scope = (scope.area_id.is_some() || !scope.router_ids.is_empty()).then_some(scope);

    let area_name = match &area_id {
        Some(area) => {
            sqlx::query_scalar::<_, String>("SELECT name FROM pppoe_areas WHERE id = ?")
                .bind(area)
                .fetch_optional(pool)
                .await?
        }
        None => None,
    };
    let (label, filters) = match &scope {
        Some(scope) => (
            describe_scope(pool, scope).await?,
            filter_options(pool, scope).await?,
        ),
        None => (String::new(), json!({ "areas": [], "routers": [] })),
    };
    let username = get("username").unwrap_or_default();
    let phone = get("phone");
    Ok(Some(json!({
        "success": true,
        "collector": {
            "id": get("id"),
            "name": get("name"),
            "username": username,
            "phoneNumber": phone.clone().filter(|p| !p.is_empty()).unwrap_or_else(|| username.clone()),
            "email": get("email"),
            "areaId": area_id,
            "areaName": area_name,
            "routerIds": scope.as_ref().map(|s| s.router_ids.clone()).unwrap_or_default(),
            "scopeLabel": label,
        },
        "filters": filters,
    })))
}

/// `describeScope`: "Area Barat · Router A, Router B".
async fn describe_scope(pool: &MySqlPool, scope: &Scope) -> Result<String, sqlx::Error> {
    let area = match &scope.area_id {
        Some(id) => {
            sqlx::query_scalar::<_, String>("SELECT name FROM pppoe_areas WHERE id = ?")
                .bind(id)
                .fetch_optional(pool)
                .await?
        }
        None => None,
    };
    let routers: Vec<String> = if scope.router_ids.is_empty() {
        Vec::new()
    } else {
        let mut query = QueryBuilder::new("SELECT name FROM nas WHERE id IN (");
        let mut list = query.separated(", ");
        for id in &scope.router_ids {
            list.push_bind(id);
        }
        query.push(")");
        query.build_query_scalar().fetch_all(pool).await?
    };
    let parts = [area, (!routers.is_empty()).then(|| routers.join(", "))];
    Ok(parts
        .into_iter()
        .flatten()
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join(" · "))
}

/// `scopeFilterOptions`: the area and routers the admin assigned plus those
/// that occur among the collector's customers, each list sorted by name.
async fn filter_options(pool: &MySqlPool, scope: &Scope) -> Result<Value, sqlx::Error> {
    let mut areas: Vec<(String, String)> = Vec::new();
    let mut routers: Vec<(String, String)> = Vec::new();
    fn put(list: &mut Vec<(String, String)>, id: String, name: String) {
        match list.iter_mut().find(|(i, _)| *i == id) {
            Some(entry) => entry.1 = name,
            None => list.push((id, name)),
        }
    }
    if let Some(id) = &scope.area_id {
        let found: Option<(String, String)> =
            sqlx::query_as("SELECT id, name FROM pppoe_areas WHERE id = ?")
                .bind(id)
                .fetch_optional(pool)
                .await?;
        if let Some((id, name)) = found {
            put(&mut areas, id, name);
        }
    }
    if !scope.router_ids.is_empty() {
        let mut query = QueryBuilder::new("SELECT id, name FROM nas WHERE id IN (");
        let mut list = query.separated(", ");
        for id in &scope.router_ids {
            list.push_bind(id);
        }
        query.push(")");
        let found: Vec<(String, String)> = query.build_query_as().fetch_all(pool).await?;
        for (id, name) in found {
            put(&mut routers, id, name);
        }
    }
    let mut query = QueryBuilder::new(
        "SELECT DISTINCT a.id AS area_id, a.name AS area_name, r.id AS router_id, r.name AS router_name
           FROM pppoe_users p
           LEFT JOIN pppoe_areas a ON a.id = p.areaId
           LEFT JOIN nas r ON r.id = p.routerId
          WHERE 1 = 1",
    );
    if let Some(area) = &scope.area_id {
        query.push(" AND p.areaId = ").push_bind(area);
    }
    if !scope.router_ids.is_empty() {
        query.push(" AND p.routerId IN (");
        let mut list = query.separated(", ");
        for id in &scope.router_ids {
            list.push_bind(id);
        }
        query.push(")");
    }
    for row in query.build().fetch_all(pool).await? {
        let get = |name: &str| row.try_get::<Option<String>, _>(name).ok().flatten();
        if let (Some(id), Some(name)) = (get("area_id"), get("area_name")) {
            put(&mut areas, id, name);
        }
        if let (Some(id), Some(name)) = (get("router_id"), get("router_name")) {
            put(&mut routers, id, name);
        }
    }
    let sorted = |mut list: Vec<(String, String)>| -> Vec<Value> {
        list.sort_by(|a, b| collate(&a.1, &b.1));
        list.into_iter()
            .map(|(id, name)| json!({ "id": id, "name": name }))
            .collect()
    };
    Ok(json!({ "areas": sorted(areas), "routers": sorted(routers) }))
}

/// Close to `String.prototype.localeCompare` for names in ordinary text:
/// spaces, then punctuation, digits, letters; letters ignoring case first and
/// lowercase before uppercase only to break a tie. Accents and scripts other
/// than Latin are ordered by code point, which ICU would not do.
fn collate(a: &str, b: &str) -> std::cmp::Ordering {
    fn key(c: char) -> (u8, char) {
        let class = if c.is_whitespace() {
            0
        } else if c.is_alphabetic() {
            3
        } else if c.is_numeric() {
            2
        } else {
            1
        };
        (class, c.to_lowercase().next().unwrap_or(c))
    }
    let primary = a.chars().map(key).cmp(b.chars().map(key));
    primary.then_with(|| {
        // "a" sorts before "A".
        a.chars()
            .zip(b.chars())
            .find(|(x, y)| x != y)
            .map_or(std::cmp::Ordering::Equal, |(x, y)| {
                y.is_lowercase().cmp(&x.is_lowercase())
            })
    })
}

// --------------------------------------------------------------- technician

pub async fn technician_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Response {
    if limited(&state, peer, &headers, &uri) {
        return reply(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "error": "Terlalu banyak percobaan. Coba lagi sebentar lagi." }),
        );
    }
    let Some(body) = Body::parse(&bytes) else {
        return server_error();
    };
    let field = |name: &str| body.get(name).filter(|v| truthy(v)).and_then(Value::as_str);
    let (Some(username), Some(password)) = (field("username"), field("password")) else {
        return reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Username dan password wajib diisi" }),
        );
    };
    let name = js_trim(username);
    let wrong = || {
        reply(
            StatusCode::UNAUTHORIZED,
            json!({ "error": "Username atau password salah" }),
        )
    };
    let inactive = || {
        reply(
            StatusCode::FORBIDDEN,
            json!({ "error": "Akun tidak aktif" }),
        )
    };

    let tech = sqlx::query(
        "SELECT id, username, name, phoneNumber, email, password, isActive
           FROM technicians WHERE username = ? LIMIT 1",
    )
    .bind(name)
    .fetch_optional(&state.pool)
    .await;
    let tech = match tech {
        Ok(row) => row,
        Err(error) => {
            tracing::error!(%error, "technician lookup failed");
            return server_error();
        }
    };

    let (claims, user, saved) = if let Some(row) = tech {
        let get = |n: &str| row.try_get::<Option<String>, _>(n).ok().flatten();
        let valid = match get("password").filter(|h| !h.is_empty()) {
            Some(hash) => check_password(password.to_owned(), hash).await,
            None => false,
        };
        if !valid {
            return wrong();
        }
        if !row.try_get::<bool, _>("isActive").unwrap_or(false) {
            return inactive();
        }
        let (Some(id), Some(tech_name)) = (get("id"), get("name")) else {
            return server_error();
        };
        let (user, phone, email) = (get("username"), get("phoneNumber"), get("email"));
        let saved = sqlx::query("UPDATE technicians SET lastLoginAt = ? WHERE id = ?")
            .bind(now_utc_ms())
            .bind(&id)
            .execute(&state.pool)
            .await;
        (
            token_claims(&[
                ("id", json!(id)),
                ("username", opt(user.clone())),
                ("name", json!(tech_name)),
                ("phoneNumber", opt(phone.clone())),
                ("role", json!("technician")),
            ]),
            json!({ "id": id, "username": user, "name": tech_name, "phone": phone, "email": email }),
            saved,
        )
    } else {
        let row = sqlx::query(
            "SELECT id, username, name, phone, email, CAST(role AS CHAR) AS role, password, isActive
               FROM admin_users WHERE username = ?",
        )
        .bind(name)
        .fetch_optional(&state.pool)
        .await;
        let row = match row {
            Ok(row) => row,
            Err(error) => {
                tracing::error!(%error, "technician lookup failed");
                return server_error();
            }
        };
        let Some(row) = row else { return wrong() };
        let get = |n: &str| row.try_get::<Option<String>, _>(n).ok().flatten();
        if get("role").as_deref() != Some("TECHNICIAN") {
            return wrong();
        }
        let valid = match get("password") {
            Some(hash) => check_password(password.to_owned(), hash).await,
            None => false,
        };
        if !valid {
            return wrong();
        }
        if !row.try_get::<bool, _>("isActive").unwrap_or(false) {
            return inactive();
        }
        let (Some(id), Some(user), Some(tech_name)) = (get("id"), get("username"), get("name"))
        else {
            return server_error();
        };
        let (phone, email) = (get("phone"), get("email"));
        let saved = sqlx::query("UPDATE admin_users SET lastLogin = ? WHERE id = ?")
            .bind(now_utc_ms())
            .bind(&id)
            .execute(&state.pool)
            .await;
        (
            token_claims(&[
                ("id", json!(id)),
                ("username", json!(user)),
                ("name", json!(tech_name)),
                ("phone", opt(phone.clone())),
                ("role", json!("technician")),
                ("type", json!("admin_user")),
            ]),
            json!({ "id": id, "username": user, "name": tech_name, "phone": phone, "email": email }),
            saved,
        )
    };
    if let Err(error) = saved {
        tracing::error!(%error, "cannot save the last login");
        return server_error();
    }
    let Some(token) = state.auth.sign_portal(claims) else {
        return server_error();
    };
    with_cookie(
        Json(json!({ "success": true, "message": "Login berhasil", "user": user })).into_response(),
        &login_cookie("technician-token", &token, secure(&headers)),
    )
}

pub async fn technician_logout() -> Response {
    with_cookie(
        Json(json!({ "success": true, "message": "Logout successful" })).into_response(),
        &logout_cookie("technician-token"),
    )
}

pub async fn technician_session(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Response {
    let claims = match state
        .auth
        .portal_token(cookie_header(&headers), "technician-token")
    {
        PortalToken::Missing => {
            return reply(
                StatusCode::UNAUTHORIZED,
                json!({ "error": "Not authenticated" }),
            );
        }
        PortalToken::Invalid => return invalid_session(),
        PortalToken::Valid(claims) => claims,
    };
    // An id that is not a string makes Prisma throw.
    let Some(id) = claims.get("id").and_then(Value::as_str) else {
        return invalid_session();
    };
    let admin = claims.get("type").and_then(Value::as_str) == Some("admin_user");
    match technician_session_body(&state.pool, id, admin).await {
        Ok(Ok(body)) => Json(body).into_response(),
        Ok(Err(message)) => reply(StatusCode::NOT_FOUND, json!({ "error": message })),
        Err(_) => invalid_session(),
    }
}

fn iso(value: Option<chrono::NaiveDateTime>) -> Value {
    value.map_or(Value::Null, |v| {
        json!(v.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
    })
}

/// `Ok(Err(message))` is the 404 case.
async fn technician_session_body(
    pool: &MySqlPool,
    id: &str,
    admin: bool,
) -> Result<Result<Value, &'static str>, sqlx::Error> {
    if admin {
        let row = sqlx::query(
            "SELECT id, name, username, phone, email, isActive FROM admin_users WHERE id = ?",
        )
        .bind(id)
        .fetch_optional(pool)
        .await?;
        let Some(row) = row.filter(|r| r.try_get::<bool, _>("isActive").unwrap_or(false)) else {
            return Ok(Err("User not found or inactive"));
        };
        let get = |n: &str| row.try_get::<Option<String>, _>(n).ok().flatten();
        let username = get("username").unwrap_or_default();
        let phone = get("phone").filter(|p| !p.is_empty()).unwrap_or(username);
        return Ok(Ok(json!({
            "success": true,
            "technician": { "id": get("id"), "name": get("name"), "phoneNumber": phone, "email": get("email") },
        })));
    }
    let row = sqlx::query(
        "SELECT id, name, phoneNumber, email, isActive, createdAt, lastLoginAt
           FROM technicians WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row.filter(|r| r.try_get::<bool, _>("isActive").unwrap_or(false)) else {
        return Ok(Err("Technician not found or inactive"));
    };
    let get = |n: &str| row.try_get::<Option<String>, _>(n).ok().flatten();
    Ok(Ok(json!({
        "success": true,
        "technician": {
            "id": get("id"),
            "name": get("name"),
            "phoneNumber": get("phoneNumber"),
            "email": get("email"),
            "isActive": true,
            "createdAt": iso(row.try_get("createdAt").ok()),
            "lastLoginAt": iso(row.try_get("lastLoginAt").ok().flatten()),
        },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_sort_like_the_legacy_filters() {
        let mut names = vec![
            "Router B", "area 10", "Router A", "router a", "Area 2", "Zeta",
        ];
        names.sort_by(|a, b| collate(a, b));
        assert_eq!(
            names,
            [
                "area 10", "Area 2", "router a", "Router A", "Router B", "Zeta"
            ]
        );
    }

    #[test]
    fn cookies_have_the_attributes_next_writes() {
        let expires = chrono::DateTime::from_timestamp(1_798_372_130, 0).unwrap_or_default();
        assert_eq!(
            login_cookie_at("t", "x.y.z", true, expires),
            "t=x.y.z; Path=/; Expires=Sun, 27 Dec 2026 11:48:50 GMT; Max-Age=604800; Secure; HttpOnly; SameSite=lax"
        );
        assert!(!login_cookie("t", "x", false).contains("Secure"));
        assert_eq!(
            logout_cookie("t"),
            "t=; Path=/; Expires=Thu, 01 Jan 1970 00:00:00 GMT"
        );
    }

    #[test]
    fn router_ids_keep_only_nonempty_strings() {
        assert_eq!(
            router_ids(Some(r#"["a", "", 3, null, "b"]"#.into())),
            ["a", "b"]
        );
        assert!(router_ids(Some("{}".into())).is_empty());
        assert!(router_ids(None).is_empty());
    }
}

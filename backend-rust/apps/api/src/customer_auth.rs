//! Sign-in for customers: `/api/customer/login` (older app), `/api/customer/auth/*` and `/api/customer/me`.
//!
//! A session is a row in `customer_sessions` with an opaque token. When the admin has switched the OTP off, a phone
//! number or customer id alone opens an account; that is the legacy product's own setting.
//!
//! One deliberate difference. The legacy lookup strips everything but digits from what was typed and then also looks
//! for that as a phone number, so with the OTP off, text without a digit opens the account of any customer stored
//! without a phone number, and "0" or "-" that of one stored with such a filler. Here a phone number is looked for
//! only when at least eight digits were typed. The legacy repository has the same fix in its pull request 301.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use chrono::{Duration, NaiveDateTime};
use salfanet_platform::time::now_utc_ms;
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    body::{Body, truthy},
    collector::iso,
    collector_pay::{text, when},
    push_token::authorization,
    rate_limit::{self, Preset},
    whatsapp,
};

/// `RateLimitPresets.auth`
const AUTH: Preset = Preset {
    max: 10,
    window_ms: 15 * 60_000,
};
/// `RateLimitPresets.moderate`
const MODERATE: Preset = Preset {
    max: 60,
    window_ms: 60_000,
};
const TOO_MANY: &str = "Terlalu banyak percobaan. Coba lagi dalam 15 menit.";
const OTP_FAILED: &str = "Failed to send OTP. Please try again.";
/// Where the legacy routes show the engine's own error text.
const INTERNAL: &str = "Internal server error";

type Reply = Result<Response, Response>;

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refuse(status: StatusCode, error: &str) -> Response {
    reply(status, json!({ "success": false, "error": error }))
}

/// `{ success: false, message }`: the shape of the older app's login.
fn refuse_message(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "success": false, "message": message }))
}

fn internal(error: sqlx::Error) -> Response {
    tracing::error!(%error, "customer sign-in query failed");
    refuse(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL)
}

fn limited(
    state: &AppState,
    peer: SocketAddr,
    headers: &HeaderMap,
    uri: &Uri,
    preset: Preset,
) -> bool {
    state.limiter.limited(
        headers,
        Some(peer.ip()),
        uri.path(),
        preset,
        rate_limit::now_ms(),
    )
}

fn random<const N: usize>() -> Result<[u8; N], Response> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| {
        tracing::error!(%error, "no random bytes");
        refuse(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL)
    })?;
    Ok(bytes)
}

/// `nanoid(64)`: 64 characters of a 64-letter, URL-safe alphabet, 6 random bits each.
fn session_token() -> Result<String, Response> {
    const LETTERS: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
    Ok(random::<64>()?
        .iter()
        .map(|b| char::from(LETTERS[usize::from(b & 63)]))
        .collect())
}

/// Six digits, the first not zero.
fn otp_code() -> Result<String, Response> {
    let n = u64::from_le_bytes(random::<8>()?);
    Ok((100_000 + n % 900_000).to_string())
}

/// `0812…` and `812…` as `62812…`. The login routes leave a short number alone (it may be a customer id), the OTP
/// routes do not.
fn clean_phone(input: &str, keep_short: bool) -> String {
    let digits: String = input.chars().filter(char::is_ascii_digit).collect();
    let digits = match digits.strip_prefix('0') {
        Some(rest) => format!("62{rest}"),
        None => digits,
    };
    if digits.starts_with("62") || (keep_short && digits.len() <= 8) {
        digits
    } else {
        format!("62{digits}")
    }
}

/// The zod checks of one text field: the issue it reports, if any.
fn text_issue(value: Option<&Value>, min: Option<(usize, &str)>, max: usize) -> Option<String> {
    let received = match value {
        Some(Value::String(s)) => {
            let length = s.encode_utf16().count();
            if let Some((least, message)) = min
                && length < least
            {
                return Some(message.to_owned());
            }
            return (length > max)
                .then(|| format!("Too big: expected string to have <={max} characters"));
        }
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    };
    Some(format!(
        "Invalid input: expected string, received {received}"
    ))
}

/// `parseBody`'s two refusals. An error on the body as a whole names no field.
fn validation(issues: Vec<(&str, Option<String>)>) -> Option<Response> {
    let errors: Map<String, Value> = issues
        .into_iter()
        .filter_map(|(field, issue)| Some((field.to_owned(), json!([issue?]))))
        .collect();
    (!errors.is_empty()).then(|| invalid(errors))
}

fn invalid(errors: Map<String, Value>) -> Response {
    reply(
        StatusCode::UNPROCESSABLE_ENTITY,
        json!({ "error": "Validation failed", "errors": errors }),
    )
}

fn json_object(bytes: &[u8]) -> Result<Map<String, Value>, Response> {
    match serde_json::from_slice(bytes) {
        Ok(Value::Object(map)) => Ok(map),
        Ok(_) => Err(invalid(Map::new())),
        Err(_) => Err(reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Invalid JSON body" }),
        )),
    }
}

fn string(map: &Map<String, Value>, name: &str) -> String {
    map.get(name)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

/// `whatsapp_reminder_settings`: whether the OTP is on and how many minutes it lasts. `None` without a row.
async fn otp_settings(pool: &MySqlPool) -> Result<Option<(bool, i64)>, sqlx::Error> {
    let row: Option<(bool, i32)> =
        sqlx::query_as("SELECT otpEnabled, otpExpiry FROM whatsapp_reminder_settings LIMIT 1")
            .fetch_optional(pool)
            .await?;
    Ok(row.map(|(on, minutes)| (on, i64::from(minutes))))
}

/// The customer whose phone number, in any of its spellings, or customer id was typed.
async fn find_customer(
    pool: &MySqlPool,
    typed: &str,
    clean: &str,
    by_customer_id: bool,
) -> Result<Option<MySqlRow>, sqlx::Error> {
    /// No real phone number is shorter.
    const MIN_DIGITS: usize = 8;
    let local = format!("0{}", clean.get(2..).unwrap_or_default());
    let by_phone = typed.chars().filter(char::is_ascii_digit).count() >= MIN_DIGITS;
    // Trimmed: MySQL ignores trailing spaces when it compares, so "  " equals an empty column.
    let by_customer_id = by_customer_id && !typed.trim().is_empty();
    if !by_phone && !by_customer_id {
        return Ok(None);
    }
    let mut query = QueryBuilder::<MySql>::new(
        "SELECT u.id, u.username, u.customer_id, u.name, u.phone, u.email, u.status, u.expiredAt, u.balance,
                CAST(u.subscriptionType AS CHAR) AS subscription_type, u.autoRenewal, p.id AS profile_id,
                p.name AS profile_name, p.downloadSpeed, p.uploadSpeed, p.price
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId WHERE (",
    );
    let mut any = query.separated(" OR ");
    if by_phone {
        for phone in [typed, clean, &local] {
            any.push("u.phone = ")
                .push_bind_unseparated(phone.to_owned());
        }
    }
    if by_customer_id {
        any.push("u.customer_id = ").push_bind_unseparated(typed);
    }
    query.push(") LIMIT 1");
    query.build().fetch_optional(pool).await
}

/// A row of `customer_sessions` that is signed in.
async fn open_session(
    pool: &MySqlPool,
    user_id: &str,
    phone: &str,
    token: &str,
    days: i64,
) -> Result<(), sqlx::Error> {
    let now = now_utc_ms();
    sqlx::query(
        "INSERT INTO customer_sessions (id, userId, phone, token, expiresAt, verified, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(user_id)
    .bind(phone)
    .bind(token)
    .bind(now + Duration::days(days))
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(())
}

fn int(row: &MySqlRow, name: &str) -> Value {
    json!(row.try_get::<Option<i32>, _>(name).ok().flatten())
}

/// A JavaScript number: `106.0` prints as `106`.
pub(crate) fn float(row: &MySqlRow, name: &str) -> Value {
    match row.try_get::<Option<f64>, _>(name).ok().flatten() {
        #[allow(clippy::cast_possible_truncation)]
        Some(n) if n.fract() == 0.0 && n.abs() < 9e15 => json!(n as i64),
        n => json!(n),
    }
}

/// The joined plan with the named fields, or null.
fn plan(row: &MySqlRow, fields: &[&str]) -> Value {
    let Some(id) = text(row, "profile_id") else {
        return Value::Null;
    };
    let mut out = Map::new();
    for field in fields {
        let value = match *field {
            "id" => json!(id),
            "name" => json!(text(row, "profile_name")),
            number => int(row, number),
        };
        out.insert((*field).to_owned(), value);
    }
    Value::Object(out)
}

/// The named columns of the customer, in the order the legacy `select` lists them.
fn customer(row: &MySqlRow, fields: &[&str], plan_fields: &[&str]) -> Value {
    let mut out = Map::new();
    for field in fields {
        let value = match *field {
            "customerId" => json!(text(row, "customer_id")),
            "subscriptionType" => json!(text(row, "subscription_type")),
            "expiredAt" => iso(when(row, "expiredAt")),
            "balance" => int(row, "balance"),
            "autoRenewal" => json!(row.try_get::<bool, _>("autoRenewal").unwrap_or(false)),
            "latitude" | "longitude" => float(row, field),
            other => json!(text(row, other)),
        };
        out.insert((*field).to_owned(), value);
    }
    out.insert("profile".to_owned(), plan(row, plan_fields));
    Value::Object(out)
}

const SPEEDS: [&str; 3] = ["name", "downloadSpeed", "uploadSpeed"];

/// `POST /api/customer/auth/login`: `{ phone?, identifier? }`
pub async fn login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Reply {
    if limited(&state, peer, &headers, &uri, AUTH) {
        return Err(refuse_message(StatusCode::TOO_MANY_REQUESTS, TOO_MANY));
    }
    let body = json_object(&bytes)?;
    let optional = |name: &str, max| {
        body.get(name)
            .and_then(|value| text_issue(Some(value), None, max))
    };
    if let Some(refusal) = validation(vec![
        ("phone", optional("phone", 20)),
        ("identifier", optional("identifier", 50)),
    ]) {
        return Err(refusal);
    }
    let typed = Some(string(&body, "identifier"))
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| string(&body, "phone"));
    if typed.is_empty() {
        return Err(invalid(Map::new()));
    }

    let otp = otp_settings(&state.pool)
        .await
        .map_err(internal)?
        .is_some_and(|(on, _)| on);
    let clean = clean_phone(&typed, true);
    let Some(row) = find_customer(&state.pool, &typed, &clean, true)
        .await
        .map_err(internal)?
    else {
        return Err(refuse(
            StatusCode::NOT_FOUND,
            "Phone number or customer ID not registered",
        ));
    };
    let phone = text(&row, "phone")
        .filter(|p| !p.is_empty())
        .unwrap_or(clean);
    if otp {
        return Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "otpEnabled": true, "requireOTP": true, "user": { "phone": phone }, "token": null }),
        ));
    }
    let token = session_token()?;
    let id = text(&row, "id").unwrap_or_default();
    open_session(&state.pool, &id, &phone, &token, 7)
        .await
        .map_err(internal)?;
    let user = customer(
        &row,
        &[
            "id",
            "username",
            "customerId",
            "name",
            "phone",
            "email",
            "status",
            "expiredAt",
        ],
        &SPEEDS,
    );
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "otpEnabled": false, "requireOTP": false, "user": user, "token": token }),
    ))
}

/// `POST /api/customer/login`: `{ identifier }`. One session per customer, for thirty days.
pub async fn mobile_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Reply {
    if limited(&state, peer, &headers, &uri, AUTH) {
        return Err(refuse_message(StatusCode::TOO_MANY_REQUESTS, TOO_MANY));
    }
    let failed = || {
        refuse_message(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Terjadi kesalahan saat login",
        )
    };
    let fail = |error: sqlx::Error| {
        tracing::error!(%error, "customer login query failed");
        failed()
    };
    let body = Body::parse(&bytes).ok_or_else(failed)?;
    let Some(typed) = body.get("identifier").filter(|v| truthy(v)) else {
        return Err(refuse_message(
            StatusCode::BAD_REQUEST,
            "Nomor HP atau Customer ID harus diisi",
        ));
    };
    // Before the lookup, so that it does not tell which numbers exist.
    if otp_settings(&state.pool)
        .await
        .map_err(fail)?
        .is_some_and(|(on, _)| on)
    {
        return Err(reply(
            StatusCode::FORBIDDEN,
            json!({
                "success": false, "requireOTP": true,
                "message": "Login memerlukan verifikasi OTP. Silakan perbarui aplikasi Anda.",
            }),
        ));
    }
    let typed = typed.as_str().ok_or_else(failed)?;
    let clean = clean_phone(typed, true);
    let Some(row) = find_customer(&state.pool, typed, &clean, true)
        .await
        .map_err(fail)?
    else {
        return Err(refuse_message(
            StatusCode::NOT_FOUND,
            "Nomor HP atau Customer ID tidak terdaftar",
        ));
    };
    let status = text(&row, "status").unwrap_or_default();
    if status == "blocked" {
        return Err(refuse_message(
            StatusCode::FORBIDDEN,
            "Akun Anda telah diblokir. Silakan hubungi customer service.",
        ));
    }
    let token = session_token()?;
    let id = text(&row, "id").unwrap_or_default();
    let phone = text(&row, "phone").unwrap_or_default();
    sqlx::query("DELETE FROM customer_sessions WHERE userId = ?")
        .bind(&id)
        .execute(&state.pool)
        .await
        .map_err(fail)?;
    let session_phone = if phone.is_empty() { &clean } else { &phone };
    open_session(&state.pool, &id, session_phone, &token, 30)
        .await
        .map_err(fail)?;
    let username = text(&row, "username").unwrap_or_default();
    Ok(reply(
        StatusCode::OK,
        json!({
            "success": true,
            "token": token,
            "user": {
                "id": id,
                "username": username,
                "name": text(&row, "name").filter(|n| !n.is_empty()).unwrap_or(username.clone()),
                "email": text(&row, "email").unwrap_or_default(),
                "phone": phone,
                "status": status,
                "profileName": text(&row, "profile_name").filter(|n| !n.is_empty()).unwrap_or_else(|| "Unknown".to_owned()),
                "expiredAt": iso(when(&row, "expiredAt")),
                "balance": int(&row, "balance"),
            },
        }),
    ))
}

/// `POST /api/customer/auth/bypass-login`: `{ phone }`, only while the OTP is off.
pub async fn bypass_login(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Reply {
    if limited(&state, peer, &headers, &uri, AUTH) {
        return Err(refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many requests. Please try again later.",
        ));
    }
    let failed = || refuse(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL);
    let body = Body::parse(&bytes).ok_or_else(failed)?;
    let Some(typed) = body.get("phone").filter(|v| truthy(v)) else {
        return Err(refuse(StatusCode::BAD_REQUEST, "Phone number is required"));
    };
    if otp_settings(&state.pool)
        .await
        .map_err(internal)?
        .is_some_and(|(on, _)| on)
    {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "OTP is required. Please contact admin if WhatsApp service is unavailable.",
        ));
    }
    let typed = typed.as_str().ok_or_else(failed)?;
    let clean = clean_phone(typed, true);
    let Some(row) = find_customer(&state.pool, typed, &clean, false)
        .await
        .map_err(internal)?
    else {
        return Err(refuse(StatusCode::NOT_FOUND, "Phone number not registered"));
    };
    let token = session_token()?;
    let id = text(&row, "id").unwrap_or_default();
    open_session(&state.pool, &id, &clean, &token, 7)
        .await
        .map_err(internal)?;

    let username = text(&row, "username").unwrap_or_default();
    let address = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
    };
    let logged = sqlx::query(
        "INSERT INTO activity_logs (id, userId, username, module, action, description, status, metadata, ipAddress, createdAt)
         VALUES (?, ?, ?, 'customer_auth', 'bypass_login', ?, 'success', ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&id)
    .bind(&username)
    .bind(format!(
        "Customer {username} logged in without OTP (OTP disabled)"
    ))
    .bind(json!({ "phone": clean }).to_string())
    .bind(
        address("x-forwarded-for")
            .or_else(|| address("x-real-ip"))
            .unwrap_or("unknown"),
    )
    .bind(now_utc_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = logged {
        tracing::warn!(%error, "could not write the activity log");
    }
    let user = customer(
        &row,
        &[
            "id",
            "username",
            "customerId",
            "name",
            "phone",
            "email",
            "status",
            "expiredAt",
            "balance",
            "subscriptionType",
        ],
        &["name", "downloadSpeed", "uploadSpeed", "price"],
    );
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "token": token, "user": user }),
    ))
}

/// `POST /api/customer/auth/send-otp`: `{ phone }`
pub async fn send_otp(State(state): State<Arc<AppState>>, bytes: Bytes) -> Reply {
    let fail = |error: sqlx::Error| {
        tracing::error!(%error, "send-otp query failed");
        refuse(StatusCode::INTERNAL_SERVER_ERROR, OTP_FAILED)
    };
    let body = json_object(&bytes)?;
    if let Some(refusal) = validation(vec![(
        "phone",
        text_issue(body.get("phone"), Some((8, "Phone number is required")), 20),
    )]) {
        return Err(refusal);
    }
    let typed = string(&body, "phone");
    let settings = otp_settings(&state.pool).await.map_err(fail)?;
    if settings.is_some_and(|(on, _)| !on) {
        return Err(refuse(
            StatusCode::FORBIDDEN,
            "OTP login is currently disabled",
        ));
    }
    let minutes = settings.map(|(_, m)| m).filter(|m| *m != 0).unwrap_or(5);
    let phone = clean_phone(&typed, false);
    let Some(row) = find_customer(&state.pool, &typed, &phone, false)
        .await
        .map_err(fail)?
    else {
        return Err(refuse(StatusCode::NOT_FOUND, "Phone number not registered"));
    };
    let recent: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM customer_sessions WHERE phone = ? AND createdAt >= ?",
    )
    .bind(&phone)
    .bind(now_utc_ms() - Duration::minutes(15))
    .fetch_one(&state.pool)
    .await
    .map_err(fail)?;
    if recent >= 3 {
        return Err(refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many OTP requests. Please try again in 15 minutes.",
        ));
    }
    // Before a code is made, so that a backend that may not send leaves nothing behind.
    if state.whatsapp.is_none() {
        return Err(refuse(
            StatusCode::SERVICE_UNAVAILABLE,
            "Pengiriman WhatsApp belum diaktifkan di backend ini. Hubungi admin.",
        ));
    }

    let code = otp_code()?;
    let user_id = text(&row, "id").unwrap_or_default();
    // On its own task: a caller that hangs up must not leave a code that was never sent.
    tokio::spawn(async move { deliver_otp(&state, &user_id, &phone, &code, minutes).await })
        .await
        .unwrap_or_else(|_| Err(refuse(StatusCode::INTERNAL_SERVER_ERROR, OTP_FAILED)))
}

async fn deliver_otp(
    state: &AppState,
    user_id: &str,
    phone: &str,
    code: &str,
    minutes: i64,
) -> Reply {
    let failed = || refuse(StatusCode::INTERNAL_SERVER_ERROR, OTP_FAILED);
    let Some(client) = &state.whatsapp else {
        return Err(failed());
    };
    let now = now_utc_ms();
    let stored = sqlx::query(
        "INSERT INTO customer_sessions (id, userId, phone, otpCode, otpExpiry, verified, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, 0, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(user_id)
    .bind(phone)
    .bind(code)
    .bind(now + Duration::minutes(minutes))
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await;
    if let Err(error) = stored {
        tracing::error!(%error, "could not store the OTP");
        return Err(failed());
    }
    if whatsapp::send_otp(&state.pool, client, phone, code, minutes)
        .await
        .is_err()
    {
        let removed = sqlx::query("DELETE FROM customer_sessions WHERE phone = ? AND otpCode = ?")
            .bind(phone)
            .bind(code)
            .execute(&state.pool)
            .await;
        if let Err(error) = removed {
            tracing::error!(%error, "could not remove the unsent OTP");
        }
        return Err(failed());
    }
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "message": "OTP sent successfully", "expiresIn": minutes }),
    ))
}

/// `POST /api/customer/auth/verify-otp`: `{ phone, otpCode }`
pub async fn verify_otp(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Reply {
    if limited(&state, peer, &headers, &uri, AUTH) {
        return Err(refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many requests. Please try again later.",
        ));
    }
    let body = json_object(&bytes)?;
    if let Some(refusal) = validation(vec![
        (
            "phone",
            text_issue(body.get("phone"), Some((8, "Phone is required")), 20),
        ),
        (
            "otpCode",
            text_issue(body.get("otpCode"), Some((4, "OTP code is required")), 10),
        ),
    ]) {
        return Err(refusal);
    }
    let session: Option<(String, String, Option<NaiveDateTime>)> = sqlx::query_as(
        "SELECT id, userId, otpExpiry FROM customer_sessions
          WHERE phone = ? AND otpCode = ? AND verified = 0 ORDER BY createdAt DESC LIMIT 1",
    )
    .bind(clean_phone(&string(&body, "phone"), false))
    .bind(string(&body, "otpCode"))
    .fetch_optional(&state.pool)
    .await
    .map_err(internal)?;
    let Some((id, user_id, expiry)) = session else {
        return Err(refuse(StatusCode::BAD_REQUEST, "Invalid OTP code"));
    };
    let now = now_utc_ms();
    if expiry.is_some_and(|at| now > at) {
        return Err(refuse(StatusCode::BAD_REQUEST, "OTP code has expired"));
    }
    let token = session_token()?;
    let expires = now + Duration::days(7);
    // `verified = 0` again: of two requests with one code, only the first gets in.
    let claimed = sqlx::query(
        "UPDATE customer_sessions SET verified = 1, token = ?, expiresAt = ?, otpCode = NULL, otpExpiry = NULL,
                updatedAt = ? WHERE id = ? AND verified = 0",
    )
    .bind(&token)
    .bind(expires)
    .bind(now)
    .bind(&id)
    .execute(&state.pool)
    .await
    .map_err(internal)?;
    if claimed.rows_affected() == 0 {
        return Err(refuse(StatusCode::BAD_REQUEST, "Invalid OTP code"));
    }
    let row = customer_row(&state.pool, &user_id)
        .await
        .map_err(internal)?;
    let user = row.map_or(Value::Null, |row| {
        customer(
            &row,
            &[
                "id",
                "username",
                "name",
                "phone",
                "email",
                "status",
                "expiredAt",
            ],
            &SPEEDS,
        )
    });
    Ok(reply(
        StatusCode::OK,
        json!({
            "success": true, "message": "Login successful", "token": token, "expiresAt": iso(Some(expires)),
            "user": user,
        }),
    ))
}

async fn customer_row(pool: &MySqlPool, id: &str) -> Result<Option<MySqlRow>, sqlx::Error> {
    sqlx::query(
        "SELECT u.id, u.username, u.customer_id, u.name, u.phone, u.email, u.status, u.expiredAt, u.balance,
                u.autoRenewal, u.profileId, u.address, u.latitude, u.longitude, p.id AS profile_id,
                p.name AS profile_name, p.downloadSpeed, p.uploadSpeed, p.price
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId WHERE u.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// `POST /api/customer/auth/logout`: always a success, even when nothing was signed in.
pub async fn logout(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
) -> Reply {
    if limited(&state, peer, &headers, &uri, MODERATE) {
        return Err(refuse(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many requests. Please try again later.",
        ));
    }
    if let Some(token) = authorization(&headers)
        .strip_prefix("Bearer ")
        .filter(|t| !t.is_empty())
    {
        let removed = sqlx::query("DELETE FROM customer_sessions WHERE token = ?")
            .bind(token)
            .execute(&state.pool)
            .await;
        if let Err(error) = removed {
            tracing::error!(%error, "customer logout failed");
        }
    }
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "message": "Logged out" }),
    ))
}

/// The customer a verified, unexpired token belongs to, as most customer routes check it: the first "Bearer " is cut
/// out as written.
pub(crate) async fn session_customer(
    pool: &MySqlPool,
    headers: &HeaderMap,
) -> Result<Result<String, &'static str>, sqlx::Error> {
    let token = authorization(headers).replacen("Bearer ", "", 1);
    if token.is_empty() {
        return Ok(Err("Unauthorized"));
    }
    let user: Option<String> = sqlx::query_scalar(
        "SELECT userId FROM customer_sessions WHERE token = ? AND verified = 1 AND expiresAt >= ? LIMIT 1",
    )
    .bind(token)
    .bind(now_utc_ms())
    .fetch_optional(pool)
    .await?;
    Ok(user.ok_or("Invalid or expired token"))
}

/// `GET /api/customer/me`
pub async fn me(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    let id = session_customer(&state.pool, &headers)
        .await
        .map_err(internal)?
        .map_err(|error| refuse(StatusCode::UNAUTHORIZED, error))?;
    let Some(row) = customer_row(&state.pool, &id).await.map_err(internal)? else {
        return Err(refuse(StatusCode::NOT_FOUND, "User not found"));
    };
    let user = customer(
        &row,
        &[
            "id",
            "username",
            "name",
            "phone",
            "email",
            "status",
            "expiredAt",
            "balance",
            "autoRenewal",
            "customerId",
            "profileId",
            "address",
            "latitude",
            "longitude",
        ],
        &["id", "name", "downloadSpeed", "uploadSpeed", "price"],
    );
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "user": user }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn phones_are_cleaned_as_each_route_does() {
        for (typed, login, otp) in [
            ("0812-3456-789", "628123456789", "628123456789"),
            ("+62 812", "62812", "62812"),
            ("12345678", "12345678", "6212345678"),
            ("812345678", "62812345678", "62812345678"),
            ("abc", "", "62"),
        ] {
            assert_eq!(clean_phone(typed, true), login, "{typed}");
            assert_eq!(clean_phone(typed, false), otp, "{typed}");
        }
    }

    #[test]
    fn tokens_and_codes_have_the_legacy_form() {
        let (a, b) = (
            session_token().unwrap_or_default(),
            session_token().unwrap_or_default(),
        );
        assert_eq!(a.len(), 64);
        assert_ne!(a, b);
        for _ in 0..200 {
            let code = otp_code().unwrap_or_default();
            assert!(code.len() == 6 && !code.starts_with('0'), "{code}");
        }
    }

    #[test]
    fn field_issues_read_like_zod() {
        let issue = |v: Value| text_issue(Some(&v), Some((8, "short")), 20);
        assert_eq!(issue(json!("12345678")), None);
        assert_eq!(issue(json!("1")).as_deref(), Some("short"));
        assert_eq!(
            issue(json!("x".repeat(21))).as_deref(),
            Some("Too big: expected string to have <=20 characters")
        );
        assert_eq!(
            text_issue(None, None, 1).as_deref(),
            Some("Invalid input: expected string, received undefined")
        );
    }
}

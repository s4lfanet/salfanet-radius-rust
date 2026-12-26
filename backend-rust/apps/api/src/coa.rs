//! `GET` and `POST /api/radius/coa`: an admin drops or changes a running session with a packet sent straight to the
//! router. Answers are the legacy ones. Packets are sent only with `RUST_ROUTER_ACCESS_ENABLED=true`.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use salfanet_integrations::radclient;
use secrecy::{ExposeSecret, SecretString};
use serde_json::{Map, Value, json};
use sqlx::{MySqlPool, Row};

use crate::{AppState, admin::admin_session, collector_setoran::now_ms, error::ApiError};

fn port() -> String {
    std::env::var("RADIUS_COA_PORT")
        .ok()
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "3799".to_owned())
}

fn default_secret() -> SecretString {
    SecretString::from(std::env::var("RADIUS_COA_SECRET").unwrap_or_default())
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn internal(details: &str) -> Response {
    answer(
        StatusCode::INTERNAL_SERVER_ERROR,
        json!({ "error": "Internal server error", "details": details }),
    )
}

fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(b)) => *b,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

fn written(value: Option<&Value>) -> Option<String> {
    match value.filter(|v| truthy(Some(v)))? {
        Value::String(s) => Some(s.clone()),
        other => Some(other.to_string()),
    }
}

/// The router's secret by its NAS or management address; the configured default otherwise.
pub(crate) async fn secret_of(
    pool: &MySqlPool,
    address: &str,
) -> Result<SecretString, sqlx::Error> {
    let found: Option<String> =
        sqlx::query_scalar("SELECT secret FROM nas WHERE nasname = ? OR ipAddress = ? LIMIT 1")
            .bind(address)
            .bind(address)
            .fetch_optional(pool)
            .await?;
    Ok(secret_or_default(found))
}

pub(crate) fn secret_or_default(secret: Option<String>) -> SecretString {
    secret
        .filter(|s| !s.is_empty())
        .map_or_else(default_secret, SecretString::from)
}

/// Whether the router took a new speed for a running session.
pub(crate) async fn change_rate(
    username: &str,
    session: &Session,
    secret: &SecretString,
    rate: &str,
) -> bool {
    let change = Change {
        rate: Some(rate.to_owned()),
        group: None,
    };
    radclient::available() && apply(username, session, secret, &change, false).await.0
}

/// Whether the router dropped a running session.
pub(crate) async fn dropped(username: &str, session: &Session, secret: &SecretString) -> bool {
    succeeded(&drop_session(username, session, secret).await)
}

pub(crate) struct Session {
    row: i64,
    id: String,
    pub nas: String,
    address: String,
}

impl Session {
    /// The parts of an accounting row a packet needs.
    pub(crate) fn of(row: i64, id: String, nas: String, address: String) -> Self {
        Self {
            row,
            id,
            nas,
            address,
        }
    }
}

/// The customer's open session, if its router is known.
pub(crate) async fn open_session(
    pool: &MySqlPool,
    username: &str,
) -> Result<Option<Session>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT radacctid, acctsessionid, nasipaddress, framedipaddress FROM radacct
          WHERE username = ? AND acctstoptime IS NULL LIMIT 1",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let session = Session {
        row: row.try_get("radacctid")?,
        id: row.try_get("acctsessionid")?,
        nas: row.try_get("nasipaddress")?,
        address: row.try_get("framedipaddress")?,
    };
    Ok(Some(session).filter(|s| !s.nas.is_empty()))
}

/// The legacy result object: `success`, `message` or `error`, `response`, `targetHost`.
async fn radclient_result(
    host: &str,
    kind: &str,
    secret: &SecretString,
    attributes: &[(&str, &str)],
    port: &str,
) -> Value {
    let output = match radclient::send(host, port, kind, secret, attributes).await {
        Ok(output) => output,
        Err(error) => {
            return json!({ "success": false, "error": format!("Failed to execute radclient: {}", error.kind()), "targetHost": host });
        }
    };
    // Real radclient exits non-zero on a NAK or silence, so what it printed is read whatever the status. The secret
    // is never echoed back (the legacy error message holds the whole command line).
    let said = match secret.expose_secret() {
        "" => output.text,
        word => output.text.replace(word, "***"),
    };
    let mut result = Map::new();
    let has = |word: &str| said.contains(word);
    let (success, field, text) = if has("CoA-ACK") || has("Disconnect-ACK") {
        let message = if kind == "coa" {
            "CoA-ACK received"
        } else {
            "Disconnect-ACK received"
        };
        (
            output.ok,
            if output.ok { "message" } else { "error" },
            message.to_owned(),
        )
    } else if has("CoA-NAK") || has("Disconnect-NAK") {
        let error = format!(
            "{}-NAK received - NAS rejected the request",
            kind.to_uppercase()
        );
        (false, "error", error)
    } else if has("No reply") {
        let error = format!(
            "No reply from NAS {host} - check if CoA is enabled on MikroTik (/radius incoming set accept=yes)"
        );
        (false, "error", error)
    } else {
        (false, "error", "Unknown response".to_owned())
    };
    result.insert("success".into(), success.into());
    result.insert(field.into(), text.into());
    result.insert("response".into(), said.into());
    result.insert("targetHost".into(), host.into());
    Value::Object(result)
}

fn succeeded(result: &Value) -> bool {
    result["success"] == true
}

pub(crate) async fn drop_session(
    username: &str,
    session: &Session,
    secret: &SecretString,
) -> Value {
    let mut attributes = vec![
        ("NAS-IP-Address", session.nas.as_str()),
        ("User-Name", username),
    ];
    if !session.id.is_empty() {
        attributes.push(("Acct-Session-Id", &session.id));
    }
    if !session.address.is_empty() {
        attributes.push(("Framed-IP-Address", &session.address));
    }
    radclient_result(&session.nas, "disconnect", secret, &attributes, &port()).await
}

struct Change {
    rate: Option<String>,
    group: Option<String>,
}

fn change(speeds: &Value) -> Change {
    let rate = written(speeds.get("rateLimit")).or_else(|| {
        let down = written(speeds.get("downloadSpeed"))?;
        let up = written(speeds.get("uploadSpeed"))?;
        Some(format!("{down}M/{up}M"))
    });
    Change {
        rate,
        group: written(speeds.get("groupName")),
    }
}

/// CoA first; if the router refuses and `fallback` is on, the session is dropped so that it comes back with the new
/// attributes. Returns success, the action taken and the results.
async fn apply(
    username: &str,
    session: &Session,
    secret: &SecretString,
    change: &Change,
    fallback: bool,
) -> (bool, &'static str, Value) {
    let mut attributes = vec![
        ("NAS-IP-Address", session.nas.as_str()),
        ("User-Name", username),
    ];
    if !session.id.is_empty() {
        attributes.push(("Acct-Session-Id", &session.id));
    }
    if !session.address.is_empty() {
        attributes.push(("Framed-IP-Address", &session.address));
    }
    if let Some(rate) = &change.rate {
        attributes.push(("Mikrotik-Rate-Limit", rate));
    }
    if let Some(group) = &change.group {
        attributes.push(("Mikrotik-Group", group));
    }
    let first = radclient_result(&session.nas, "coa", secret, &attributes, &port()).await;
    if succeeded(&first) {
        return (true, "coa", json!([first]));
    }
    if fallback {
        let dropped = drop_session(username, session, secret).await;
        return (succeeded(&dropped), "disconnect", json!([dropped]));
    }
    (false, "none", json!([first]))
}

/// `GET /api/radius/coa`
pub async fn info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    admin_session(&state, &headers).await?;
    let routers: Vec<(String, String, Option<String>)> =
        sqlx::query_as("SELECT name, nasname, ipAddress FROM nas WHERE isActive = 1")
            .fetch_all(&state.pool)
            .await
            .map_err(crate::admin::failed("Internal server error"))?;
    let routers: Vec<Value> = routers
        .into_iter()
        .map(|(name, nasname, ip)| {
            let address = if nasname.is_empty() {
                ip
            } else {
                Some(nasname)
            };
            json!({ "name": name, "nasIp": address })
        })
        .collect();
    Ok(Json(json!({
        "available": radclient::available(),
        "port": port(),
        "info": {
            "description": "RADIUS Change of Authorization (CoA) API - sends CoA directly to MikroTik NAS",
            "endpoints": { "POST /api/radius/coa": { "actions": {
                "test-local": "Test radclient to local FreeRADIUS",
                "test": "Test CoA to specific NAS (requires host parameter)",
                "disconnect": "Disconnect user session on MikroTik",
                "update": "Update session attributes (speed) on MikroTik",
                "sync-profile": "Sync profile changes to all active sessions",
            } } },
            "requirements": [
                "radclient installed (freeradius-utils)",
                "MikroTik: /radius incoming set accept=yes port=3799",
                "Router secret in database must match MikroTik RADIUS client secret",
            ],
            "note": "CoA is sent directly to MikroTik NAS IP (from radacct.nasipaddress), NOT to FreeRADIUS",
        },
        "routers": routers,
    })))
}

/// `POST /api/radius/coa`
pub async fn act(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    admin_session(&state, &headers).await?;
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return Ok(internal("Request body is not JSON"));
    };
    if body.is_null() {
        return Ok(internal("Request body is empty"));
    }
    if !state.router_access {
        return Ok(answer(
            StatusCode::NOT_IMPLEMENTED,
            json!({ "error": "CoA belum diaktifkan di backend Rust" }),
        ));
    }
    if !radclient::available() {
        return Ok(answer(
            StatusCode::SERVICE_UNAVAILABLE,
            json!({
                "error": "CoA not available - radclient not installed on server",
                "suggestion": "Install FreeRADIUS utils: apt install freeradius-utils",
            }),
        ));
    }
    Ok(run(&state.pool, &body).await.unwrap_or_else(|error| {
        tracing::error!(%error, "CoA request failed");
        internal("Database query failed")
    }))
}

fn missing(message: &str) -> Response {
    answer(StatusCode::BAD_REQUEST, json!({ "error": message }))
}

fn no_session(username: &str) -> Response {
    answer(
        StatusCode::NOT_FOUND,
        json!({ "success": false, "error": "No active session found or NAS IP unknown", "username": username }),
    )
}

async fn run(pool: &MySqlPool, body: &Value) -> Result<Response, sqlx::Error> {
    let ok = |value: Value| answer(StatusCode::OK, value);
    let action = body
        .get("action")
        .and_then(Value::as_str)
        .unwrap_or_default();
    if matches!(action, "disconnect" | "update") {
        if !truthy(body.get("username")) {
            return Ok(missing("username is required"));
        }
        if action == "update" && !truthy(body.get("attributes")) {
            return Ok(missing("attributes object is required"));
        }
    }
    let username = body.get("username").and_then(Value::as_str);
    Ok(match action {
        "test-local" => {
            let result = radclient_result(
                "127.0.0.1",
                "coa",
                &default_secret(),
                &[("User-Name", "__test__")],
                "3799",
            )
            .await;
            ok(json!({ "success": succeeded(&result), "action": "test-local", "result": result }))
        }
        "test" => {
            if !truthy(body.get("host")) {
                return Ok(answer(
                    StatusCode::BAD_REQUEST,
                    json!({
                        "error": "host (NAS IP) is required for CoA test",
                        "example": { "action": "test", "host": "103.191.165.156" },
                    }),
                ));
            }
            let Some(host) = body.get("host").and_then(Value::as_str) else {
                return Ok(internal("host must be text"));
            };
            let secret = secret_of(pool, host).await?;
            let result = radclient_result(
                host,
                "coa",
                &secret,
                &[("User-Name", "__coa_test__")],
                &port(),
            )
            .await;
            ok(
                json!({ "success": succeeded(&result), "action": "test", "targetHost": host, "result": result }),
            )
        }
        "disconnect" => {
            let Some(username) = username else {
                return Ok(internal("username must be text"));
            };
            let Some(session) = open_session(pool, username).await? else {
                return Ok(no_session(username));
            };
            let secret = secret_of(pool, &session.nas).await?;
            let result = drop_session(username, &session, &secret).await;
            if succeeded(&result) {
                sqlx::query(
                    "UPDATE radacct SET acctstoptime = ?, acctterminatecause = 'Admin-Reset' WHERE radacctid = ?",
                )
                .bind(now_ms())
                .bind(session.row)
                .execute(pool)
                .await?;
            }
            ok(json!({
                "success": succeeded(&result), "action": "disconnect", "username": username,
                "targetNas": session.nas, "result": result,
            }))
        }
        "update" => {
            let Some(username) = username else {
                return Ok(internal("username must be text"));
            };
            let Some(session) = open_session(pool, username).await? else {
                return Ok(no_session(username));
            };
            let secret = secret_of(pool, &session.nas).await?;
            let change = change(body.get("attributes").unwrap_or(&Value::Null));
            let fallback = body.get("fallbackToDisconnect") != Some(&Value::Bool(false));
            let (success, taken, results) =
                apply(username, &session, &secret, &change, fallback).await;
            ok(json!({
                "success": success, "action": taken, "username": username,
                "targetNas": session.nas, "results": results,
            }))
        }
        "sync-profile" => sync_profile(pool, body).await?,
        _ => answer(
            StatusCode::BAD_REQUEST,
            json!({
                "error": "Invalid action",
                "validActions": ["disconnect", "update", "test", "test-local", "sync-profile"],
            }),
        ),
    })
}

/// Sends a profile's speeds to every running session of its customers.
async fn sync_profile(pool: &MySqlPool, body: &Value) -> Result<Response, sqlx::Error> {
    if !truthy(body.get("profileId")) {
        return Ok(missing("profileId is required"));
    }
    let Some(id) = body.get("profileId").and_then(Value::as_str) else {
        return Ok(internal("profileId must be text"));
    };
    let profile = sqlx::query(
        "SELECT name, downloadSpeed, uploadSpeed, groupName FROM pppoe_profiles WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(profile) = profile else {
        return Ok(answer(
            StatusCode::NOT_FOUND,
            json!({ "error": "Profile not found" }),
        ));
    };
    let speeds = json!({
        "downloadSpeed": profile.try_get::<i32, _>("downloadSpeed")?,
        "uploadSpeed": profile.try_get::<i32, _>("uploadSpeed")?,
        "groupName": profile.try_get::<Option<String>, _>("groupName")?,
    });
    let change = change(&speeds);
    let users: Vec<String> =
        sqlx::query_scalar("SELECT username FROM pppoe_users WHERE profileId = ?")
            .bind(id)
            .fetch_all(pool)
            .await?;
    let mut results = Vec::new();
    for username in &users {
        let Some(session) = open_session(pool, username).await? else {
            continue;
        };
        let secret = secret_of(pool, &session.nas).await?;
        let (success, taken, _) = apply(username, &session, &secret, &change, true).await;
        results.push(json!({ "username": username, "targetNas": session.nas, "success": success, "action": taken }));
    }
    Ok(answer(
        StatusCode::OK,
        json!({
            "success": true, "action": "sync-profile", "profileId": id,
            "profileName": profile.try_get::<String, _>("name")?,
            "totalUsers": users.len(), "activeSessions": results.len(), "results": results,
        }),
    ))
}

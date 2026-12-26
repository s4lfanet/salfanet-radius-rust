//! `POST /api/sessions/disconnect` (customers.isolate or network.edit): an admin drops running sessions, by
//! accounting session id or by username. The routers are asked over their API; a PPPoE session they would not drop
//! gets a RADIUS Disconnect-Request. Answers are the legacy ones. Nothing is changed unless
//! `RUST_ROUTER_ACCESS_ENABLED=true`.

use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use salfanet_domain::{audit, online};
use salfanet_integrations::{
    mikrotik::{Endpoint, access},
    radclient,
};
use serde_json::{Map, Value, json};
use sqlx::{MySqlPool, Row};

use crate::{
    AppState,
    admin::{failed, require_admin},
    coa,
    error::ApiError,
};

/// The legacy limit for one router's PPP removal.
const PPP_DEADLINE: Duration = Duration::from_secs(8);

struct Router {
    name: String,
    nas: String,
    ip: Option<String>,
    host: String,
    /// `None` when the router has no API login.
    endpoint: Option<Endpoint>,
}

async fn routers(pool: &MySqlPool) -> Result<Vec<Router>, sqlx::Error> {
    let rows = sqlx::query("SELECT id, name, nasname, ipAddress FROM nas WHERE isActive = 1")
        .fetch_all(pool)
        .await?;
    let mut ids = Vec::new();
    for row in &rows {
        ids.push(row.try_get::<String, _>("id")?);
    }
    let endpoints = online::endpoints(pool, ids).await?;
    rows.iter()
        .map(|row| {
            let id: String = row.try_get("id")?;
            let nas: String = row.try_get("nasname")?;
            let ip: Option<String> = row.try_get("ipAddress")?;
            let host = ip
                .clone()
                .filter(|ip| !ip.is_empty())
                .unwrap_or_else(|| nas.clone());
            Ok(Router {
                name: row.try_get("name")?,
                endpoint: endpoints
                    .iter()
                    .find(|(found, _)| *found == id)
                    .map(|(_, endpoint)| endpoint.clone()),
                nas,
                ip,
                host,
            })
        })
        .collect()
}

/// `None`: dropped. Otherwise why not.
type Outcome = Option<String>;

async fn drop_ppp(router: &Router, username: &str) -> Outcome {
    if let Some(endpoint) = &router.endpoint {
        let kick = access::kick_ppp(endpoint, username);
        match tokio::time::timeout(PPP_DEADLINE, kick).await {
            Ok(Ok(count)) if count > 0 => return None,
            Ok(Ok(_)) => {}
            Ok(Err(error)) => {
                tracing::warn!(host = %router.host, %error, "PPP session not dropped")
            }
            Err(_) => tracing::warn!(host = %router.host, "PPP removal timed out"),
        }
    }
    Some(format!("All API ports failed for {}", router.host))
}

async fn drop_hotspot(router: &Router, username: &str) -> Outcome {
    let Some(endpoint) = &router.endpoint else {
        return Some("Router has no API login".to_owned());
    };
    match access::kick_hotspot_listed(endpoint, username).await {
        Ok(true) => None,
        Ok(false) => Some(format!("User {username} not found in hotspot active list")),
        Err(error) => Some(error.to_string()),
    }
}

async fn drop_on(router: &Router, pppoe: bool, username: &str) -> Outcome {
    if pppoe {
        drop_ppp(router, username).await
    } else {
        drop_hotspot(router, username).await
    }
}

/// The first router that drops the user, or what the last one said.
async fn drop_anywhere<'a>(
    routers: &'a [Router],
    pppoe: bool,
    username: &str,
    nothing: &str,
) -> (Option<&'a Router>, Outcome) {
    let mut outcome = Some(nothing.to_owned());
    for router in routers {
        outcome = drop_on(router, pppoe, username).await;
        if outcome.is_none() {
            return (Some(router), None);
        }
    }
    (None, outcome)
}

struct Open {
    row: i64,
    id: String,
    username: String,
    nas: String,
    address: String,
}

const OPEN: &str =
    "SELECT CAST(radacctid AS SIGNED) AS radacctid, acctsessionid, username, nasipaddress,
        framedipaddress FROM radacct WHERE acctstoptime IS NULL AND ";

fn open_row(row: &sqlx::mysql::MySqlRow) -> Result<Open, sqlx::Error> {
    Ok(Open {
        row: row.try_get("radacctid")?,
        id: row.try_get("acctsessionid")?,
        username: row.try_get("username")?,
        nas: row.try_get("nasipaddress")?,
        address: row.try_get("framedipaddress")?,
    })
}

async fn is_pppoe(pool: &MySqlPool, username: &str) -> Result<bool, sqlx::Error> {
    sqlx::query("SELECT 1 FROM pppoe_users WHERE username = ? LIMIT 1")
        .bind(username)
        .fetch_optional(pool)
        .await
        .map(|row| row.is_some())
}

async fn stop(pool: &MySqlPool, row: i64) -> Result<(), sqlx::Error> {
    sqlx::query(
        "UPDATE radacct SET acctstoptime = ?, acctterminatecause = 'Admin-Reset' WHERE radacctid = ?",
    )
    .bind(Utc::now().naive_utc())
    .bind(row)
    .execute(pool)
    .await
    .map(|_| ())
}

/// The CoA fallback: `success`, `error` when it failed, `targetNas`.
async fn by_packet(
    pool: &MySqlPool,
    username: &str,
    session: Option<&Open>,
) -> Result<Map<String, Value>, sqlx::Error> {
    let mut result = Map::new();
    let Some(session) = session.filter(|s| !s.nas.is_empty()) else {
        result.insert("success".into(), false.into());
        result.insert("error".into(), "No NAS IP address - cannot send CoA".into());
        return Ok(result);
    };
    let secret = coa::secret_of(pool, &session.nas).await?;
    let packet = coa::Session::of(
        session.row,
        session.id.clone(),
        session.nas.clone(),
        session.address.clone(),
    );
    let sent = coa::drop_session(username, &packet, &secret).await;
    result.insert("success".into(), (sent["success"] == true).into());
    if let Some(error) = sent.get("error") {
        result.insert("error".into(), error.clone());
    }
    result.insert("targetNas".into(), session.nas.clone().into());
    Ok(result)
}

fn said(outcome: Outcome) -> Map<String, Value> {
    let mut result = Map::new();
    result.insert("success".into(), outcome.is_none().into());
    if let Some(error) = outcome {
        result.insert("error".into(), error.into());
    }
    result
}

async fn by_session(
    pool: &MySqlPool,
    routers: &[Router],
    session_id: &Value,
    coa_ready: bool,
) -> Result<Value, sqlx::Error> {
    let refused =
        |error: &str| json!({ "sessionId": session_id, "success": false, "error": error });
    let Some(id) = session_id.as_str() else {
        return Ok(refused("Session id must be text"));
    };
    let mut query = sqlx::QueryBuilder::new(OPEN);
    query
        .push("acctsessionid = ")
        .push_bind(id)
        .push(" LIMIT 1");
    let Some(row) = query.build().fetch_optional(pool).await? else {
        return Ok(refused("Session not found or already stopped"));
    };
    let session = open_row(&row)?;
    let username = session.username.as_str();
    let pppoe = is_pppoe(pool, username).await?;
    let known = routers
        .iter()
        .find(|r| r.nas == session.nas || r.ip.as_deref() == Some(session.nas.as_str()))
        .or_else(|| (routers.len() == 1).then(|| routers.first()).flatten());
    let (router, outcome) = match known {
        Some(router) => (Some(router), drop_on(router, pppoe, username).await),
        None => drop_anywhere(routers, pppoe, username, "Router not found").await,
    };
    let mut result = said(outcome);
    if result["success"] != true && pppoe && coa_ready && !session.nas.is_empty() {
        result = by_packet(pool, username, Some(&session)).await?;
    }
    if result["success"] == true {
        stop(pool, session.row).await?;
    }
    let mut entry = json!({
        "sessionId": session_id,
        "username": username,
        "type": if pppoe { "pppoe" } else { "hotspot" },
        "router": router.map_or("unknown", |r| r.name.as_str()),
        "method": "api",
    });
    if let Some(entry) = entry.as_object_mut() {
        entry.extend(result);
    }
    Ok(entry)
}

async fn by_name(
    pool: &MySqlPool,
    routers: &[Router],
    username: &Value,
    coa_ready: bool,
) -> Result<Value, sqlx::Error> {
    let Some(name) = username.as_str() else {
        return Ok(
            json!({ "username": username, "success": false, "error": "Username must be text" }),
        );
    };
    let pppoe = is_pppoe(pool, name).await?;
    let mut query = sqlx::QueryBuilder::new(OPEN);
    query
        .push("username = ")
        .push_bind(name)
        .push(" ORDER BY acctstarttime DESC LIMIT 1");
    let session = match query.build().fetch_optional(pool).await? {
        Some(row) => Some(open_row(&row)?),
        None => None,
    };
    let (router, outcome) = drop_anywhere(routers, pppoe, name, "Not disconnected").await;
    let mut method = "api";
    let mut result = said(outcome);
    if result["success"] != true && pppoe && coa_ready {
        method = "coa";
        result = by_packet(pool, name, session.as_ref()).await?;
    }
    let kind = if pppoe { "pppoe" } else { "hotspot" };
    if result["success"] != true {
        let error = result
            .get("error")
            .and_then(Value::as_str)
            .filter(|e| !e.is_empty())
            .unwrap_or("User not found on any router");
        return Ok(json!({
            "username": name, "type": kind, "method": method, "success": false, "error": error,
        }));
    }
    if let Some(session) = &session {
        stop(pool, session.row).await?;
    }
    Ok(json!({
        "username": name, "type": kind,
        "router": router.map_or("via-coa", |r| r.name.as_str()),
        "method": method, "success": true,
    }))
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

/// `usernames.join(', ')`, or `String(usernames || '')`, cut to a hundred UTF-16 units.
fn named(usernames: Option<&Value>) -> String {
    let text = |value: &Value| match value {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    let whole = match usernames {
        Some(Value::Array(all)) => all.iter().map(text).collect::<Vec<_>>().join(", "),
        other => other
            .filter(|v| truthy(Some(v)))
            .map(text)
            .unwrap_or_default(),
    };
    let units: Vec<u16> = whole.encode_utf16().take(100).collect();
    String::from_utf16_lossy(&units)
}

fn refuse(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

/// `POST /api/sessions/disconnect`
pub async fn disconnect(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (admin, _) =
        require_admin(&state, &headers, &["customers.isolate", "network.edit"]).await?;
    let Some(body) = serde_json::from_slice::<Value>(&body)
        .ok()
        .filter(|b| !b.is_null())
    else {
        return Ok(refuse(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Internal server error", "details": "Request body is not JSON" }),
        ));
    };
    let (sessions, usernames) = (body.get("sessionIds"), body.get("usernames"));
    if !truthy(sessions) && !truthy(usernames) {
        return Ok(refuse(
            StatusCode::BAD_REQUEST,
            json!({ "error": "sessionIds or usernames required" }),
        ));
    }
    if !state.router_access {
        return Ok(refuse(
            StatusCode::NOT_IMPLEMENTED,
            json!({ "error": "Pemutusan sesi belum diaktifkan di backend Rust" }),
        ));
    }

    let pool = &state.pool;
    let broken = failed("Internal server error");
    let routers = routers(pool).await.map_err(&broken)?;
    if routers.is_empty() {
        return Ok(refuse(
            StatusCode::BAD_REQUEST,
            json!({ "error": "No active routers configured" }),
        ));
    }
    let coa_ready = radclient::available();
    let mut results = Vec::new();
    let failure = |error: sqlx::Error| {
        tracing::warn!(%error, "session not disconnected");
        "Database query failed"
    };
    for id in sessions.and_then(Value::as_array).into_iter().flatten() {
        results.push(
            by_session(pool, &routers, id, coa_ready)
                .await
                .unwrap_or_else(
                    |e| json!({ "sessionId": id, "success": false, "error": failure(e) }),
                ),
        );
    }
    for name in usernames.and_then(Value::as_array).into_iter().flatten() {
        results.push(
            by_name(pool, &routers, name, coa_ready)
                .await
                .unwrap_or_else(
                    |e| json!({ "username": name, "success": false, "error": failure(e) }),
                ),
        );
    }

    let successful = results.iter().filter(|r| r["success"] == true).count();
    let lost = results.len() - successful;
    let address = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
    };
    let actor = if admin.username.is_empty() {
        "Admin"
    } else {
        &admin.username
    };
    audit::record_status(
        pool,
        Some(&admin.id),
        if lost > 0 { "warning" } else { "success" },
        audit::Entry {
            username: actor,
            role: Some(&admin.role),
            action: "DISCONNECT_SESSION",
            description: format!("Disconnected {successful} session(s): {}", named(usernames)),
            module: "session",
            ip_address: Some(
                address("x-forwarded-for")
                    .or_else(|| address("x-real-ip"))
                    .unwrap_or("unknown"),
            ),
            metadata: Some(
                json!({ "total": results.len(), "successful": successful, "failed": lost }),
            ),
        },
    )
    .await;

    Ok(Json(json!({
        "success": true,
        "summary": { "total": results.len(), "successful": successful, "failed": lost },
        "results": results,
    }))
    .into_response())
}

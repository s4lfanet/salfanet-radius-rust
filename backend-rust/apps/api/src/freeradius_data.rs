//! `/api/freeradius/{radtest,radcheck,auth-log}`.
//!
//! Unlike the legacy route, `radcheck` never answers with made-up rows: a failing query is an error.

use std::{net::IpAddr, sync::Arc, time::Duration, time::Instant};

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, mysql::MySqlRow};
use tokio::process::Command;

use crate::{AppState, admin::require, body::Body, error::ApiError, query::Params};

fn failed(message: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |error| {
        tracing::error!(%error, "{message}");
        ApiError::Unsuccessful(message)
    }
}

/// A `LIKE` pattern that finds the text itself.
fn contains(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// A count from the query string: absent or empty gives the default, anything else must be a number.
fn count(params: &Params, name: &str, default: i64) -> Option<i64> {
    match params.get(name) {
        None | Some("") => Some(default),
        Some(_) => params.number(name),
    }
}

fn bad_request(message: &str) -> (StatusCode, Json<Value>) {
    (
        StatusCode::BAD_REQUEST,
        Json(json!({ "success": false, "error": message })),
    )
}

fn is_host(host: &str) -> bool {
    host.parse::<IpAddr>().is_ok()
        || (!host.is_empty()
            && host
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'-'))
}

/// `name = value` lines after the reply header of `radtest -x`.
fn attributes(output: &str) -> Vec<Value> {
    let mut found = Vec::new();
    let mut reply = false;
    for line in output.split('\n') {
        if line.contains("Received Access-Accept") || line.contains("Received Access-Reject") {
            reply = true;
            continue;
        }
        if !reply {
            continue;
        }
        let line = line.trim_start();
        let end = line
            .find(|c: char| c == '=' || c.is_whitespace())
            .unwrap_or(line.len());
        let (name, rest) = line.split_at(end);
        if let Some(value) = rest.trim_start().strip_prefix('=')
            && !name.is_empty()
            && !value.is_empty()
        {
            found.push(json!({ "name": name, "value": value.trim() }));
        }
    }
    found
}

/// JavaScript `String(value)` for the values a form sends.
fn shown(value: &Value) -> String {
    value
        .as_str()
        .map_or_else(|| value.to_string(), str::to_owned)
}

pub async fn radtest(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let Some(body) = Body::parse(&bytes) else {
        return Err(ApiError::Unsuccessful("Failed to run radtest"));
    };
    let text = |name: &str| {
        body.get(name)
            .and_then(Value::as_str)
            .filter(|v| !v.is_empty())
    };
    let (Some(username), Some(password)) = (text("username"), text("password")) else {
        return Ok(bad_request("Username and password are required"));
    };
    let host = if body.has("nasIP") {
        body.get("nasIP").map(shown).unwrap_or_default()
    } else {
        "127.0.0.1".to_owned()
    };
    if !is_host(&host) {
        return Ok(bad_request("Invalid nasIP"));
    }
    let port = match body.get("nasPort") {
        None | Some(Value::Null) => Some(1812.0),
        Some(Value::Number(n)) => n.as_f64(),
        Some(Value::String(s)) => s.trim().parse::<f64>().ok(),
        Some(_) => None,
    };
    let Some(port) = port.filter(|p| p.fract() == 0.0 && (1.0..=65_535.0).contains(p)) else {
        return Ok(bad_request("Invalid nasPort"));
    };
    let secret = match body.get("secret") {
        None | Some(Value::Null) => "testing123".to_owned(),
        Some(value) => shown(value),
    };

    let started = Instant::now();
    let mut command = Command::new("radtest");
    command
        .args([username, password, &host, &format!("{port}"), &secret])
        .kill_on_drop(true);
    // A rejected login ends with an error status; what was printed is still the answer.
    let output = match tokio::time::timeout(Duration::from_secs(30), command.output()).await {
        Ok(Ok(output)) => format!(
            "{}{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        ),
        _ => String::new(),
    };
    let duration = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
    let accept = output.contains("Access-Accept");
    let kind = if accept {
        "Access-Accept"
    } else if output.contains("Access-Reject") {
        "Access-Reject"
    } else {
        "Unknown"
    };
    Ok((
        StatusCode::OK,
        Json(json!({
            "success": true,
            "result": {
                "success": accept,
                "responseCode": if accept { "200" } else { "401" },
                "responseType": kind,
                "duration": duration,
                "attributes": attributes(&output),
                "rawOutput": output,
            }
        })),
    ))
}

const CHECK_COLUMNS: &str =
    "SELECT id, username, attribute, op, value, nas_identifier FROM radcheck";

fn check_row(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    let mut item = Map::new();
    item.insert("id".to_owned(), row.try_get::<i32, _>("id")?.into());
    for column in ["username", "attribute", "op", "value"] {
        item.insert(column.to_owned(), row.try_get::<String, _>(column)?.into());
    }
    item.insert(
        "nas_identifier".to_owned(),
        row.try_get::<Option<String>, _>("nas_identifier")?
            .map_or(Value::Null, Value::from),
    );
    Ok(Value::Object(item))
}

pub async fn radcheck_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    let failed_read = failed("Failed to read radcheck");
    let params = Params::parse(query.as_deref());
    let paging = count(&params, "page", 1)
        .zip(count(&params, "limit", 10))
        .and_then(|(page, limit)| {
            let offset = page.checked_sub(1)?.checked_mul(limit)?;
            Some((
                page,
                limit,
                u64::try_from(offset).ok()?,
                u64::try_from(limit).ok()?,
            ))
        });
    let Some((page, limit, offset, take)) = paging else {
        return Err(ApiError::Unsuccessful("Failed to read radcheck"));
    };
    let search = params.non_empty("search").map(|s| contains(&s));
    let filtered = |start: &str| {
        let mut query = QueryBuilder::<MySql>::new(start);
        if let Some(search) = &search {
            query
                .push(" WHERE username LIKE ")
                .push_bind(search.clone());
        }
        query
    };
    let mut rows = filtered(CHECK_COLUMNS);
    rows.push(" ORDER BY id DESC LIMIT ")
        .push_bind(take)
        .push(" OFFSET ")
        .push_bind(offset);
    let data = rows
        .build()
        .fetch_all(&state.pool)
        .await
        .map_err(&failed_read)?
        .iter()
        .map(check_row)
        .collect::<Result<Vec<_>, _>>()
        .map_err(&failed_read)?;
    let total: i64 = filtered("SELECT COUNT(*) FROM radcheck")
        .build_query_scalar()
        .fetch_one(&state.pool)
        .await
        .map_err(&failed_read)?;
    Ok(Json(
        json!({ "success": true, "data": data, "total": total, "page": page, "limit": limit }),
    ))
}

pub async fn radcheck_create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    const FAILED: &str = "Failed to create radcheck entry";
    let body = Body::parse(&bytes).ok_or(ApiError::Unsuccessful(FAILED))?;
    let text = |name: &str| body.get(name).and_then(Value::as_str);
    let (Some(username), Some(attribute), Some(value)) =
        (text("username"), text("attribute"), text("value"))
    else {
        return Err(ApiError::Unsuccessful(FAILED));
    };
    let op = match body.get("op") {
        None => ":=",
        Some(op) => op.as_str().ok_or(ApiError::Unsuccessful(FAILED))?,
    };
    let made =
        sqlx::query("INSERT INTO radcheck (username, attribute, op, value) VALUES (?, ?, ?, ?)")
            .bind(username)
            .bind(attribute)
            .bind(op)
            .bind(value)
            .execute(&state.pool)
            .await
            .map_err(failed(FAILED))?;
    let row = sqlx::query(sqlx::AssertSqlSafe(format!("{CHECK_COLUMNS} WHERE id = ?")))
        .bind(made.last_insert_id())
        .fetch_one(&state.pool)
        .await
        .map_err(failed(FAILED))?;
    let item = check_row(&row).map_err(failed(FAILED))?;
    Ok(Json(json!({ "success": true, "data": item })))
}

pub async fn radcheck_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let params = Params::parse(query.as_deref());
    if params.non_empty("id").is_none() {
        return Err(ApiError::Unsuccessful("ID required"));
    }
    const FAILED: &str = "Failed to delete radcheck entry";
    let id = params.number("id").ok_or(ApiError::Unsuccessful(FAILED))?;
    let gone = sqlx::query("DELETE FROM radcheck WHERE id = ?")
        .bind(id)
        .execute(&state.pool)
        .await
        .map_err(failed(FAILED))?;
    if gone.rows_affected() == 0 {
        return Err(ApiError::Unsuccessful(FAILED));
    }
    Ok(Json(json!({ "success": true })))
}

async fn replies(pool: &MySqlPool, reply: &str, since: NaiveDateTime) -> Result<i64, sqlx::Error> {
    sqlx::query_scalar("SELECT COUNT(*) FROM radpostauth WHERE reply = ? AND authdate >= ?")
        .bind(reply)
        .bind(since)
        .fetch_one(pool)
        .await
}

pub async fn auth_log(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    const FAILED: &str = "Failed to fetch auth log";
    let params = Params::parse(query.as_deref());
    let limit = count(&params, "limit", 25).and_then(|n| u64::try_from(n.min(100)).ok());
    let offset = count(&params, "offset", 0).and_then(|n| u64::try_from(n).ok());
    let (Some(limit), Some(offset)) = (limit, offset) else {
        return Err(ApiError::Unsuccessful(FAILED));
    };
    let search = params.non_empty("search").map(|s| contains(&s));
    let reply = match params.get("reply") {
        Some("accept") => Some("Access-Accept"),
        Some("reject") => Some("Access-Reject"),
        _ => None,
    };
    let filtered = |start: &str| {
        let mut query = QueryBuilder::<MySql>::new(start);
        query.push(" WHERE 1 = 1");
        if let Some(search) = &search {
            query.push(" AND username LIKE ").push_bind(search.clone());
        }
        if let Some(reply) = reply {
            query.push(" AND reply = ").push_bind(reply);
        }
        query
    };
    let failed_read = failed(FAILED);
    // FreeRADIUS writes the server's wall clock, which is the company's zone.
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(&failed_read)?;
    let offset_from_utc = clock.offset();

    let mut rows = filtered("SELECT id, username, reply, authdate FROM radpostauth");
    rows.push(" ORDER BY authdate DESC LIMIT ")
        .push_bind(limit)
        .push(" OFFSET ")
        .push_bind(offset);
    let entries = rows
        .build()
        .fetch_all(&state.pool)
        .await
        .map_err(&failed_read)?
        .iter()
        .map(|row| {
            let at = row.try_get::<NaiveDateTime, _>("authdate")? - offset_from_utc;
            Ok(json!({
                "id": row.try_get::<i32, _>("id")?,
                "username": row.try_get::<String, _>("username")?,
                "reply": row.try_get::<String, _>("reply")?,
                "authdate": at.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string(),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()
        .map_err(&failed_read)?;
    let total: i64 = filtered("SELECT COUNT(*) FROM radpostauth")
        .build_query_scalar()
        .fetch_one(&state.pool)
        .await
        .map_err(&failed_read)?;
    let today = clock
        .today(Utc::now())
        .and_hms_opt(0, 0, 0)
        .ok_or(ApiError::Unsuccessful(FAILED))?;
    let accepted = replies(&state.pool, "Access-Accept", today)
        .await
        .map_err(&failed_read)?;
    let rejected = replies(&state.pool, "Access-Reject", today)
        .await
        .map_err(&failed_read)?;
    let all: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM radpostauth")
        .fetch_one(&state.pool)
        .await
        .map_err(&failed_read)?;
    Ok(Json(json!({
        "success": true,
        "entries": entries,
        "total": total,
        "stats": { "acceptToday": accepted, "rejectToday": rejected, "totalAll": all },
    })))
}

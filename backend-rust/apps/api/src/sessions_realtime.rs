//! `GET /api/sessions/realtime`: who is online right now, asked from the routers themselves. Read only.

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    extract::{RawQuery, State},
    http::HeaderMap,
};
use chrono::{DateTime, SecondsFormat, Utc};
use salfanet_domain::online;
use salfanet_integrations::mikrotik::{self, DetailedSession, Kind};
use serde_json::{Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row};

use crate::{
    AppState, admin,
    error::ApiError,
    query::Params,
    sessions_export::{length, size},
};

const FAILED: ApiError = ApiError::Failed("Internal server error");

struct Router {
    id: String,
    name: String,
    address: String,
}

async fn routers(pool: &MySqlPool, only: Option<&str>) -> Result<Vec<Router>, sqlx::Error> {
    let mut query =
        QueryBuilder::new("SELECT id, name, nasname, ipAddress FROM nas WHERE isActive = 1");
    if let Some(only) = only {
        query.push(" AND id = ").push_bind(only.to_owned());
    }
    query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            let nas: String = row.try_get("nasname")?;
            let ip: Option<String> = row.try_get("ipAddress")?;
            Ok(Router {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                address: ip.filter(|ip| !ip.is_empty()).unwrap_or(nas),
            })
        })
        .collect()
}

/// The customer of a PPPoE session.
async fn customer(pool: &MySqlPool, username: &str) -> Result<Value, sqlx::Error> {
    let row = sqlx::query(
        "SELECT u.id, u.name, u.phone, p.name AS profile
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE u.username = ? LIMIT 1",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    let profile: Option<String> = row.try_get("profile")?;
    Ok(json!({
        "id": row.try_get::<String, _>("id")?,
        "name": row.try_get::<String, _>("name")?,
        "phone": row.try_get::<String, _>("phone")?,
        "profile": profile.map(|name| json!({ "name": name })),
    }))
}

/// The voucher of a hotspot session.
async fn voucher(pool: &MySqlPool, code: &str) -> Result<Value, sqlx::Error> {
    let row = sqlx::query(
        "SELECT v.id, CAST(v.status AS CHAR) AS status, p.name AS profile
           FROM hotspot_vouchers v LEFT JOIN hotspot_profiles p ON p.id = v.profileId
          WHERE v.code = ? LIMIT 1",
    )
    .bind(code)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(Value::Null);
    };
    let profile: Option<String> = row.try_get("profile")?;
    Ok(json!({
        "id": row.try_get::<String, _>("id")?,
        "status": row.try_get::<String, _>("status")?,
        "profile": profile.map(|name| json!({ "name": name })),
    }))
}

fn matches(one: &DetailedSession, address: &str, needle: &str) -> bool {
    let has = |text: &str| text.to_lowercase().contains(needle);
    has(&one.username) || has(address) || one.mac.as_deref().is_some_and(has)
}

async fn entry(
    pool: &MySqlPool,
    router: &Router,
    one: &DetailedSession,
    address: &str,
    now: DateTime<Utc>,
) -> Result<Value, sqlx::Error> {
    let (kind, user, voucher, session_id) = match one.kind {
        // PPP has a session id of its own and always an entry id; hotspot only reports the first.
        Kind::Ppp => (
            "pppoe",
            customer(pool, &one.username).await?,
            Value::Null,
            one.session_id.as_ref().or(one.id.as_ref()),
        ),
        Kind::Hotspot => (
            "hotspot",
            Value::Null,
            voucher(pool, &one.username).await?,
            one.session_id.as_ref(),
        ),
    };
    let started = chrono::Duration::try_seconds(one.uptime_seconds)
        .and_then(|up| now.checked_sub_signed(up))
        .unwrap_or(now);
    let total = one.received.saturating_add(one.sent);
    Ok(json!({
        "id": format!("{}-{}", router.id, one.username),
        "username": one.username,
        "sessionId": session_id.map_or("", String::as_str),
        "type": kind,
        "nasIpAddress": router.address,
        "framedIpAddress": address,
        "macAddress": one.mac.as_deref().unwrap_or_default(),
        "startTime": started.to_rfc3339_opts(SecondsFormat::Millis, true),
        "duration": one.uptime_seconds,
        "durationFormatted": length(one.uptime_seconds),
        "uploadBytes": one.received,
        "downloadBytes": one.sent,
        "totalBytes": total,
        "uploadFormatted": size(one.received),
        "downloadFormatted": size(one.sent),
        "totalFormatted": size(total),
        "router": { "id": router.id, "name": router.name },
        "user": user,
        "voucher": voucher,
        "source": "realtime",
    }))
}

pub async fn realtime(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    admin::require(&state, &headers, &["sessions.view"]).await?;
    let params = Params::parse(raw.as_deref());
    let given = |name: &str| params.get(name).filter(|v| !v.is_empty());
    let failed = |error: sqlx::Error| {
        tracing::error!(%error, "realtime sessions failed");
        FAILED
    };
    let routers = routers(&state.pool, given("routerId"))
        .await
        .map_err(failed)?;
    if routers.is_empty() {
        return Ok(Json(json!({
            "sessions": [],
            "stats": { "total": 0, "hotspot": 0, "pppoe": 0, "totalBandwidth": 0, "totalBandwidthFormatted": "0 B" },
            "source": "mikrotik-api",
            "note": "No active routers found",
        })));
    }

    let kind = given("type");
    let ppp = kind.is_none_or(|k| k == "pppoe");
    let hotspot = kind.is_none_or(|k| k == "hotspot");
    let mut live = if ppp || hotspot {
        let endpoints = online::endpoints(&state.pool, routers.iter().map(|r| r.id.clone()))
            .await
            .map_err(failed)?;
        mikrotik::detailed_sessions(endpoints, ppp, hotspot).await
    } else {
        Vec::new()
    };
    // Router by router, hotspot before PPP (a stable sort keeps each router's own order).
    live.sort_by_key(|one| {
        (
            routers.iter().position(|r| r.id == one.router),
            one.kind == Kind::Ppp,
        )
    });

    let needle = given("search").map(str::to_lowercase);
    let by_id: HashMap<&str, &Router> = routers.iter().map(|r| (r.id.as_str(), r)).collect();
    let now = Utc::now();
    let mut sessions = Vec::new();
    let (mut upload, mut download, mut ppp_count) = (0i64, 0i64, 0usize);
    for one in &live {
        let Some(router) = by_id.get(one.router.as_str()) else {
            continue;
        };
        let address = one
            .address
            .as_deref()
            .or(one
                .local_address
                .as_deref()
                .filter(|_| one.kind == Kind::Ppp))
            .unwrap_or_default();
        if let Some(needle) = &needle
            && !matches(one, address, needle)
        {
            continue;
        }
        upload = upload.saturating_add(one.received);
        download = download.saturating_add(one.sent);
        ppp_count += usize::from(one.kind == Kind::Ppp);
        sessions.push(
            entry(&state.pool, router, one, address, now)
                .await
                .map_err(failed)?,
        );
    }
    let total = upload.saturating_add(download);
    let stats = json!({
        "total": sessions.len(),
        "hotspot": sessions.len() - ppp_count,
        "pppoe": ppp_count,
        "totalUpload": upload,
        "totalDownload": download,
        "totalBandwidth": total,
        "totalBandwidthFormatted": size(total),
    });
    // Keys in the legacy order.
    Ok(Json(json!({
        "sessions": sessions,
        "stats": stats,
        "source": "mikrotik-api",
        "note": "Live data from MikroTik API — no interim-update required",
        "routersQueried": routers.len(),
    })))
}

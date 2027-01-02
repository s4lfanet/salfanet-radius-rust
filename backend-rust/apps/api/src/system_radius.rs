//! `/api/system/radius`: whether FreeRADIUS runs, and its restart.

use std::{sync::Arc, time::Duration};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use salfanet_integrations::systemd;
use serde_json::{Value, json};

use crate::{AppState, admin::require_admin, collector_setoran::now_ms, error::ApiError};

const UNIT: &str = "freeradius";
const RUNNING: &str = "Active: active (running)";

/// The digits right before the first `unit`, as the legacy patterns read them.
fn amount<'a>(text: &'a str, unit: &str, spaced: bool) -> Option<&'a str> {
    text.match_indices(unit).find_map(|(at, _)| {
        let mut head = &text[..at];
        if spaced {
            head = head.trim_end();
        }
        let digits = head.len() - head.trim_end_matches(|c: char| c.is_ascii_digit()).len();
        (digits > 0).then(|| &head[head.len() - digits..])
    })
}

/// "2h 30min" out of `systemctl status`, shortened the legacy way.
fn uptime(status: &str) -> String {
    let ago = status.lines().find_map(|line| {
        let rest = line.split_once("Active: active (running) since ")?.1;
        let ago = rest.split_once("; ")?.1.split_once(" ago")?.0.trim();
        (!ago.is_empty()).then_some(ago)
    });
    let Some(ago) = ago else {
        return "Unknown".to_owned();
    };
    let (days, hours) = (amount(ago, "day", true), amount(ago, "h", false));
    let minutes = amount(ago, "min", false);
    let mut parts: Vec<String> = [(days, "d"), (hours, "h"), (minutes, "m")]
        .iter()
        .filter_map(|(value, unit)| value.map(|v| format!("{v}{unit}")))
        .collect();
    if parts.is_empty()
        && let Some(seconds) = amount(ago, "s", false)
    {
        parts.push(format!("{seconds}s"));
    }
    if parts.is_empty() {
        ago.to_owned()
    } else {
        parts.join(" ")
    }
}

pub async fn show(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_admin(&state, &headers, &["settings.view"]).await?;
    // `systemctl status` fails for a stopped service, which is answered like any other failure.
    let status = systemd::ran(&["status", UNIT]).await.unwrap_or_default();
    let active = status.contains(RUNNING);
    Ok(Json(json!({
        "success": true,
        "status": if active { "running" } else { "stopped" },
        "uptime": if active { uptime(&status) } else { "N/A".to_owned() },
    })))
}

fn refused(status: StatusCode, error: &str) -> Response {
    (status, Json(json!({ "success": false, "error": error }))).into_response()
}

pub async fn restart(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Response, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["settings.edit"]).await?;
    let Ok(body) = serde_json::from_slice::<Value>(&body) else {
        return Ok(refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Unexpected end of JSON input",
        ));
    };
    if body.get("action").and_then(Value::as_str) != Some("restart") {
        return Ok(refused(StatusCode::BAD_REQUEST, "Invalid action"));
    }
    let checked = async {
        systemd::ran(&["restart", UNIT]).await?;
        tokio::time::sleep(Duration::from_secs(2)).await;
        systemd::ran(&["status", UNIT]).await
    };
    let status = match checked.await {
        Ok(status) => status,
        Err(error) => return Ok(refused(StatusCode::INTERNAL_SERVER_ERROR, &error)),
    };
    if !status.contains(RUNNING) {
        return Ok(refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Service failed to start",
        ));
    }
    let address = ["x-forwarded-for", "x-real-ip"]
        .iter()
        .find_map(|name| {
            headers
                .get(*name)
                .and_then(|v| v.to_str().ok())
                .filter(|v| !v.is_empty())
        })
        .unwrap_or("unknown");
    let logged = sqlx::query(
        "INSERT INTO activity_logs (id, userId, username, userRole, action, description, module, status, ipAddress, createdAt)
         VALUES (?, ?, ?, ?, 'RESTART_RADIUS', 'Restarted FreeRADIUS service', 'system', 'success', ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(&admin.id)
    .bind(Some(admin.username.as_str()).filter(|u| !u.is_empty()).unwrap_or("Admin"))
    .bind(&admin.role)
    .bind(address)
    .bind(now_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = logged {
        tracing::warn!(%error, "could not write the activity log");
    }
    Ok(
        Json(json!({ "success": true, "message": "FreeRADIUS restarted successfully" }))
            .into_response(),
    )
}

#[cfg(test)]
mod tests {
    use super::uptime;

    #[test]
    fn the_age_is_shortened() {
        let line = |ago: &str| {
            format!("   Active: active (running) since Thu 2025-10-30 02:00:34 WIB; {ago} ago\n")
        };
        assert_eq!(uptime(&line("43s")), "43s");
        assert_eq!(uptime(&line("5min 43s")), "5m");
        assert_eq!(uptime(&line("2h 30min")), "2h 30m");
        assert_eq!(uptime(&line("3 days 2h")), "3d 2h");
        assert_eq!(uptime(&line("1 month 2 weeks")), "1 month 2 weeks");
        assert_eq!(uptime("Active: active (running)"), "Unknown");
    }
}

//! `/api/admin/pppoe/repair-auto-stop`: customers the old auto-stop job stopped by mistake, and their restore.

use std::{collections::HashSet, sync::Arc};

use axum::{
    Json, body::Bytes, extract::State, http::HeaderMap, http::StatusCode, response::IntoResponse,
    response::Response,
};
use chrono::{NaiveDateTime, TimeDelta};
use salfanet_domain::audit::{self, Entry};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{
    AppState, admin::require_admin, areas::client_address, collector::iso, error::ApiError,
    pppoe_status,
};

struct Invoice {
    status: String,
    due: NaiveDateTime,
    paid: Option<NaiveDateTime>,
}

struct Facts {
    postpaid: bool,
    expired: Option<NaiveDateTime>,
    stopped: NaiveDateTime,
    suspended: bool,
    /// The latest twelve, by due date.
    invoices: Vec<Invoice>,
}

/// Why a stop looks wrong; empty when it does not.
fn reasons(facts: &Facts) -> Vec<&'static str> {
    let limit = facts.stopped - TimeDelta::days(30);
    let mut reasons = Vec::new();
    if facts.suspended {
        reasons.push("Sedang/pernah cuti (suspend request disetujui)");
    }
    let unpaid = facts
        .invoices
        .iter()
        .any(|i| i.status == "OVERDUE" || i.status == "PENDING");
    let recent = facts.stopped - TimeDelta::days(35);
    if !unpaid
        && facts
            .invoices
            .iter()
            .any(|i| i.status == "PAID" && i.paid.is_some_and(|at| at >= recent))
    {
        reasons
            .push("Tidak ada tagihan tertunggak, ada pembayaran \u{2264}35 hari sebelum di-stop");
    }
    if facts.postpaid {
        if !facts
            .invoices
            .iter()
            .any(|i| i.status == "OVERDUE" && i.due < limit)
        {
            reasons.push("POSTPAID tanpa invoice OVERDUE >30 hari");
        }
    } else if facts.expired.is_none_or(|at| at >= limit) {
        reasons.push("PREPAID belum expired >30 hari saat di-stop");
    }
    reasons
}

struct Candidate {
    id: String,
    stopped: NaiveDateTime,
    body: Value,
}

async fn candidates(pool: &MySqlPool) -> Result<Vec<Candidate>, sqlx::Error> {
    let stopped = sqlx::query(
        "SELECT u.id, u.username, u.name, u.customer_id, CAST(u.subscriptionType AS CHAR) AS kind, u.expiredAt,
                u.updatedAt,
                EXISTS(SELECT 1 FROM suspend_requests s
                        WHERE s.userId = u.id AND s.status IN ('APPROVED', 'COMPLETED')) AS suspended
           FROM pppoe_users u WHERE u.status = 'stop'",
    )
    .fetch_all(pool)
    .await?;
    let mut found = Vec::new();
    for row in &stopped {
        let id: String = row.try_get("id")?;
        let username: String = row.try_get("username")?;
        let invoices = sqlx::query(
            "SELECT CAST(status AS CHAR) AS status, dueDate, paidAt FROM invoices
              WHERE userId = ? ORDER BY dueDate DESC LIMIT 12",
        )
        .bind(&id)
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            Ok(Invoice {
                status: row.try_get("status")?,
                due: row.try_get("dueDate")?,
                paid: row.try_get("paidAt")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
        let facts = Facts {
            postpaid: row.try_get::<String, _>("kind")? == "POSTPAID",
            expired: row.try_get("expiredAt")?,
            stopped: row.try_get("updatedAt")?,
            suspended: row.try_get::<i64, _>("suspended")? != 0,
            invoices,
        };
        let why = reasons(&facts);
        if why.is_empty() {
            continue;
        }
        // The status route logs a manual stop; the auto-stop job never did under this action.
        let manual: i64 = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM activity_logs
              WHERE action = 'status_change' AND INSTR(description, ?) > 0 AND RIGHT(description, 7) = 'to stop')",
        )
        .bind(format!("Changed user {username} status from"))
        .fetch_one(pool)
        .await?;
        let body = json!({
            "id": id,
            "username": username,
            "name": row.try_get::<String, _>("name")?,
            "customerId": row.try_get::<Option<String>, _>("customer_id")?,
            "subscriptionType": row.try_get::<String, _>("kind")?,
            "expiredAt": iso(facts.expired),
            "stoppedAt": iso(Some(facts.stopped)),
            "reasons": why,
            "manualStop": manual != 0,
        });
        found.push(Candidate {
            id,
            stopped: facts.stopped,
            body,
        });
    }
    found.sort_by_key(|c| std::cmp::Reverse(c.stopped));
    Ok(found)
}

fn failed(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "auto-stop repair failed");
    ApiError::Message("Failed".to_owned())
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_admin(&state, &headers, &["customers.edit"]).await?;
    let data: Vec<Value> = candidates(&state.pool)
        .await
        .map_err(failed)?
        .into_iter()
        .map(|c| c.body)
        .collect();
    Ok(Json(json!({ "success": true, "data": data })))
}

pub async fn repair(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.edit"]).await?;
    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
    let ids: Option<Vec<&str>> = body
        .get("userIds")
        .and_then(Value::as_array)
        .filter(|ids| !ids.is_empty())
        .and_then(|ids| ids.iter().map(Value::as_str).collect());
    let Some(ids) = ids else {
        let error = json!({ "success": false, "error": "userIds (string[]) wajib diisi" });
        return Ok((StatusCode::BAD_REQUEST, Json(error)).into_response());
    };
    // Only customers the list flags; activating any other stopped customer is the ordinary status change.
    let allowed: HashSet<String> = candidates(&state.pool)
        .await
        .map_err(failed)?
        .into_iter()
        .map(|c| c.id)
        .collect();
    let email: Option<String> = sqlx::query_scalar("SELECT email FROM admin_users WHERE id = ?")
        .bind(&admin.id)
        .fetch_optional(&state.pool)
        .await
        .map_err(failed)?
        .flatten();
    let mut results = Vec::new();
    let mut restored = 0;
    for id in ids {
        let refused =
            |message: String| json!({ "username": id, "restored": false, "message": message });
        if !allowed.contains(id) {
            results.push(refused("Bukan kandidat perbaikan Auto Stop".to_owned()));
            continue;
        }
        let done = match pppoe_status::restore(&state, id, "stop").await {
            Ok(Some(done)) => done,
            Ok(None) => {
                results.push(refused("user not found".to_owned()));
                continue;
            }
            Err(error) => {
                tracing::warn!(%error, "customer not restored");
                results.push(refused("Failed".to_owned()));
                continue;
            }
        };
        if done.restored {
            restored += 1;
            audit::record(
                &state.pool,
                Entry {
                    username: email
                        .as_deref()
                        .filter(|e| !e.is_empty())
                        .unwrap_or("system"),
                    role: Some(&admin.role),
                    action: "status_change",
                    description: format!(
                        "Repair auto-stop: user {} status from stop to active",
                        done.username
                    ),
                    module: "pppoe",
                    ip_address: Some(&client_address(&headers)),
                    metadata: Some(json!({ "userId": id, "repair": "auto_stop" })),
                },
            )
            .await;
        }
        results.push(json!({ "username": done.username, "restored": done.restored, "message": done.message }));
    }
    Ok(Json(json!({ "success": true, "restored": restored, "results": results })).into_response())
}

#[cfg(test)]
mod tests {
    use super::{Facts, Invoice, reasons};

    #[test]
    fn a_stop_is_questioned_only_with_a_reason() {
        let day = |text: &str| text.parse().unwrap_or_default();
        let mut facts = Facts {
            postpaid: false,
            expired: Some(day("2026-01-01T00:00:00")),
            stopped: day("2026-06-01T00:00:00"),
            suspended: false,
            invoices: Vec::new(),
        };
        assert!(reasons(&facts).is_empty());
        facts.invoices.push(Invoice {
            status: "PAID".to_owned(),
            due: day("2026-05-01T00:00:00"),
            paid: Some(day("2026-05-20T00:00:00")),
        });
        assert_eq!(reasons(&facts).len(), 1);
        facts.postpaid = true;
        assert_eq!(reasons(&facts).len(), 2);
    }
}

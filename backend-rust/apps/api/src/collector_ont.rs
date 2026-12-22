//! `/api/collector/ont-removals`: the "cabut ONT" tasks an admin gave to a collector.
//!
//! Database half only. Not in Rust yet: the web push to a technician who shares a task, the web push and FCM to the
//! collector, and the push to the admin apps; every notice here is the row for the bell and nothing more.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{Datelike, NaiveDate, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    body::Body,
    collector::{INTERNAL, iso, signed_in},
    collector_setoran::{notify, notify_admins, now_ms},
    error::ApiError,
};

/// A customer can only have their ONT pulled while the service is cut off.
const ELIGIBLE: [&str; 2] = ["suspended", "isolated"];

fn rejected(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

fn text(row: &MySqlRow, name: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(name).ok().flatten()
}

fn date(row: &MySqlRow, name: &str) -> Option<NaiveDateTime> {
    row.try_get::<Option<NaiveDateTime>, _>(name).ok().flatten()
}

/// `reconcileOntTasks`: cancel pending tasks whose customer is no longer cut off (paid, re-activated, or deleted).
/// `usernames` narrows it to those customers' tasks.
async fn reconcile(pool: &MySqlPool, usernames: Option<&[String]>) -> Result<(), sqlx::Error> {
    let mut query = QueryBuilder::new(
        "SELECT id, username, assigned_collector_id FROM ont_removal_tasks WHERE status = 'PENDING'",
    );
    if let Some(names) = usernames {
        query.push(" AND username IN (");
        let mut list = query.separated(", ");
        for name in names {
            list.push_bind(name);
        }
        query.push(")");
    }
    let pending = query.build().fetch_all(pool).await?;
    if pending.is_empty() {
        return Ok(());
    }

    let names: HashSet<String> = pending.iter().filter_map(|t| text(t, "username")).collect();
    let mut users =
        QueryBuilder::new("SELECT username, status FROM pppoe_users WHERE username IN (");
    let mut list = users.separated(", ");
    for name in &names {
        list.push_bind(name);
    }
    users.push(")");
    let status: HashMap<String, String> = users
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .filter_map(|u| Some((text(u, "username")?, text(u, "status").unwrap_or_default())))
        .collect();

    let stale: Vec<&MySqlRow> = pending
        .iter()
        .filter(|t| {
            let state = text(t, "username").and_then(|n| status.get(&n).cloned());
            !state.is_some_and(|s| ELIGIBLE.contains(&s.as_str()))
        })
        .collect();
    if stale.is_empty() {
        return Ok(());
    }

    let now = now_ms();
    let mut update = QueryBuilder::new(
        "UPDATE ont_removal_tasks SET status = 'CANCELLED', cancelReason = 'Pelanggan berlangganan kembali', cancelled_by = 'system', cancelledAt = ",
    );
    update.push_bind(now);
    update.push(", updatedAt = ");
    update.push_bind(now);
    update.push(" WHERE status = 'PENDING' AND id IN (");
    let mut ids = update.separated(", ");
    for task in &stale {
        ids.push_bind(text(task, "id").unwrap_or_default());
    }
    update.push(")");
    update.build().execute(pool).await?;

    for task in stale {
        let Some(collector) = text(task, "assigned_collector_id").filter(|c| !c.is_empty()) else {
            continue;
        };
        let username = text(task, "username").unwrap_or_default();
        notify(
            pool,
            &collector,
            "ont-task-cancelled",
            "Tugas Cabut ONT Dibatalkan",
            &format!(
                "Tugas cabut ONT untuk {username} dibatalkan otomatis karena pelanggan berlangganan kembali."
            ),
            "/collector/ont",
        )
        .await;
    }
    Ok(())
}

/// `new Date(y, m - 1, 1).toISOString().slice(0, 7)`: local midnight on the first of the previous month, read as
/// UTC. East of Greenwich that instant is still in the month before it, so the legacy "last month" is two months back
/// in Jakarta. Copied as is, so that both backends show the same figure.
fn legacy_last_month(clock: &CompanyClock, today: NaiveDate) -> Option<String> {
    let previous = today.with_day(1)?.pred_opt()?.with_day(1)?;
    let day = previous.format("%Y-%m-%d").to_string();
    let (start, _) = clock.days(&day, &day)?;
    Some(start.format("%Y-%m").to_string())
}

/// `GET /api/collector/ont-removals`
pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let collector = signed_in(&state, &headers).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    reconcile(&state.pool, None).await.map_err(fail)?;

    let tasks = sqlx::query(
        "SELECT id, username, assigned_technician_id, reason, status, createdAt, completedAt, completedNotes,
                completed_by_role, cancelReason
           FROM ont_removal_tasks WHERE assigned_collector_id = ? ORDER BY createdAt DESC LIMIT 100",
    )
    .bind(&collector.id)
    .fetch_all(&state.pool)
    .await
    .map_err(fail)?;

    let names: HashSet<String> = tasks.iter().filter_map(|t| text(t, "username")).collect();
    let mut customers: HashMap<String, MySqlRow> = HashMap::new();
    if !names.is_empty() {
        let mut query = QueryBuilder::new(
            "SELECT u.username, u.name, u.customer_id, u.phone, u.address, u.status, p.name AS profile_name, a.name AS area_name
               FROM pppoe_users u
               LEFT JOIN pppoe_profiles p ON p.id = u.profileId
               LEFT JOIN pppoe_areas a ON a.id = u.areaId
              WHERE u.username IN (",
        );
        let mut list = query.separated(", ");
        for name in &names {
            list.push_bind(name);
        }
        query.push(")");
        for row in query.build().fetch_all(&state.pool).await.map_err(fail)? {
            if let Some(name) = text(&row, "username") {
                customers.insert(name, row);
            }
        }
    }

    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let now = Utc::now();
    let this_month = now.format("%Y-%m").to_string();
    let last_month =
        legacy_last_month(&clock, clock.today(now)).ok_or(ApiError::Failed(INTERNAL))?;
    let done_in = |month: &str| {
        tasks
            .iter()
            .filter(|t| {
                text(t, "status").as_deref() == Some("COMPLETED")
                    && date(t, "completedAt")
                        .is_some_and(|d| d.format("%Y-%m").to_string() == month)
            })
            .count()
    };
    let (done_this, done_last) = (done_in(&this_month), done_in(&last_month));

    let mut enriched: Vec<(bool, Value)> = tasks
        .iter()
        .map(|t| {
            let username = text(t, "username").unwrap_or_default();
            let customer = customers.get(&username);
            let from = |name: &str| customer.and_then(|c| text(c, name));
            let non_empty = |name: &str| from(name).filter(|v| !v.is_empty());
            let status = text(t, "status").unwrap_or_default();
            (
                status == "PENDING",
                json!({
                    "id": text(t, "id"),
                    "username": username,
                    "fullname": non_empty("name").unwrap_or_else(|| username.clone()),
                    "customerId": non_empty("customer_id"),
                    "phone": from("phone").unwrap_or_default(),
                    "address": from("address").unwrap_or_default(),
                    "profileName": from("profile_name").unwrap_or_default(),
                    "areaName": from("area_name"),
                    "customerStatus": non_empty("status"),
                    "reason": text(t, "reason"),
                    "status": status,
                    "createdAt": iso(date(t, "createdAt")),
                    "completedAt": iso(date(t, "completedAt")),
                    "completedNotes": text(t, "completedNotes"),
                    "completedByRole": text(t, "completed_by_role"),
                    "cancelReason": text(t, "cancelReason"),
                    "withTechnician": text(t, "assigned_technician_id").is_some_and(|v| !v.is_empty()),
                }),
            )
        })
        .collect();
    // Open tasks first, then the rest newest first (the sort is stable, like JavaScript's).
    enriched.sort_by_key(|(pending, _)| !pending);
    let pending = enriched.iter().filter(|(p, _)| *p).count();

    Ok(Json(json!({
        "tasks": enriched.into_iter().map(|(_, v)| v).collect::<Vec<_>>(),
        "pending": pending,
        "thisMonth": done_this,
        "lastMonth": done_last,
    })))
}

/// `POST /api/collector/ont-removals`: not allowed any more, only an admin orders a removal.
pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    signed_in(&state, &headers).await?;
    Err(rejected(
        StatusCode::FORBIDDEN,
        "Cabut ONT hanya bisa diperintahkan oleh admin. Kerjakan tugas yang diberikan di menu Cabut ONT.",
    ))
}

/// The first 80 UTF-16 units, like `String.slice(0, 80)` (a pair is never split).
pub(crate) fn clip80(text: &str) -> String {
    let mut units = 0;
    let mut out = String::new();
    for c in text.chars() {
        units += c.len_utf16();
        if units > 80 {
            break;
        }
        out.push(c);
    }
    out
}

const TASK: &str = "SELECT id, username, assigned_technician_id, assigned_collector_id, status, reason, created_by_id,
        createdAt, updatedAt, completedAt, completedNotes, cancelReason, cancelled_by, cancelledAt, completed_by_id,
        completed_by_role FROM ont_removal_tasks WHERE id = ?";

fn task_json(row: &MySqlRow) -> Value {
    json!({
        "id": text(row, "id"),
        "username": text(row, "username"),
        "assignedTechnicianId": text(row, "assigned_technician_id"),
        "assignedCollectorId": text(row, "assigned_collector_id"),
        "status": text(row, "status"),
        "reason": text(row, "reason"),
        "createdById": text(row, "created_by_id"),
        "createdAt": iso(date(row, "createdAt")),
        "updatedAt": iso(date(row, "updatedAt")),
        "completedAt": iso(date(row, "completedAt")),
        "completedNotes": text(row, "completedNotes"),
        "cancelReason": text(row, "cancelReason"),
        "cancelledBy": text(row, "cancelled_by"),
        "cancelledAt": iso(date(row, "cancelledAt")),
        "completedById": text(row, "completed_by_id"),
        "completedByRole": text(row, "completed_by_role"),
    })
}

/// `PATCH /api/collector/ont-removals/:id`: `{ action: 'complete' | 'cancel', notes? }`
pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let collector = signed_in(&state, &headers).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(INTERNAL))?;

    let action = body.get("action").and_then(Value::as_str);
    let complete = match action {
        Some("complete") => true,
        Some("cancel") => false,
        _ => {
            return Err(rejected(
                StatusCode::BAD_REQUEST,
                "action harus complete atau cancel",
            ));
        }
    };
    let notes = body
        .get("notes")
        .and_then(Value::as_str)
        .map_or("", str::trim)
        .to_owned();
    if !complete && notes.is_empty() {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Alasan wajib diisi jika tugas tidak bisa dikerjakan",
        ));
    }

    let Some(task) = sqlx::query(TASK)
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .map_err(fail)?
    else {
        return Err(rejected(StatusCode::NOT_FOUND, "Task tidak ditemukan"));
    };
    if text(&task, "assigned_collector_id").as_deref() != Some(collector.id.as_str()) {
        return Err(rejected(
            StatusCode::FORBIDDEN,
            "Anda tidak ditugaskan pada task ini",
        ));
    }
    let username = text(&task, "username").unwrap_or_default();

    // The customer may have paid or been re-activated since the task was made.
    reconcile(&state.pool, Some(std::slice::from_ref(&username)))
        .await
        .map_err(fail)?;
    let current = sqlx::query(TASK)
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .map_err(fail)?;
    let Some(current) = current.filter(|c| text(c, "status").as_deref() == Some("PENDING")) else {
        let cancelled = sqlx::query(
            "SELECT cancelReason FROM ont_removal_tasks WHERE id = ? AND status = 'CANCELLED'",
        )
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .map_err(fail)?;
        let message = match cancelled {
            Some(row) => match text(&row, "cancelReason").filter(|r| !r.is_empty()) {
                Some(reason) => format!("Tugas sudah dibatalkan: {reason}"),
                None => "Tugas sudah dibatalkan".to_owned(),
            },
            None => "Task sudah tidak pending".to_owned(),
        };
        return Err(rejected(StatusCode::BAD_REQUEST, &message));
    };
    drop(current);

    // Only while still pending, so a technician finishing at the same moment wins cleanly.
    let now = now_ms();
    let claimed = if complete {
        sqlx::query(
            "UPDATE ont_removal_tasks SET status = 'COMPLETED', completedAt = ?, completedNotes = ?, completed_by_id = ?,
                    completed_by_role = 'collector', updatedAt = ? WHERE id = ? AND status = 'PENDING'",
        )
        .bind(now)
        .bind(Some(notes.as_str()).filter(|n| !n.is_empty()))
        .bind(&collector.id)
        .bind(now)
        .bind(&id)
        .execute(&state.pool)
        .await
    } else {
        sqlx::query(
            "UPDATE ont_removal_tasks SET status = 'CANCELLED', cancelled_by = ?, cancelledAt = ?, cancelReason = ?,
                    updatedAt = ? WHERE id = ? AND status = 'PENDING'",
        )
        .bind(&collector.id)
        .bind(now)
        .bind(&notes)
        .bind(now)
        .bind(&id)
        .execute(&state.pool)
        .await
    }
    .map_err(fail)?;
    if claimed.rows_affected() == 0 {
        return Err(rejected(
            StatusCode::CONFLICT,
            "Task sudah diselesaikan atau dibatalkan oleh pihak lain",
        ));
    }

    let snippet = clip80(&notes);
    let (title, message) = if complete {
        let tail = if notes.is_empty() {
            String::new()
        } else {
            format!(": {snippet}")
        };
        (
            "ONT Sudah Dicabut",
            format!(
                "{} melaporkan ONT {username} sudah dicabut{tail}.",
                collector.name
            ),
        )
    } else {
        (
            "Tugas Cabut ONT Tidak Bisa Dikerjakan",
            format!(
                "{} tidak bisa mengerjakan cabut ONT {username}: {snippet}.",
                collector.name
            ),
        )
    };
    notify_admins(
        &state.pool,
        "ont_task_update",
        title,
        &message,
        "/admin/ont-removal-tasks",
    )
    .await;

    let updated = sqlx::query(TASK)
        .bind(&id)
        .fetch_optional(&state.pool)
        .await
        .map_err(fail)?;
    Ok(Json(json!({
        "success": true,
        "task": updated.as_ref().map_or(Value::Null, task_json),
    })))
}

#[cfg(test)]
mod tests {
    use super::{CompanyClock, NaiveDate, clip80, legacy_last_month};

    #[test]
    fn last_month_is_read_the_legacy_way() {
        let today = NaiveDate::from_ymd_opt(2026, 12, 22).unwrap_or_default();
        let month = |zone| legacy_last_month(&CompanyClock::new(zone), today);
        assert_eq!(month(chrono_tz::Asia::Jakarta).as_deref(), Some("2026-10"));
        assert_eq!(month(chrono_tz::UTC).as_deref(), Some("2026-11"));
    }

    #[test]
    fn clips_by_utf16_units_like_slice() {
        assert_eq!(clip80("abc"), "abc");
        assert_eq!(clip80(&"é".repeat(100)).chars().count(), 80);
        // 79 units, then a pair that needs two: the pair does not fit and is dropped, not split.
        let text = format!("{}😀zz", "a".repeat(79));
        assert_eq!(clip80(&text), "a".repeat(79));
        let fits = format!("{}😀zz", "a".repeat(78));
        assert_eq!(clip80(&fits), format!("{}😀", "a".repeat(78)));
    }
}

//! `POST /api/collector/promise`: a collector records a customer's promise to pay, with the GPS fix of the visit.
//!
//! Only the database half of the legacy route is here: the promise row, the customer's status back to active, the
//! RADIUS rows of an isolated customer and the admin's bell. With `RUST_ROUTER_ACCESS_ENABLED=true` it also gives
//! the access back on the router (`router_access`). Not in Rust yet:
//!   - the web push to the customer's browser; the phone apps do get theirs.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Datelike, Utc};
use chrono_tz::Asia::Jakarta;
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{
    AppState,
    body::{Body, WrongType, text as body_text, truthy},
    collector::{INTERNAL, iso, signed_in},
    collector_pay::{scope_allows, text},
    collector_setoran::now_ms,
    error::ApiError,
    js_date::parse_js_date,
    push::{self, notify_admins},
    router_access,
};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agu", "Sep", "Okt", "Nov", "Des",
];

fn rejected(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

/// `toLocaleDateString('id-ID', { day: '2-digit', month: 'short', year: 'numeric', timeZone: 'Asia/Jakarta' })`
fn indonesian_date(at: DateTime<Utc>) -> String {
    let day = at.with_timezone(&Jakarta).date_naive();
    format!(
        "{:02} {} {}",
        day.day(),
        MONTHS[day.month0() as usize],
        day.year()
    )
}

/// `POST /api/collector/promise`
pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let collector = signed_in(&state, &headers).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(INTERNAL))?;

    if !body.has("userId") {
        return Err(rejected(StatusCode::BAD_REQUEST, "userId is required"));
    }
    let Some(date_field) = body.get("promiseDate").filter(|v| truthy(v)) else {
        return Err(rejected(StatusCode::BAD_REQUEST, "promiseDate is required"));
    };
    let (Some(latitude), Some(longitude)) = (
        body.get("latitude").filter(|v| v.is_number()),
        body.get("longitude").filter(|v| v.is_number()),
    ) else {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Lokasi GPS wajib diisi — aktifkan izin lokasi di perangkat Anda",
        ));
    };
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let Some(promise_date) = parse_js_date(date_field, clock.offset()) else {
        return Err(rejected(StatusCode::BAD_REQUEST, "Invalid promiseDate"));
    };
    if promise_date <= Utc::now() {
        return Err(rejected(
            StatusCode::BAD_REQUEST,
            "Tanggal janji harus di masa depan",
        ));
    }

    // A truthy id that is not a string is refused by the legacy database layer: a 500.
    let Ok(Some(user_id)) = body_text(&body, "userId") else {
        return Err(ApiError::Failed(INTERNAL));
    };
    let user = customer(&state.pool, &user_id).await.map_err(fail)?;
    let Some(user) = user else {
        return Err(rejected(StatusCode::NOT_FOUND, "User not found"));
    };
    let username = text(&user, "username").unwrap_or_default();

    let allowed = scope_allows(
        &state.pool,
        &collector.id,
        text(&user, "areaId").as_deref(),
        text(&user, "routerId").as_deref(),
    )
    .await
    .map_err(fail)?;
    if !allowed {
        return Err(rejected(
            StatusCode::FORBIDDEN,
            "Pelanggan ini bukan di area atau router Anda",
        ));
    }

    let active: Option<(String,)> = sqlx::query_as(
        "SELECT id FROM payment_promises WHERE pppoe_user_id = ? AND status = 'active' LIMIT 1",
    )
    .bind(&user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(fail)?;
    if active.is_some() {
        return Err(rejected(
            StatusCode::CONFLICT,
            "Pelanggan sudah memiliki janji bayar aktif. Batalkan dahulu jika ingin membuat yang baru.",
        ));
    }

    let invoice_id = match body_text(&body, "invoiceId") {
        Ok(id) => id,
        Err(WrongType) => return Err(ApiError::Failed(INTERNAL)),
    };
    if let Some(id) = &invoice_id {
        let owner: Option<(Option<String>,)> =
            sqlx::query_as("SELECT userId FROM invoices WHERE id = ?")
                .bind(id)
                .fetch_optional(&state.pool)
                .await
                .map_err(fail)?;
        if owner.is_none_or(|(owner,)| owner.as_deref() != Some(user_id.as_str())) {
            return Err(rejected(
                StatusCode::BAD_REQUEST,
                "Invalid invoiceId for this user",
            ));
        }
    }

    // `notes?.trim() || null`: null or missing is nothing, a string is trimmed, any other type throws.
    let notes = match body.get("notes") {
        None | Some(Value::Null) => None,
        Some(Value::String(s)) => Some(s.trim().to_owned()).filter(|s| !s.is_empty()),
        Some(_) => return Err(ApiError::Failed(INTERNAL)),
    };

    let now = now_ms();
    let id = uuid::Uuid::new_v4().to_string();
    let promise_at = promise_date.naive_utc();
    sqlx::query(
        "INSERT INTO payment_promises (id, pppoe_user_id, invoice_id, promiseDate, notes, status, created_by_admin_id,
                                       created_by_role, latitude, longitude, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, 'active', ?, 'collector', ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(&user_id)
    .bind(&invoice_id)
    .bind(promise_at)
    .bind(&notes)
    .bind(&collector.id)
    .bind(latitude.as_f64())
    .bind(longitude.as_f64())
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await
    .map_err(fail)?;

    if text(&user, "status").as_deref() == Some("isolated") {
        sqlx::query("UPDATE pppoe_users SET status = 'active', updatedAt = ? WHERE id = ?")
            .bind(now_ms())
            .bind(&user_id)
            .execute(&state.pool)
            .await
            .map_err(fail)?;
        let_in(&state, &user, true).await;
    }

    let until = indonesian_date(promise_date);
    notify_admins(
        &state,
        "payment_promise",
        "Janji Bayar dari Kolektor",
        &format!(
            "{} mencatat janji bayar {username} sampai {until}.",
            collector.name
        ),
        "/admin/isolated-users",
    )
    .await;
    push::customer_info(
        &state,
        &user_id,
        "Janji Bayar Tercatat",
        &format!(
            "Janji bayar Anda tercatat sampai {until}. Mohon lunasi sebelum tanggal itu agar layanan tidak diisolir."
        ),
    )
    .await;

    Ok((
        StatusCode::CREATED,
        Json(json!({
            "success": true,
            "message": "Janji bayar tercatat dengan lokasi GPS. Akses internet dibuka hingga tanggal janji.",
            "promise": {
                "id": id,
                "pppoeUserId": user_id,
                "invoiceId": invoice_id,
                "promiseDate": iso(Some(promise_at)),
                "notes": notes,
                "status": "active",
                "createdByAdminId": collector.id,
                "createdByRole": "collector",
                "latitude": latitude,
                "longitude": longitude,
                "createdAt": iso(Some(now)),
                "updatedAt": iso(Some(now)),
            },
        })),
    ))
}

/// The customer a promise is about, with what [`let_in`] needs.
pub(crate) async fn customer(
    pool: &MySqlPool,
    id: &str,
) -> Result<Option<sqlx::mysql::MySqlRow>, sqlx::Error> {
    sqlx::query(
        "SELECT u.id, u.username, u.password, u.ipAddress, u.status, u.areaId, u.routerId,
                p.groupName, r.id AS router_id
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN nas r ON r.id = u.routerId
          WHERE u.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

/// Lets an isolated customer back in. Best effort, as in the legacy routes: the promise stands whatever happens here.
pub(crate) async fn let_in(state: &AppState, user: &sqlx::mysql::MySqlRow, kick: bool) {
    if let Err(error) = restore_radius(&state.pool, user).await {
        tracing::warn!(%error, "RADIUS restore after a promise failed");
        return;
    }
    let username = text(user, "username").unwrap_or_default();
    let group = text(user, "groupName").unwrap_or_default();
    if !group.is_empty() {
        router_access::reopen(
            state,
            router_access::Customer {
                username: &username,
                password: &text(user, "password").unwrap_or_default(),
                group: &group,
                router_id: text(user, "router_id").as_deref(),
                hotspot_if_typed: None,
                kick,
            },
        )
        .await;
    }
    router_access::disconnect(state, &username).await;
}

/// The RADIUS half of un-isolating a customer: the forced reject and the reject message go, the password, the real
/// group and the fixed address come back. Every row is scoped to the customer's router when they have one.
async fn restore_radius(pool: &MySqlPool, user: &sqlx::mysql::MySqlRow) -> Result<(), sqlx::Error> {
    let username = text(user, "username").unwrap_or_default();
    let password = text(user, "password").unwrap_or_default();
    let address = text(user, "ipAddress").filter(|ip| !ip.is_empty());
    let nas = user
        .try_get::<Option<String>, _>("router_id")
        .ok()
        .flatten();
    let nas = nas.as_deref();
    for (table, attribute) in [
        ("radcheck", "Auth-Type"),
        ("radcheck", "NAS-IP-Address"),
        ("radreply", "Reply-Message"),
    ] {
        let sql = if table == "radcheck" {
            "DELETE FROM radcheck WHERE username = ? AND attribute = ? AND (? IS NULL OR nas_identifier = ?)"
        } else {
            "DELETE FROM radreply WHERE username = ? AND attribute = ? AND (? IS NULL OR nas_identifier = ?)"
        };
        sqlx::query(sql)
            .bind(&username)
            .bind(attribute)
            .bind(nas)
            .bind(nas)
            .execute(pool)
            .await?;
    }
    let Some(group) = text(user, "groupName").filter(|g| !g.is_empty()) else {
        return Ok(());
    };
    sqlx::query(
        "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
         VALUES (?, 'Cleartext-Password', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
    )
    .bind(&username)
    .bind(&password)
    .bind(nas)
    .bind(&password)
    .execute(pool)
    .await?;
    sqlx::query(
        "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&username)
    .bind(nas)
    .bind(nas)
    .execute(pool)
    .await?;
    sqlx::query(
        "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, 1, ?)",
    )
    .bind(&username)
    .bind(&group)
    .bind(nas)
    .execute(pool)
    .await?;
    if let Some(ip) = address {
        sqlx::query(
            "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
             VALUES (?, 'Framed-IP-Address', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
        )
        .bind(&username)
        .bind(&ip)
        .bind(nas)
        .bind(&ip)
        .execute(pool)
        .await?;
    }
    Ok(())
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use chrono::TimeDelta;

    use super::*;

    #[test]
    fn formats_the_date_like_id_id() {
        let at = parse_js_date(&json!("2026-12-05T20:00:00Z"), TimeDelta::zero()).unwrap();
        // 20:00 UTC is already the 6th in Jakarta.
        assert_eq!(indonesian_date(at), "06 Des 2026");
        assert_eq!(
            indonesian_date(
                parse_js_date(&json!("2027-08-17T03:00:00Z"), TimeDelta::zero()).unwrap()
            ),
            "17 Agu 2027"
        );
        assert_eq!(
            indonesian_date(
                parse_js_date(&json!("2027-05-02T03:00:00Z"), TimeDelta::zero()).unwrap()
            ),
            "02 Mei 2027"
        );
    }
}

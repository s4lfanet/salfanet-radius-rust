//! `POST /api/collector/promise`: a collector records a customer's promise to pay, with the GPS fix of the visit.
//!
//! Only the database half of the legacy route is here: the promise row, the customer's status back to active, the
//! RADIUS rows of an isolated customer and the admin's bell. Not in Rust yet, so an isolated customer who gets a
//! promise through this route stays cut off on the router until something else restores them:
//!   - re-enabling the PPP secret on the MikroTik and kicking the session,
//!   - the CoA disconnect,
//!   - the web push and FCM to the customer ("Janji Bayar Tercatat") and the FCM push to the admin apps.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Datelike, NaiveDate, Utc};
use chrono_tz::Asia::Jakarta;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::{
    AppState,
    body::{Body, WrongType, text as body_text, truthy},
    collector::{INTERNAL, iso, signed_in},
    collector_pay::{scope_allows, text},
    collector_setoran::now_ms,
    error::ApiError,
};

const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agu", "Sep", "Okt", "Nov", "Des",
];

fn rejected(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

/// `new Date(value)` for what a client can send. Strings are read as ISO 8601 (`2026-12-31`, with or without a time
/// and an offset; a time without an offset is read as UTC, where Node reads it in the server's zone), numbers as
/// milliseconds, `true` as 1 ms. Anything else, and any other date format, counts as an invalid date.
fn parse_js_date(value: &Value) -> Option<DateTime<Utc>> {
    match value {
        Value::String(s) => parse_iso(s),
        Value::Number(n) => {
            let ms = n.as_f64()?;
            if !ms.is_finite() || ms.abs() > 8.64e15 {
                return None;
            }
            #[allow(clippy::cast_possible_truncation)]
            DateTime::from_timestamp_millis(ms.trunc() as i64)
        }
        Value::Bool(true) => DateTime::from_timestamp_millis(1),
        _ => None,
    }
}

fn digits(part: &str, len: usize) -> Option<u32> {
    if part.len() == len && part.bytes().all(|b| b.is_ascii_digit()) {
        part.parse().ok()
    } else {
        None
    }
}

fn parse_iso(s: &str) -> Option<DateTime<Utc>> {
    let (date, rest) = match s.split_once(['T', ' ']) {
        Some((d, r)) => (d, Some(r)),
        None => (s, None),
    };
    let mut parts = date.split('-');
    let year = digits(parts.next()?, 4)?;
    let month = digits(parts.next()?, 2)?;
    let day = digits(parts.next()?, 2)?;
    if parts.next().is_some() {
        return None;
    }
    let date = NaiveDate::from_ymd_opt(i32::try_from(year).ok()?, month, day)?;
    let Some(rest) = rest else {
        return Some(date.and_hms_opt(0, 0, 0)?.and_utc());
    };
    // `Z`, `+HH:MM`, `-HH:MM` or nothing.
    let (clock, offset_secs) = if let Some(c) = rest.strip_suffix('Z') {
        (c, 0)
    } else if let Some(at) = rest.rfind(['+', '-']) {
        let (c, zone) = rest.split_at(at);
        let sign = if zone.starts_with('-') { -1 } else { 1 };
        let (h, m) = zone[1..].split_once(':')?;
        (
            c,
            sign * (i64::from(digits(h, 2)?) * 3600 + i64::from(digits(m, 2)?) * 60),
        )
    } else {
        (rest, 0)
    };
    let mut fields = clock.split(':');
    let hour = digits(fields.next()?, 2)?;
    let minute = digits(fields.next()?, 2)?;
    let (second, millis) = match fields.next() {
        None => (0, 0),
        Some(sec) => {
            let (whole, fraction) = sec.split_once('.').unwrap_or((sec, ""));
            let frac = if fraction.is_empty() {
                0
            } else if fraction.bytes().all(|b| b.is_ascii_digit()) {
                digits(&format!("{:0<3}", &fraction[..fraction.len().min(3)]), 3)?
            } else {
                return None;
            };
            (digits(whole, 2)?, frac)
        }
    };
    if fields.next().is_some() {
        return None;
    }
    let local = date.and_hms_milli_opt(hour, minute, second, millis)?;
    Some(DateTime::from_naive_utc_and_offset(local, Utc) - chrono::Duration::seconds(offset_secs))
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
    let Some(promise_date) = parse_js_date(date_field) else {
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
    let user = sqlx::query(
        "SELECT u.id, u.username, u.password, u.ipAddress, u.status, u.areaId, u.routerId,
                p.groupName, r.id AS router_id
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN nas r ON r.id = u.routerId
          WHERE u.id = ?",
    )
    .bind(&user_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(fail)?;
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
        // The rest is best effort in the legacy route: the promise stands whatever happens here.
        if let Err(error) = restore_radius(&state.pool, &user).await {
            tracing::warn!(%error, "RADIUS restore after a promise failed");
        }
    }

    let message = format!(
        "{} mencatat janji bayar {username} sampai {}.",
        collector.name,
        indonesian_date(promise_date)
    );
    let stored = sqlx::query(
        "INSERT INTO notifications (id, type, title, message, link, isRead, createdAt) VALUES (?, ?, ?, ?, ?, 0, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind("payment_promise")
    .bind("Janji Bayar dari Kolektor")
    .bind(message)
    .bind("/admin/isolated-users")
    .bind(now_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the admin notification");
    }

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
    use super::*;

    fn ms(text: &str) -> i64 {
        parse_iso(text).unwrap().timestamp_millis()
    }

    #[test]
    fn reads_iso_dates_like_javascript() {
        assert_eq!(ms("2026-12-31"), 1_798_675_200_000);
        assert_eq!(ms("2026-12-31T00:00:00Z"), 1_798_675_200_000);
        assert_eq!(ms("2026-12-31T07:00:00+07:00"), 1_798_675_200_000);
        assert_eq!(ms("2026-12-30T17:00:00-07:00"), 1_798_675_200_000);
        assert_eq!(ms("2026-12-31T00:00:00.5Z"), 1_798_675_200_500);
        assert_eq!(ms("2026-12-31T00:00:00.123456Z"), 1_798_675_200_123);
        assert_eq!(ms("2026-12-31 00:00"), 1_798_675_200_000);
        for bad in [
            "",
            "besok",
            "31-12-2026",
            "2026-13-01",
            "2026-12-31T25:00",
            "2026-12-31T00:00:00X",
        ] {
            assert!(parse_iso(bad).is_none(), "{bad}");
        }
    }

    #[test]
    fn numbers_and_other_types() {
        assert_eq!(
            parse_js_date(&json!(1_798_675_200_000_i64))
                .unwrap()
                .timestamp(),
            1_798_675_200
        );
        assert_eq!(parse_js_date(&json!(true)).unwrap().timestamp_millis(), 1);
        assert!(parse_js_date(&json!(1e20)).is_none());
        assert!(parse_js_date(&json!({})).is_none());
    }

    #[test]
    fn formats_the_date_like_id_id() {
        let at = parse_iso("2026-12-05T20:00:00Z").unwrap();
        // 20:00 UTC is already the 6th in Jakarta.
        assert_eq!(indonesian_date(at), "06 Des 2026");
        assert_eq!(
            indonesian_date(parse_iso("2027-08-17T03:00:00Z").unwrap()),
            "17 Agu 2027"
        );
        assert_eq!(
            indonesian_date(parse_iso("2027-05-02T03:00:00Z").unwrap()),
            "02 Mei 2027"
        );
    }
}

//! `/api/settings/isolation`: the isolation settings of the company row, the message templates and the isolation
//! date mode of POSTPAID customers.
//!
//! Meant to differ from the legacy routes:
//! - the saved company is answered without the QRIS listener key and secret;
//! - the legacy route also rewrites the VPS routes, iptables and `/etc/vpn/vpn.conf` for a new pool. Nothing is run
//!   here;
//! - a value of the wrong kind is refused.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::Utc;
use salfanet_domain::period::CompanyClock;
use serde_json::{Map, Value, json};
use sqlx::{MySql, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::require,
    collector::iso,
    collector_pay::{isolir_date_after_payment, text, when},
    collector_setoran::now_ms,
    company_settings,
    error::ApiError,
    qris_settings::truthy,
};

/// The columns of the settings answer, in the order the legacy route selects them.
const SETTINGS: [&str; 13] = [
    "isolationEnabled",
    "isolationIpPool",
    "isolationServerIp",
    "isolationRateLimit",
    "isolationRedirectUrl",
    "isolationMessage",
    "isolationAllowDns",
    "isolationAllowPayment",
    "isolationNotifyWhatsapp",
    "isolationNotifyEmail",
    "gracePeriodDays",
    "postpaidIsolirMode",
    "baseUrl",
];
const TEXTS: [&str; 4] = [
    "isolationIpPool",
    "isolationRateLimit",
    "isolationRedirectUrl",
    "isolationMessage",
];
const FLAGS: [&str; 5] = [
    "isolationEnabled",
    "isolationAllowDns",
    "isolationAllowPayment",
    "isolationNotifyWhatsapp",
    "isolationNotifyEmail",
];

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refused(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "success": false, "error": message }))
}

fn not_done(status: StatusCode, message: &str) -> Response {
    reply(status, json!({ "success": false, "message": message }))
}

/// The outcome of a handler, with a database error logged and answered as `message`.
fn answer(result: Result<Response, sqlx::Error>, message: fn() -> Response) -> Response {
    result.unwrap_or_else(|error| {
        tracing::error!(%error, "isolation settings");
        message()
    })
}

fn object(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    let result = company_settings::stored(&state).await.map(|company| {
        let Some(company) = company else {
            return refused(StatusCode::NOT_FOUND, "Company settings not found");
        };
        let data: Map<String, Value> = SETTINGS
            .iter()
            .map(|&name| {
                let value = company.get(name).cloned().unwrap_or(Value::Null);
                (name.to_owned(), value)
            })
            .collect();
        reply(StatusCode::OK, json!({ "success": true, "data": data }))
    });
    Ok(answer(result, || {
        refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal membaca pengaturan isolir",
        )
    }))
}

fn digits(text: &str, max: usize) -> bool {
    (1..=max).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_digit())
}

/// `^\d{1,3}(\.\d{1,3}){3}$`
fn dotted(text: &str) -> bool {
    text.split('.').count() == 4 && text.split('.').all(|part| digits(part, 3))
}

fn cidr(text: &str) -> bool {
    text.split_once('/')
        .is_some_and(|(address, bits)| dotted(address) && digits(bits, 2))
}

/// `^\d+[kmg]?\/\d+[kmg]?$`, any case.
fn rate(text: &str) -> bool {
    let side = |part: &str| {
        let number = part
            .strip_suffix(['k', 'm', 'g', 'K', 'M', 'G'])
            .unwrap_or(part);
        digits(number, usize::MAX)
    };
    text.split_once('/')
        .is_some_and(|(up, down)| side(up) && side(down))
}

enum Set {
    Text(Option<String>),
    Int(i32),
    Flag(bool),
}

/// A field, its format and what to say when it is wrong.
type Check = (&'static str, fn(&str) -> bool, &'static str);

/// What a request writes, or what is wrong with it.
fn changes(body: &Value) -> Result<Vec<(&'static str, Set)>, &'static str> {
    const KIND: &str = "Isian tidak dikenal";
    let checks: [Check; 3] = [
        (
            "isolationIpPool",
            cidr,
            "Invalid IP pool format. Use CIDR notation (e.g., 192.168.200.0/24)",
        ),
        (
            "isolationServerIp",
            dotted,
            "Invalid server IP format. Use a plain IPv4 address (e.g., 103.151.140.110)",
        ),
        (
            "isolationRateLimit",
            rate,
            "Invalid rate limit format. Use format like: 64k/64k, 1M/1M",
        ),
    ];
    for (name, valid, message) in checks {
        let sent = body.get(name);
        if truthy(sent) && !sent.and_then(Value::as_str).is_some_and(valid) {
            return Err(message);
        }
    }
    let mut set = Vec::new();
    match body.get("gracePeriodDays") {
        None | Some(Value::Null) => {}
        Some(value) => {
            let days = value
                .as_f64()
                .filter(|d| d.fract() == 0.0 && (0.0..=30.0).contains(d))
                .ok_or("Masa tenggang harus 0 sampai 30 hari")?;
            // A whole number from 0 to 30.
            set.push(("gracePeriodDays", Set::Int(days as i32)));
        }
    }
    for name in TEXTS {
        match body.get(name) {
            None | Some(Value::Null) => {}
            Some(Value::String(s)) => set.push((name, Set::Text(Some(s.clone())))),
            Some(_) => return Err(KIND),
        }
    }
    // Sent but empty clears it.
    if let Some(value) = body.get("isolationServerIp") {
        let ip = value.as_str().filter(|s| !s.is_empty()).map(str::to_owned);
        set.push(("isolationServerIp", Set::Text(ip)));
    }
    for name in FLAGS {
        match body.get(name) {
            None | Some(Value::Null) => {}
            Some(Value::Bool(flag)) => set.push((name, Set::Flag(*flag))),
            Some(_) => return Err(KIND),
        }
    }
    if let Some(mode @ ("DUE_DATE" | "PAYMENT_DATE")) =
        body.get("postpaidIsolirMode").and_then(Value::as_str)
    {
        set.push(("postpaidIsolirMode", Set::Text(Some(mode.to_owned()))));
    }
    Ok(set)
}

pub async fn save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = || {
        refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal menyimpan pengaturan isolir",
        )
    };
    let Some(body) = object(&bytes) else {
        return Ok(failed());
    };
    Ok(answer(store(&state, &body).await, failed))
}

async fn store(state: &AppState, body: &Value) -> Result<Response, sqlx::Error> {
    let set = match changes(body) {
        Ok(set) => set,
        Err(message) => return Ok(refused(StatusCode::BAD_REQUEST, message)),
    };
    let existing: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT id, isolationRateLimit FROM companies LIMIT 1")
            .fetch_optional(&state.pool)
            .await?;
    let Some((id, old_rate)) = existing else {
        return Ok(refused(StatusCode::NOT_FOUND, "Company not found"));
    };
    let rate_limit = body
        .get("isolationRateLimit")
        .and_then(Value::as_str)
        .map(str::to_owned)
        .or(old_rate)
        .unwrap_or_else(|| "64k/64k".to_owned());

    let mut transaction = state.pool.begin().await?;
    // Column names come from this module, never from the request.
    let mut update = QueryBuilder::<MySql>::new("UPDATE companies SET updatedAt = ");
    update.push_bind(now_ms());
    for (column, value) in set {
        update.push(", ").push(column).push(" = ");
        match value {
            Set::Text(v) => update.push_bind(v),
            Set::Int(v) => update.push_bind(v),
            Set::Flag(v) => update.push_bind(v),
        };
    }
    update.push(" WHERE id = ").push_bind(id);
    update.build().execute(&mut *transaction).await?;
    // The reply attributes of the isolation group: replaced, since the table has no unique key.
    for (attribute, value) in [
        ("Mikrotik-Rate-Limit", rate_limit.as_str()),
        ("Mikrotik-Group", "isolir"),
        ("Framed-Pool", "pool-isolir"),
        ("Mikrotik-Address-List", "isolir"),
    ] {
        sqlx::query("DELETE FROM radgroupreply WHERE groupname = 'isolir' AND attribute = ?")
            .bind(attribute)
            .execute(&mut *transaction)
            .await?;
        sqlx::query(
            "INSERT INTO radgroupreply (groupname, attribute, op, value) VALUES ('isolir', ?, ':=', ?)",
        )
        .bind(attribute)
        .bind(value)
        .execute(&mut *transaction)
        .await?;
    }
    transaction.commit().await?;

    let Some(mut company) = company_settings::stored(state).await? else {
        return Ok(refused(StatusCode::NOT_FOUND, "Company not found"));
    };
    company.shift_remove("qrisDeviceKey");
    company.shift_remove("qrisDeviceSecret");
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "message": "Isolation settings updated successfully", "data": company }),
    ))
}

// --- message templates ---

const TEMPLATE: &str = "SELECT id, CAST(type AS CHAR) AS type, name, subject, CAST(message AS CHAR) AS message, \
     CAST(variables AS CHAR) AS variables, isActive, createdAt, updatedAt FROM isolation_templates";

fn template(row: &MySqlRow, empty_list: bool) -> Result<Value, sqlx::Error> {
    let variables = text(row, "variables")
        .and_then(|t| serde_json::from_str::<Value>(&t).ok())
        .unwrap_or(Value::Null);
    let variables = if empty_list && !truthy(Some(&variables)) {
        json!([])
    } else {
        variables
    };
    Ok(json!({
        "id": text(row, "id"),
        "type": text(row, "type"),
        "name": text(row, "name"),
        "subject": text(row, "subject"),
        "message": text(row, "message"),
        "variables": variables,
        "isActive": row.try_get::<Option<bool>, _>("isActive")?,
        "createdAt": iso(when(row, "createdAt")),
        "updatedAt": iso(when(row, "updatedAt")),
    }))
}

async fn one(state: &AppState, id: &str) -> Result<Option<MySqlRow>, sqlx::Error> {
    // `TEMPLATE` is a constant of this module.
    sqlx::query(sqlx::AssertSqlSafe(format!("{TEMPLATE} WHERE id = ?")))
        .bind(id)
        .fetch_optional(&state.pool)
        .await
}

pub async fn templates(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    let result = async {
        // By the enum's own order, not by the text of the type.
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{TEMPLATE} ORDER BY isolation_templates.type, createdAt"
        )))
        .fetch_all(&state.pool)
        .await?;
        let list = rows
            .iter()
            .map(|row| template(row, true))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "data": list }),
        ))
    }
    .await;
    Ok(answer(result, || {
        not_done(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch templates",
        )
    }))
}

pub async fn read_template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    let result = async {
        Ok(match one(&state, &id).await? {
            Some(row) => reply(
                StatusCode::OK,
                json!({ "success": true, "data": template(&row, true)? }),
            ),
            None => not_done(StatusCode::NOT_FOUND, "Template not found"),
        })
    }
    .await;
    Ok(answer(result, || {
        not_done(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to fetch template",
        )
    }))
}

struct Fields {
    name: Option<String>,
    subject: Option<Option<String>>,
    message: Option<String>,
    variables: Option<String>,
    active: Option<bool>,
}

/// The sent fields of a template; `None` for a value of the wrong kind.
fn fields(body: &Value) -> Option<Fields> {
    let word = |name: &str| match body.get(name) {
        value if !truthy(value) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        _ => None,
    };
    let subject = match body.get("subject") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.clone())),
        Some(_) => return None,
    };
    let active = match body.get("isActive") {
        None => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => return None,
    };
    let variables = body
        .get("variables")
        .filter(|v| truthy(Some(v)))
        .map(Value::to_string);
    Some(Fields {
        name: word("name")?,
        subject,
        message: word("message")?,
        variables,
        active,
    })
}

pub async fn create_template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = || {
        not_done(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to create template",
        )
    };
    let Some(mut body) = object(&bytes) else {
        return Ok(failed());
    };
    if !["type", "name", "message"]
        .iter()
        .all(|name| truthy(body.get(*name)))
    {
        return Ok(not_done(StatusCode::BAD_REQUEST, "Missing required fields"));
    }
    let kind = body
        .get("type")
        .and_then(Value::as_str)
        .filter(|k| matches!(*k, "whatsapp" | "email" | "html_page"))
        .map(str::to_owned);
    // `null` means the default, active.
    if body.get("isActive").is_some_and(Value::is_null)
        && let Some(map) = body.as_object_mut()
    {
        map.shift_remove("isActive");
    }
    let (Some(kind), Some(sent)) = (kind, fields(&body)) else {
        return Ok(failed());
    };
    let result = async {
        let id = uuid::Uuid::new_v4().to_string();
        let now = now_ms();
        sqlx::query(
            "INSERT INTO isolation_templates \
             (id, type, name, subject, message, variables, isActive, createdAt, updatedAt) \
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&kind)
        .bind(&sent.name)
        .bind(sent.subject.flatten())
        .bind(&sent.message)
        .bind(&sent.variables)
        .bind(sent.active.unwrap_or(true))
        .bind(now)
        .bind(now)
        .execute(&state.pool)
        .await?;
        let row = one(&state, &id).await?.ok_or(sqlx::Error::RowNotFound)?;
        Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "message": "Template created successfully", "data": template(&row, false)? }),
        ))
    }
    .await;
    Ok(answer(result, failed))
}

pub async fn update_template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = || {
        not_done(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to update template",
        )
    };
    let Some(sent) = object(&bytes).and_then(|body| fields(&body)) else {
        return Ok(failed());
    };
    let result = async {
        let mut update = QueryBuilder::<MySql>::new("UPDATE isolation_templates SET updatedAt = ");
        update.push_bind(now_ms());
        let mut any = false;
        for (column, value) in [
            ("name", sent.name.map(Some)),
            ("subject", sent.subject),
            ("message", sent.message.map(Some)),
            ("variables", sent.variables.map(Some)),
        ] {
            if let Some(value) = value {
                any = true;
                update.push(", ").push(column).push(" = ").push_bind(value);
            }
        }
        if let Some(active) = sent.active {
            any = true;
            update.push(", isActive = ").push_bind(active);
        }
        // Nothing sent leaves the row, and its time, alone.
        if any {
            update.push(" WHERE id = ").push_bind(id.clone());
            update.build().execute(&state.pool).await?;
        }
        Ok(match one(&state, &id).await? {
            Some(row) => reply(
                StatusCode::OK,
                json!({ "success": true, "message": "Template updated successfully", "data": template(&row, false)? }),
            ),
            None => failed(),
        })
    }
    .await;
    Ok(answer(result, failed))
}

pub async fn delete_template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = || {
        not_done(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to delete template",
        )
    };
    let result = async {
        let done = sqlx::query("DELETE FROM isolation_templates WHERE id = ?")
            .bind(&id)
            .execute(&state.pool)
            .await?;
        Ok(if done.rows_affected() == 0 {
            failed()
        } else {
            reply(
                StatusCode::OK,
                json!({ "success": true, "message": "Template deleted successfully" }),
            )
        })
    }
    .await;
    Ok(answer(result, failed))
}

// --- isolation date mode ---

pub async fn modes(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    let result = async {
        let counts: Vec<(String, i64)> = sqlx::query_as(
            "SELECT CAST(postpaidIsolirMode AS CHAR), COUNT(*) FROM pppoe_users \
             WHERE subscriptionType = 'POSTPAID' GROUP BY postpaidIsolirMode",
        )
        .fetch_all(&state.pool)
        .await?;
        let count = |mode: &str| {
            counts
                .iter()
                .find(|(name, _)| name == mode)
                .map_or(0, |(_, n)| *n)
        };
        Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "dueDate": count("DUE_DATE"), "paymentDate": count("PAYMENT_DATE") }),
        ))
    }
    .await;
    Ok(answer(result, || {
        refused(StatusCode::INTERNAL_SERVER_ERROR, "Gagal membaca pelanggan")
    }))
}

pub async fn apply_mode(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = || {
        refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Gagal menerapkan ke pelanggan",
        )
    };
    let Some(body) = serde_json::from_slice::<Value>(&bytes)
        .ok()
        .filter(|b| !b.is_null())
    else {
        return Ok(failed());
    };
    let Some(mode @ ("DUE_DATE" | "PAYMENT_DATE")) = body.get("mode").and_then(Value::as_str)
    else {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            "Pilihan tanggal isolir tidak dikenal",
        ));
    };
    Ok(answer(apply(&state, mode).await, failed))
}

/// Moves every POSTPAID customer to `mode`. On DUE_DATE their isolation date becomes their next billing day.
async fn apply(state: &AppState, mode: &str) -> Result<Response, sqlx::Error> {
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone).await?;
    let days = CompanyClock::new(state.fallback_timezone);
    let now = Utc::now().naive_utc();
    let mut transaction = state.pool.begin().await?;
    let done = sqlx::query(
        "UPDATE pppoe_users SET postpaidIsolirMode = ?, updatedAt = ? WHERE subscriptionType = 'POSTPAID'",
    )
    .bind(mode)
    .bind(now_ms())
    .execute(&mut *transaction)
    .await?;
    if mode == "DUE_DATE" {
        let billing: Vec<(Option<i32>,)> = sqlx::query_as(
            "SELECT billingDay FROM pppoe_users WHERE subscriptionType = 'POSTPAID' \
             AND postpaidIsolirMode = 'DUE_DATE' GROUP BY billingDay",
        )
        .fetch_all(&mut *transaction)
        .await?;
        for (day,) in billing {
            let Some(at) = isolir_date_after_payment(&days, &clock, day.map(i64::from), None, now)
            else {
                continue;
            };
            sqlx::query(
                "UPDATE pppoe_users SET expiredAt = ?, updatedAt = ? WHERE subscriptionType = 'POSTPAID' \
                 AND postpaidIsolirMode = 'DUE_DATE' AND billingDay <=> ?",
            )
            .bind(at)
            .bind(now_ms())
            .bind(day)
            .execute(&mut *transaction)
            .await?;
        }
    }
    transaction.commit().await?;
    Ok(reply(
        StatusCode::OK,
        json!({ "success": true, "updated": done.rows_affected() }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formats_are_checked_like_legacy() {
        assert!(cidr("192.168.200.0/24") && !cidr("192.168.200.0") && !cidr("1.2.3/24"));
        assert!(dotted("10.0.0.1") && !dotted("host.example") && !dotted("10.0.0.1234"));
        assert!(rate("64k/64k") && rate("1M/2m") && !rate("64k") && !rate("k/1"));
    }

    #[test]
    fn wrong_values_are_refused() {
        assert!(changes(&json!({ "gracePeriodDays": 31 })).is_err());
        assert!(changes(&json!({ "gracePeriodDays": "3" })).is_err());
        assert!(changes(&json!({ "isolationEnabled": "ya" })).is_err());
        assert!(changes(&json!({ "isolationServerIp": "billing.test" })).is_err());
        let set = changes(&json!({ "isolationServerIp": "", "postpaidIsolirMode": "x" }));
        assert_eq!(set.map(|s| s.len()), Ok(1));
    }
}

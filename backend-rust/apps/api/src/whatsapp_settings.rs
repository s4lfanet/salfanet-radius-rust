//! `/api/whatsapp/providers`, `/templates`, `/reminder-settings` and `/history`: what the WhatsApp pages store and
//! list. Nothing here talks to a provider; QR, status, restart, test and the broadcasts stay with the legacy backend.
//!
//! Meant to differ from the legacy routes: a value of the wrong kind is refused.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::TimeDelta;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{MySql, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::require,
    collector::iso,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    error::ApiError,
    qris_settings::truthy,
    query::Params,
};

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn broken(body: Value) -> Response {
    reply(StatusCode::INTERNAL_SERVER_ERROR, body)
}

/// The outcome of a handler, with a database error logged and answered with `body`.
fn answer(result: Result<Response, sqlx::Error>, body: Value) -> Response {
    result.unwrap_or_else(|error| {
        tracing::error!(%error, "WhatsApp settings");
        broken(body)
    })
}

fn object(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
}

/// A value for a column, checked before it gets here.
enum Field {
    Text(Option<String>),
    Int(i32),
    Flag(bool),
}

/// Writes `set` into one row. Table and column names come from this module, never from the request.
async fn change(
    state: &AppState,
    table: &'static str,
    id: &str,
    set: Vec<(&'static str, Field)>,
) -> Result<(), sqlx::Error> {
    // Nothing sent leaves the row, and its time, alone.
    if set.is_empty() {
        return Ok(());
    }
    let mut update = QueryBuilder::<MySql>::new("UPDATE ");
    update.push(table).push(" SET updatedAt = ");
    update.push_bind(now_ms());
    for (column, value) in set {
        update.push(", ").push(column).push(" = ");
        match value {
            Field::Text(v) => update.push_bind(v),
            Field::Int(v) => update.push_bind(v),
            Field::Flag(v) => update.push_bind(v),
        };
    }
    update.push(" WHERE id = ").push_bind(id.to_owned());
    update.build().execute(&state.pool).await?;
    Ok(())
}

/// Adds one row with its id and both times.
async fn add(
    state: &AppState,
    table: &'static str,
    id: &str,
    at: chrono::NaiveDateTime,
    set: Vec<(&'static str, Field)>,
) -> Result<(), sqlx::Error> {
    let mut insert = QueryBuilder::<MySql>::new("INSERT INTO ");
    insert.push(table).push(" (id, createdAt, updatedAt");
    for (column, _) in &set {
        insert.push(", ").push(*column);
    }
    insert.push(") VALUES (");
    let mut values = insert.separated(", ");
    values.push_bind(id.to_owned()).push_bind(at).push_bind(at);
    for (_, value) in set {
        match value {
            Field::Text(v) => values.push_bind(v),
            Field::Int(v) => values.push_bind(v),
            Field::Flag(v) => values.push_bind(v),
        };
    }
    insert.push(")");
    insert.build().execute(&state.pool).await?;
    Ok(())
}

async fn remove(state: &AppState, table: &'static str, id: &str) -> Result<bool, sqlx::Error> {
    // `table` is a constant of this module.
    let done = sqlx::query(sqlx::AssertSqlSafe(format!(
        "DELETE FROM {table} WHERE id = ?"
    )))
    .bind(id)
    .execute(&state.pool)
    .await?;
    Ok(done.rows_affected() > 0)
}

async fn one(
    state: &AppState,
    select: &'static str,
    id: &str,
) -> Result<Option<MySqlRow>, sqlx::Error> {
    // `select` is a constant of this module.
    sqlx::query(sqlx::AssertSqlSafe(format!("{select} WHERE id = ?")))
        .bind(id)
        .fetch_optional(&state.pool)
        .await
}

fn whole(value: &Value) -> Option<i32> {
    let number = value.as_f64()?;
    (number.fract() == 0.0 && (f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&number))
        // A whole number inside the range.
        .then_some(number as i32)
}

// --- providers ---

const PROVIDER: &str = "SELECT id, name, type, apiKey, apiUrl, senderNumber, isActive, priority, \
     CAST(description AS CHAR) AS description, templateName, templateLang, createdAt, updatedAt \
     FROM whatsapp_providers";
/// The types that send Meta message templates.
const WITH_TEMPLATES: [&str; 5] = ["meta", "360dialog", "twilio", "qiscus", "qontak"];
const REQUIRED: [&str; 4] = ["name", "type", "apiKey", "apiUrl"];

fn provider(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    Ok(json!({
        "id": text(row, "id"),
        "name": text(row, "name"),
        "type": text(row, "type"),
        "apiKey": text(row, "apiKey"),
        "apiUrl": text(row, "apiUrl"),
        "senderNumber": text(row, "senderNumber"),
        "isActive": row.try_get::<bool, _>("isActive")?,
        "priority": row.try_get::<i32, _>("priority")?,
        "description": text(row, "description"),
        "templateName": text(row, "templateName"),
        "templateLang": text(row, "templateLang"),
        "createdAt": iso(when(row, "createdAt")),
        "updatedAt": iso(when(row, "updatedAt")),
    }))
}

/// A text where anything falsy means none; `Err` for another kind of value.
fn optional(value: Option<&Value>) -> Result<Option<String>, ()> {
    match value {
        value if !truthy(value) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        _ => Err(()),
    }
}

fn trimmed(value: Option<&Value>) -> Result<Option<String>, ()> {
    Ok(optional(value)?
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty()))
}

pub async fn providers(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.providers"]).await?;
    let result = async {
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!("{PROVIDER} ORDER BY priority")))
            .fetch_all(&state.pool)
            .await?;
        let list = rows.iter().map(provider).collect::<Result<Vec<_>, _>>()?;
        Ok(reply(StatusCode::OK, Value::Array(list)))
    }
    .await;
    Ok(answer(
        result,
        json!({ "error": "Failed to fetch providers" }),
    ))
}

fn new_provider(body: &Value) -> Result<Vec<(&'static str, Field)>, ()> {
    let mut set = Vec::new();
    for name in REQUIRED {
        let sent = body.get(name).and_then(Value::as_str).ok_or(())?;
        set.push((name, Field::Text(Some(sent.to_owned()))));
    }
    for name in ["senderNumber", "description"] {
        set.push((name, Field::Text(optional(body.get(name))?)));
    }
    let templated = body
        .get("type")
        .and_then(Value::as_str)
        .is_some_and(|kind| WITH_TEMPLATES.contains(&kind));
    let (template, language) = if templated {
        let language = trimmed(body.get("templateLang"))?.unwrap_or_else(|| "id".to_owned());
        (trimmed(body.get("templateName"))?, Some(language))
    } else {
        (None, None)
    };
    set.push(("templateName", Field::Text(template)));
    set.push(("templateLang", Field::Text(language)));
    let active = match body.get("isActive") {
        None | Some(Value::Null) => true,
        Some(value) => value.as_bool().ok_or(())?,
    };
    set.push(("isActive", Field::Flag(active)));
    let priority = match body.get("priority") {
        None | Some(Value::Null) => 0,
        Some(value) => whole(value).ok_or(())?,
    };
    set.push(("priority", Field::Int(priority)));
    Ok(set)
}

pub async fn create_provider(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.providers"]).await?;
    let failed = json!({ "error": "Failed to create provider" });
    let Some(body) = object(&bytes) else {
        return Ok(broken(failed));
    };
    if !REQUIRED.iter().all(|name| truthy(body.get(*name))) {
        return Ok(reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Missing required fields" }),
        ));
    }
    let Ok(set) = new_provider(&body) else {
        return Ok(broken(failed));
    };
    let result = async {
        let id = uuid::Uuid::new_v4().to_string();
        add(&state, "whatsapp_providers", &id, now_ms(), set).await?;
        let row = one(&state, PROVIDER, &id)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        Ok(reply(StatusCode::CREATED, provider(&row)?))
    }
    .await;
    Ok(answer(result, failed))
}

fn provider_changes(body: &Value) -> Result<Vec<(&'static str, Field)>, ()> {
    let mut set = Vec::new();
    for name in REQUIRED {
        if let Some(value) = body.get(name) {
            let sent = value.as_str().ok_or(())?;
            set.push((name, Field::Text(Some(sent.to_owned()))));
        }
    }
    for name in ["senderNumber", "description"] {
        if let Some(value) = body.get(name) {
            set.push((name, Field::Text(optional(Some(value))?)));
        }
    }
    for name in ["templateName", "templateLang"] {
        if let Some(value) = body.get(name) {
            set.push((name, Field::Text(trimmed(Some(value))?)));
        }
    }
    if let Some(value) = body.get("isActive") {
        set.push(("isActive", Field::Flag(value.as_bool().ok_or(())?)));
    }
    if let Some(value) = body.get("priority") {
        set.push(("priority", Field::Int(whole(value).ok_or(())?)));
    }
    Ok(set)
}

pub async fn update_provider(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.providers"]).await?;
    let failed = json!({ "error": "Failed to update provider" });
    let Some(Ok(set)) = object(&bytes).map(|body| provider_changes(&body)) else {
        return Ok(broken(failed));
    };
    let result = async {
        change(&state, "whatsapp_providers", &id, set).await?;
        Ok(match one(&state, PROVIDER, &id).await? {
            Some(row) => reply(StatusCode::OK, provider(&row)?),
            None => broken(json!({ "error": "Failed to update provider" })),
        })
    }
    .await;
    Ok(answer(result, failed))
}

pub async fn delete_provider(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.providers"]).await?;
    let failed = json!({ "error": "Failed to delete provider" });
    let result = remove(&state, "whatsapp_providers", &id)
        .await
        .map(|found| {
            if found {
                reply(StatusCode::OK, json!({ "success": true }))
            } else {
                broken(json!({ "error": "Failed to delete provider" }))
            }
        });
    Ok(answer(result, failed))
}

// --- message templates ---

const TEMPLATE: &str = "SELECT id, name, type, CAST(message AS CHAR) AS message, isActive, createdAt, updatedAt \
     FROM whatsapp_templates";
const TEMPLATE_TEXTS: [&str; 3] = ["name", "type", "message"];

#[derive(Deserialize)]
struct Standard {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    message: String,
}

/// The templates the legacy route adds when their type is missing.
const DEFAULTS: &str = include_str!("whatsapp_templates.json");

fn template(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    Ok(json!({
        "id": text(row, "id"),
        "name": text(row, "name"),
        "type": text(row, "type"),
        "message": text(row, "message"),
        "isActive": row.try_get::<bool, _>("isActive")?,
        "createdAt": iso(when(row, "createdAt")),
        "updatedAt": iso(when(row, "updatedAt")),
    }))
}

fn template_row(name: &str, kind: &str, message: &str, active: bool) -> Vec<(&'static str, Field)> {
    vec![
        ("name", Field::Text(Some(name.to_owned()))),
        ("type", Field::Text(Some(kind.to_owned()))),
        ("message", Field::Text(Some(message.to_owned()))),
        ("isActive", Field::Flag(active)),
    ]
}

async fn add_defaults(state: &AppState) -> Result<(), sqlx::Error> {
    let defaults: Vec<Standard> =
        serde_json::from_str(DEFAULTS).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
    let kinds: Vec<String> = sqlx::query_scalar("SELECT type FROM whatsapp_templates")
        .fetch_all(&state.pool)
        .await?;
    let start = now_ms();
    let missing = defaults.iter().filter(|d| !kinds.contains(&d.kind));
    for (i, default) in (0_i64..).zip(missing) {
        let id = uuid::Uuid::new_v4().to_string();
        let set = template_row(&default.name, &default.kind, &default.message, true);
        // A millisecond apart, so the list keeps this order.
        add(
            state,
            "whatsapp_templates",
            &id,
            start + TimeDelta::milliseconds(i),
            set,
        )
        .await?;
    }
    Ok(())
}

pub async fn templates(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    // Sending picks a template, so it may read them.
    require(&state, &headers, &["whatsapp.templates", "whatsapp.send"]).await?;
    let result = async {
        add_defaults(&state).await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{TEMPLATE} ORDER BY createdAt"
        )))
        .fetch_all(&state.pool)
        .await?;
        let list = rows.iter().map(template).collect::<Result<Vec<_>, _>>()?;
        Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "data": list }),
        ))
    }
    .await;
    Ok(answer(
        result,
        json!({ "success": false, "error": "Failed to fetch templates" }),
    ))
}

pub async fn create_template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.templates"]).await?;
    let failed = json!({ "success": false, "error": "Failed to create template" });
    let Some(body) = object(&bytes) else {
        return Ok(broken(failed));
    };
    if !TEMPLATE_TEXTS.iter().all(|name| truthy(body.get(*name))) {
        return Ok(reply(
            StatusCode::BAD_REQUEST,
            json!({ "success": false, "error": "Name, type, and message are required" }),
        ));
    }
    let word = |name: &str| body.get(name).and_then(Value::as_str);
    let active = body.get("isActive").map_or(Some(true), Value::as_bool);
    let (Some(name), Some(kind), Some(message), Some(active)) =
        (word("name"), word("type"), word("message"), active)
    else {
        return Ok(broken(failed));
    };
    let result = async {
        let id = uuid::Uuid::new_v4().to_string();
        let set = template_row(name, kind, message, active);
        add(&state, "whatsapp_templates", &id, now_ms(), set).await?;
        let row = one(&state, TEMPLATE, &id)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "data": template(&row)? }),
        ))
    }
    .await;
    Ok(answer(result, failed))
}

/// A falsy text counts as not sent.
fn template_changes(body: &Value) -> Result<Vec<(&'static str, Field)>, ()> {
    let mut set = Vec::new();
    for name in TEMPLATE_TEXTS {
        if let Some(sent) = optional(body.get(name))? {
            set.push((name, Field::Text(Some(sent))));
        }
    }
    if let Some(value) = body.get("isActive") {
        set.push(("isActive", Field::Flag(value.as_bool().ok_or(())?)));
    }
    Ok(set)
}

pub async fn update_template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.templates"]).await?;
    let failed = json!({ "success": false, "error": "Failed to update template" });
    let Some(Ok(set)) = object(&bytes).map(|body| template_changes(&body)) else {
        return Ok(broken(failed));
    };
    let result = async {
        change(&state, "whatsapp_templates", &id, set).await?;
        Ok(match one(&state, TEMPLATE, &id).await? {
            Some(row) => reply(
                StatusCode::OK,
                json!({ "success": true, "data": template(&row)? }),
            ),
            None => broken(json!({ "success": false, "error": "Failed to update template" })),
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
    require(&state, &headers, &["whatsapp.templates"]).await?;
    let failed = json!({ "success": false, "error": "Failed to delete template" });
    let result = remove(&state, "whatsapp_templates", &id)
        .await
        .map(|found| {
            if found {
                reply(
                    StatusCode::OK,
                    json!({ "success": true, "message": "Template deleted successfully" }),
                )
            } else {
                broken(json!({ "success": false, "error": "Failed to delete template" }))
            }
        });
    Ok(answer(result, failed))
}

// --- reminder settings ---

const REMINDER: &str = "SELECT id, enabled, CAST(reminderDays AS CHAR) AS reminderDays, reminderTime, otpEnabled, \
     otpExpiry, batchSize, batchDelay, randomize, createdAt, updatedAt FROM whatsapp_reminder_settings";

/// The fields of the answer to a read; the answer to a save has only some of them.
fn reminder(row: &MySqlRow, all: bool) -> Result<Value, sqlx::Error> {
    let days = text(row, "reminderDays").unwrap_or_default();
    let days =
        serde_json::from_str::<Value>(&days).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
    let mut answer = json!({
        "id": text(row, "id"),
        "enabled": row.try_get::<bool, _>("enabled")?,
        "reminderDays": days,
        "reminderTime": text(row, "reminderTime"),
        "otpEnabled": row.try_get::<bool, _>("otpEnabled")?,
        "otpExpiry": row.try_get::<i32, _>("otpExpiry")?,
    });
    if all {
        answer["batchSize"] = json!(row.try_get::<i32, _>("batchSize")?);
        answer["batchDelay"] = json!(row.try_get::<i32, _>("batchDelay")?);
        answer["randomize"] = json!(row.try_get::<bool, _>("randomize")?);
        answer["createdAt"] = iso(when(row, "createdAt"));
    }
    answer["updatedAt"] = iso(when(row, "updatedAt"));
    Ok(answer)
}

async fn first_reminder(state: &AppState) -> Result<Option<MySqlRow>, sqlx::Error> {
    // `REMINDER` is a constant of this module.
    sqlx::query(sqlx::AssertSqlSafe(format!("{REMINDER} LIMIT 1")))
        .fetch_optional(&state.pool)
        .await
}

pub async fn read_reminder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.view"]).await?;
    let result = async {
        let row = match first_reminder(&state).await? {
            Some(row) => row,
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                let set = vec![
                    ("enabled", Field::Flag(true)),
                    // H-7, H-5, H-3 and the due day.
                    ("reminderDays", Field::Text(Some("[-7,-5,-3,0]".to_owned()))),
                    ("reminderTime", Field::Text(Some("09:00".to_owned()))),
                ];
                add(&state, "whatsapp_reminder_settings", &id, now_ms(), set).await?;
                one(&state, REMINDER, &id)
                    .await?
                    .ok_or(sqlx::Error::RowNotFound)?
            }
        };
        Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "settings": reminder(&row, true)? }),
        ))
    }
    .await;
    Ok(answer(
        result,
        json!({ "success": false, "error": "Failed to read reminder settings" }),
    ))
}

/// `^([01]\d|2[0-3]):[0-5]\d$`
fn clock_time(text: &str) -> bool {
    let bytes = text.as_bytes();
    let [a, b, b':', c, d] = bytes else {
        return false;
    };
    let hour = matches!((a, b), (b'0' | b'1', b'0'..=b'9') | (b'2', b'0'..=b'3'));
    hour && matches!(c, b'0'..=b'5') && d.is_ascii_digit()
}

fn reminder_changes(body: &Value) -> Result<Vec<(&'static str, Field)>, Option<&'static str>> {
    let enabled = body
        .get("enabled")
        .and_then(Value::as_bool)
        .ok_or(Some("enabled must be a boolean"))?;
    let days = body
        .get("reminderDays")
        .and_then(Value::as_array)
        .ok_or(Some("reminderDays must be an array"))?;
    // Offsets from the due date: -7 is a week before, 3 is three days after.
    let days = days
        .iter()
        .map(|day| whole(day).filter(|d| (-30..=30).contains(d)))
        .collect::<Option<Vec<_>>>()
        .ok_or(Some(
            "Hari reminder harus bilangan bulat dari -30 sampai 30 (contoh: -7, -3, 0, 3)",
        ))?;
    let time = body
        .get("reminderTime")
        .and_then(Value::as_str)
        .filter(|t| clock_time(t))
        .ok_or(Some("reminderTime must be in HH:mm format (e.g., 09:00)"))?;
    let mut set = vec![
        ("enabled", Field::Flag(enabled)),
        ("reminderDays", Field::Text(Some(json!(days).to_string()))),
        ("reminderTime", Field::Text(Some(time.to_owned()))),
    ];
    for name in ["otpEnabled", "randomize"] {
        if let Some(Value::Bool(flag)) = body.get(name) {
            set.push((name, Field::Flag(*flag)));
        }
    }
    for name in ["otpExpiry", "batchSize", "batchDelay"] {
        if let Some(value) = body.get(name)
            && value.as_f64().is_some_and(|n| n > 0.0)
        {
            // Above 0 but not a whole number.
            set.push((name, Field::Int(whole(value).ok_or(None)?)));
        }
    }
    Ok(set)
}

pub async fn save_reminder(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.templates"]).await?;
    let failed = json!({ "success": false, "error": "Failed to save reminder settings" });
    let Some(body) = object(&bytes) else {
        return Ok(broken(failed));
    };
    let set = match reminder_changes(&body) {
        Ok(set) => set,
        Err(Some(message)) => {
            return Ok(reply(
                StatusCode::BAD_REQUEST,
                json!({ "success": false, "error": message }),
            ));
        }
        Err(None) => return Ok(broken(failed)),
    };
    let result = async {
        let existing = first_reminder(&state)
            .await?
            .and_then(|row| text(&row, "id"));
        let id = match existing {
            Some(id) => {
                change(&state, "whatsapp_reminder_settings", &id, set).await?;
                id
            }
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                add(&state, "whatsapp_reminder_settings", &id, now_ms(), set).await?;
                id
            }
        };
        let row = one(&state, REMINDER, &id)
            .await?
            .ok_or(sqlx::Error::RowNotFound)?;
        Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "message": "Reminder settings updated successfully", "settings": reminder(&row, false)? }),
        ))
    }
    .await;
    Ok(answer(result, failed))
}

// --- history ---

pub async fn history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["whatsapp.view"]).await?;
    let failed = json!({ "success": false, "error": "Failed to fetch history" });
    let params = Params::parse(raw.as_deref());
    let number = |name: &str, default: i64| match params.non_empty(name) {
        Some(_) => params.number(name),
        None => Some(default),
    };
    let (Some(page), Some(limit)) = (number("page", 1), number("limit", 20)) else {
        return Ok(broken(failed));
    };
    let offset = page.checked_sub(1).and_then(|p| p.checked_mul(limit));
    let Some(offset) = offset.filter(|o| *o >= 0 && limit >= 0) else {
        return Ok(broken(failed));
    };
    let status = params.non_empty("status").filter(|s| s != "all");
    // `%` and `_` in the search act as wildcards, as in the legacy query.
    let search = params.non_empty("search");
    let result = async {
        const WHERE: &str = "WHERE (? IS NULL OR status = ?) AND (? IS NULL OR phone LIKE CONCAT('%', ?, '%') \
             OR message LIKE CONCAT('%', ?, '%'))";
        // Only constants go into the statements.
        let total: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
            "SELECT COUNT(*) FROM whatsapp_history {WHERE}"
        )))
        .bind(&status)
        .bind(&status)
        .bind(&search)
        .bind(&search)
        .bind(&search)
        .fetch_one(&state.pool)
        .await?;
        let rows = sqlx::query(sqlx::AssertSqlSafe(format!(
            "SELECT id, phone, CAST(message AS CHAR) AS message, status, CAST(response AS CHAR) AS response, \
             providerName, providerType, sentAt FROM whatsapp_history {WHERE} ORDER BY sentAt DESC LIMIT ? OFFSET ?"
        )))
        .bind(&status)
        .bind(&status)
        .bind(&search)
        .bind(&search)
        .bind(&search)
        .bind(limit)
        .bind(offset)
        .fetch_all(&state.pool)
        .await?;
        let data: Vec<Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "id": text(row, "id"),
                    "phone": text(row, "phone"),
                    "message": text(row, "message"),
                    "status": text(row, "status"),
                    "response": text(row, "response"),
                    "providerName": text(row, "providerName"),
                    "providerType": text(row, "providerType"),
                    "sentAt": iso(when(row, "sentAt")),
                })
            })
            .collect();
        let (all, sent, lost, recent): (i64, i64, i64, i64) = sqlx::query_as(
            "SELECT COUNT(*), CAST(COALESCE(SUM(status = 'sent'), 0) AS SIGNED), \
             CAST(COALESCE(SUM(status = 'failed'), 0) AS SIGNED), \
             CAST(COALESCE(SUM(sentAt >= ?), 0) AS SIGNED) FROM whatsapp_history",
        )
        .bind(now_ms() - TimeDelta::hours(24))
        .fetch_one(&state.pool)
        .await?;
        let pages = (limit > 0).then(|| (total + limit - 1) / limit);
        Ok(reply(
            StatusCode::OK,
            json!({
                "success": true,
                "data": data,
                "pagination": { "page": page, "limit": limit, "total": total, "totalPages": pages },
                "stats": { "total": all, "sent": sent, "failed": lost, "last24Hours": recent },
            }),
        ))
    }
    .await;
    Ok(answer(result, failed))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reminder_fields_are_checked() {
        assert!(clock_time("09:00") && clock_time("23:59"));
        assert!(!clock_time("24:00") && !clock_time("9:00") && !clock_time("09:60"));
        let base =
            |days: Value| json!({ "enabled": true, "reminderDays": days, "reminderTime": "09:00" });
        assert!(reminder_changes(&base(json!([-7, 0, 3.0]))).is_ok());
        assert!(reminder_changes(&base(json!([31]))).is_err());
        assert!(reminder_changes(&base(json!(["1"]))).is_err());
    }

    #[test]
    fn templates_are_named_only_for_types_that_have_them() {
        let column = |kind: &str, name: &str| {
            let body = json!({ "name": "a", "type": kind, "apiKey": "k", "apiUrl": "u", "templateName": " t " });
            new_provider(&body).ok().and_then(|set| {
                set.into_iter().find_map(|(column, value)| match value {
                    Field::Text(v) if column == name => Some(v),
                    _ => None,
                })
            })
        };
        assert_eq!(column("meta", "templateName"), Some(Some("t".to_owned())));
        assert_eq!(column("meta", "templateLang"), Some(Some("id".to_owned())));
        assert_eq!(column("fonnte", "templateName"), Some(None));
    }

    #[test]
    fn defaults_read_and_have_their_own_types() {
        let defaults: Vec<Standard> = serde_json::from_str(DEFAULTS).unwrap_or_default();
        let mut kinds: Vec<&str> = defaults.iter().map(|d| d.kind.as_str()).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!((defaults.len(), kinds.len()), (21, 21));
    }
}

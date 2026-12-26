//! `/api/settings/email`, its message templates and `/api/email/history`. Sending a test message
//! (`/api/settings/email/test`) stays with the legacy backend: there is no mail sender here.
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
    company_settings::days as parse_int,
    error::ApiError,
    qris_settings::truthy,
    query::Params,
};

const MASK: &str = "********";

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refused(message: &str) -> Response {
    reply(StatusCode::BAD_REQUEST, json!({ "error": message }))
}

/// The outcome of a handler, with a database error logged and answered with `body`.
fn answer(result: Result<Response, sqlx::Error>, body: fn() -> Value) -> Response {
    result.unwrap_or_else(|error| {
        tracing::error!(%error, "email settings");
        reply(StatusCode::INTERNAL_SERVER_ERROR, body())
    })
}

fn object(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice::<Value>(bytes)
        .ok()
        .filter(Value::is_object)
}

// --- SMTP settings ---

/// The stored row, its password replaced by the mask.
async fn stored(state: &AppState) -> Result<Option<Value>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT id, enabled, smtpHost, smtpPort, smtpSecure, smtpUser, fromEmail, fromName, notifyNewUser, \
         notifyExpired, notifyInvoice, notifyPayment, reminderEnabled, reminderTime, reminderDays, createdAt, \
         updatedAt FROM email_settings LIMIT 1",
    )
    .fetch_optional(&state.pool)
    .await?;
    row.map(|row| {
        let flag = |name: &str| row.try_get::<bool, _>(name);
        Ok(json!({
            "id": text(&row, "id"),
            "enabled": flag("enabled")?,
            "smtpHost": text(&row, "smtpHost"),
            "smtpPort": row.try_get::<i32, _>("smtpPort")?,
            "smtpSecure": flag("smtpSecure")?,
            "smtpUser": text(&row, "smtpUser"),
            "fromEmail": text(&row, "fromEmail"),
            "fromName": text(&row, "fromName"),
            "notifyNewUser": flag("notifyNewUser")?,
            "notifyExpired": flag("notifyExpired")?,
            "notifyInvoice": flag("notifyInvoice")?,
            "notifyPayment": flag("notifyPayment")?,
            "reminderEnabled": flag("reminderEnabled")?,
            "reminderTime": text(&row, "reminderTime"),
            "reminderDays": text(&row, "reminderDays"),
            "createdAt": iso(when(&row, "createdAt")),
            "updatedAt": iso(when(&row, "updatedAt")),
            "smtpPassword": MASK,
        }))
    })
    .transpose()
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    let result = stored(&state).await.map(|settings| {
        let settings = settings.unwrap_or_else(|| {
            json!({
                "enabled": false,
                "smtpHost": "smtp.gmail.com",
                "smtpPort": 587,
                "smtpSecure": false,
                "smtpUser": "",
                "smtpPassword": "",
                "fromEmail": "",
                "fromName": "RADIUS Notification",
                "notifyNewUser": true,
                "notifyExpired": true,
                "notifyInvoice": true,
                "notifyPayment": true,
                "reminderEnabled": true,
                "reminderTime": "09:00",
                "reminderDays": "7,3,1",
            })
        });
        reply(StatusCode::OK, settings)
    });
    Ok(answer(
        result,
        || json!({ "error": "Failed to get email settings" }),
    ))
}

/// What a request writes.
struct Settings {
    flags: [bool; 7],
    host: String,
    port: i32,
    user: String,
    from_email: String,
    from_name: String,
    reminder_time: String,
    reminder_days: String,
    /// `None` keeps the stored one.
    password: Option<String>,
}

const FLAGS: [(&str, bool); 7] = [
    ("enabled", false),
    ("smtpSecure", false),
    ("notifyNewUser", true),
    ("notifyExpired", true),
    ("notifyInvoice", true),
    ("notifyPayment", true),
    ("reminderEnabled", true),
];

/// `None` for a value of the wrong kind.
fn settings(body: &Value) -> Option<Settings> {
    let word = |name: &str, default: &str| match body.get(name) {
        value if !truthy(value) => Some(default.to_owned()),
        Some(Value::String(s)) => Some(s.clone()),
        _ => None,
    };
    let mut flags = [false; 7];
    for (flag, (name, default)) in flags.iter_mut().zip(FLAGS) {
        *flag = match body.get(name) {
            None | Some(Value::Null) => default,
            Some(Value::Bool(sent)) => *sent,
            Some(_) => return None,
        };
    }
    let password = match body.get("smtpPassword") {
        value if !truthy(value) => None,
        Some(Value::String(s)) if s == MASK => None,
        // Spaces come along when an app password is pasted.
        Some(Value::String(s)) => Some(s.split_whitespace().collect::<String>()),
        _ => return None,
    };
    Some(Settings {
        flags,
        host: word("smtpHost", "")?,
        port: parse_int(body.get("smtpPort")?).ok()?,
        user: word("smtpUser", "")?,
        from_email: word("fromEmail", "")?,
        from_name: word("fromName", "RADIUS Notification")?,
        reminder_time: word("reminderTime", "09:00")?,
        reminder_days: word("reminderDays", "7,3,1")?,
        password: password.filter(|p| !p.is_empty()),
    })
}

pub async fn save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = || json!({ "error": "Failed to save email settings" });
    let Some(body) = object(&bytes) else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, failed()));
    };
    if !["smtpHost", "smtpPort", "smtpUser", "fromEmail"]
        .iter()
        .all(|name| truthy(body.get(*name)))
    {
        return Ok(refused("Missing required fields"));
    }
    let Some(sent) = settings(&body) else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, failed()));
    };
    Ok(answer(store(&state, sent).await, failed))
}

async fn store(state: &AppState, sent: Settings) -> Result<Response, sqlx::Error> {
    let existing: Option<String> = sqlx::query_scalar("SELECT id FROM email_settings LIMIT 1")
        .fetch_optional(&state.pool)
        .await?;
    let now = now_ms();
    let columns = [
        "smtpHost",
        "smtpUser",
        "fromEmail",
        "fromName",
        "reminderTime",
        "reminderDays",
    ];
    let words = [
        sent.host,
        sent.user,
        sent.from_email,
        sent.from_name,
        sent.reminder_time,
        sent.reminder_days,
    ];
    // Column names come from this module, never from the request.
    if let Some(id) = existing {
        let mut update = QueryBuilder::<MySql>::new("UPDATE email_settings SET updatedAt = ");
        update.push_bind(now);
        update.push(", smtpPort = ").push_bind(sent.port);
        for ((column, _), flag) in FLAGS.iter().zip(sent.flags) {
            update.push(", ").push(column).push(" = ").push_bind(flag);
        }
        for (column, word) in columns.iter().zip(words) {
            update.push(", ").push(column).push(" = ").push_bind(word);
        }
        if let Some(password) = sent.password {
            update.push(", smtpPassword = ").push_bind(password);
        }
        update.push(" WHERE id = ").push_bind(id);
        update.build().execute(&state.pool).await?;
    } else {
        let Some(password) = sent.password else {
            return Ok(refused("SMTP password is required"));
        };
        let mut insert = QueryBuilder::<MySql>::new(
            "INSERT INTO email_settings (id, createdAt, updatedAt, smtpPort, smtpPassword",
        );
        for column in FLAGS.iter().map(|(c, _)| c).chain(columns.iter()) {
            insert.push(", ").push(column);
        }
        insert.push(") VALUES (");
        let mut values = insert.separated(", ");
        values
            .push_bind(uuid::Uuid::new_v4().to_string())
            .push_bind(now)
            .push_bind(now)
            .push_bind(sent.port)
            .push_bind(password);
        for flag in sent.flags {
            values.push_bind(flag);
        }
        for word in words {
            values.push_bind(word);
        }
        insert.push(")");
        insert.build().execute(&state.pool).await?;
    }
    Ok(reply(
        StatusCode::OK,
        stored(state).await?.ok_or(sqlx::Error::RowNotFound)?,
    ))
}

// --- message templates ---

const TEMPLATE: &str = "SELECT id, name, type, subject, CAST(htmlBody AS CHAR) AS htmlBody, isActive, createdAt, \
     updatedAt FROM email_templates";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Standard {
    name: String,
    #[serde(rename = "type")]
    kind: String,
    subject: String,
    html_body: String,
}

/// The templates the legacy route adds when their type is missing.
const DEFAULTS: &str = include_str!("email_templates.json");

fn template(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    Ok(json!({
        "id": text(row, "id"),
        "name": text(row, "name"),
        "type": text(row, "type"),
        "subject": text(row, "subject"),
        "htmlBody": text(row, "htmlBody"),
        "isActive": row.try_get::<bool, _>("isActive")?,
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

async fn insert(
    state: &AppState,
    id: &str,
    fields: [&str; 4],
    active: bool,
    at: chrono::NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let [name, kind, subject, html] = fields;
    sqlx::query(
        "INSERT INTO email_templates (id, name, type, subject, htmlBody, isActive, createdAt, updatedAt) \
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(id)
    .bind(name)
    .bind(kind)
    .bind(subject)
    .bind(html)
    .bind(active)
    .bind(at)
    .bind(at)
    .execute(&state.pool)
    .await?;
    Ok(())
}

async fn add_defaults(state: &AppState) -> Result<(), sqlx::Error> {
    let defaults: Vec<Standard> =
        serde_json::from_str(DEFAULTS).map_err(|e| sqlx::Error::Decode(Box::new(e)))?;
    let kinds: Vec<String> = sqlx::query_scalar("SELECT type FROM email_templates")
        .fetch_all(&state.pool)
        .await?;
    let start = now_ms();
    let missing = defaults.iter().filter(|d| !kinds.contains(&d.kind));
    for (i, default) in (0_i64..).zip(missing) {
        // A millisecond apart, so the list keeps this order.
        insert(
            state,
            &uuid::Uuid::new_v4().to_string(),
            [
                &default.name,
                &default.kind,
                &default.subject,
                &default.html_body,
            ],
            true,
            start + TimeDelta::milliseconds(i),
        )
        .await?;
    }
    Ok(())
}

pub async fn templates(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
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
        || json!({ "success": false, "error": "Failed to fetch templates" }),
    ))
}

const TEMPLATE_TEXTS: [&str; 4] = ["name", "type", "subject", "htmlBody"];

/// The sent texts and flag of a template; `None` for a value of the wrong kind. A falsy text counts as not sent.
fn template_fields(body: &Value) -> Option<([Option<String>; 4], Option<bool>)> {
    let mut texts: [Option<String>; 4] = [None, None, None, None];
    for (slot, name) in texts.iter_mut().zip(TEMPLATE_TEXTS) {
        match body.get(name) {
            value if !truthy(value) => {}
            Some(Value::String(s)) => *slot = Some(s.clone()),
            _ => return None,
        }
    }
    let active = match body.get("isActive") {
        None => None,
        Some(Value::Bool(flag)) => Some(*flag),
        Some(_) => return None,
    };
    Some((texts, active))
}

pub async fn create_template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = || json!({ "success": false, "error": "Failed to create template" });
    let Some(mut body) = object(&bytes) else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, failed()));
    };
    if !TEMPLATE_TEXTS.iter().all(|name| truthy(body.get(*name))) {
        return Ok(reply(
            StatusCode::BAD_REQUEST,
            json!({ "success": false, "error": "Missing required fields" }),
        ));
    }
    // `null` means the default, active.
    if body.get("isActive").is_some_and(Value::is_null)
        && let Some(map) = body.as_object_mut()
    {
        map.shift_remove("isActive");
    }
    let Some(([Some(name), Some(kind), Some(subject), Some(html)], active)) =
        template_fields(&body)
    else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, failed()));
    };
    let result = async {
        let id = uuid::Uuid::new_v4().to_string();
        let fields = [
            name.as_str(),
            kind.as_str(),
            subject.as_str(),
            html.as_str(),
        ];
        insert(&state, &id, fields, active.unwrap_or(true), now_ms()).await?;
        let row = one(&state, &id).await?.ok_or(sqlx::Error::RowNotFound)?;
        Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "data": template(&row)? }),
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
    let failed = || json!({ "success": false, "error": "Failed to update template" });
    let Some((texts, active)) = object(&bytes).and_then(|body| template_fields(&body)) else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, failed()));
    };
    let result = async {
        // Nothing sent leaves the row, and its time, alone.
        if active.is_some() || texts.iter().any(Option::is_some) {
            let mut update = QueryBuilder::<MySql>::new("UPDATE email_templates SET updatedAt = ");
            update.push_bind(now_ms());
            for (column, value) in TEMPLATE_TEXTS.iter().zip(texts) {
                if let Some(value) = value {
                    update.push(", ").push(column).push(" = ").push_bind(value);
                }
            }
            if let Some(active) = active {
                update.push(", isActive = ").push_bind(active);
            }
            update.push(" WHERE id = ").push_bind(id.clone());
            update.build().execute(&state.pool).await?;
        }
        Ok(match one(&state, &id).await? {
            Some(row) => reply(
                StatusCode::OK,
                json!({ "success": true, "data": template(&row)? }),
            ),
            None => reply(StatusCode::INTERNAL_SERVER_ERROR, failed()),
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
    let failed = || json!({ "success": false, "error": "Failed to delete template" });
    let result = async {
        let done = sqlx::query("DELETE FROM email_templates WHERE id = ?")
            .bind(&id)
            .execute(&state.pool)
            .await?;
        Ok(if done.rows_affected() == 0 {
            reply(StatusCode::INTERNAL_SERVER_ERROR, failed())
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

// --- history ---

pub async fn history(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["notifications.view"]).await?;
    let failed = || json!({ "error": "Failed to fetch email history" });
    let params = Params::parse(raw.as_deref());
    let number = |name: &str, default: i64| match params.non_empty(name) {
        Some(_) => params.number(name),
        None => Some(default),
    };
    let (Some(page), Some(limit)) = (number("page", 1), number("limit", 20)) else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, failed()));
    };
    let offset = page.checked_sub(1).and_then(|p| p.checked_mul(limit));
    let Some(offset) = offset.filter(|o| *o >= 0 && limit >= 0) else {
        return Ok(reply(StatusCode::INTERNAL_SERVER_ERROR, failed()));
    };
    let status = params.non_empty("status").filter(|s| s != "all");
    let result = async {
        let total: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM email_history WHERE (? IS NULL OR status = ?)",
        )
        .bind(&status)
        .bind(&status)
        .fetch_one(&state.pool)
        .await?;
        let rows = sqlx::query(
            "SELECT id, toEmail, toName, subject, CAST(body AS CHAR) AS body, status, \
             CAST(error AS CHAR) AS error, sentAt FROM email_history WHERE (? IS NULL OR status = ?) \
             ORDER BY sentAt DESC LIMIT ? OFFSET ?",
        )
        .bind(&status)
        .bind(&status)
        .bind(limit)
        .bind(offset)
        .fetch_all(&state.pool)
        .await?;
        let history: Vec<Value> = rows
            .iter()
            .map(|row| {
                json!({
                    "id": text(row, "id"),
                    "toEmail": text(row, "toEmail"),
                    "toName": text(row, "toName"),
                    "subject": text(row, "subject"),
                    "body": text(row, "body"),
                    "status": text(row, "status"),
                    "error": text(row, "error"),
                    "sentAt": iso(when(row, "sentAt")),
                })
            })
            .collect();
        // `Math.ceil(total / limit)`, which is not a number for a limit of 0.
        let pages = (limit > 0).then(|| (total + limit - 1) / limit);
        Ok(reply(
            StatusCode::OK,
            json!({
                "success": true,
                "history": history,
                "pagination": { "page": page, "limit": limit, "total": total, "totalPages": pages },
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
    fn password_is_cleaned_or_kept() {
        let password = |p: &str| {
            settings(&json!({ "smtpPort": "587", "smtpPassword": p })).map(|s| s.password)
        };
        assert_eq!(password("ab cd ef"), Some(Some("abcdef".to_owned())));
        assert_eq!(password(MASK), Some(None));
        assert_eq!(password(""), Some(None));
        assert!(settings(&json!({ "smtpPort": "x" })).is_none());
        assert!(settings(&json!({ "smtpPort": 25, "enabled": "ya" })).is_none());
    }

    #[test]
    fn defaults_read_and_have_their_own_types() {
        let defaults: Vec<Standard> = serde_json::from_str(DEFAULTS).unwrap_or_default();
        let mut kinds: Vec<&str> = defaults.iter().map(|d| d.kind.as_str()).collect();
        kinds.sort_unstable();
        kinds.dedup();
        assert_eq!((defaults.len(), kinds.len()), (10, 10));
    }
}

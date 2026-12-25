//! The admin's payment gateway page: `GET`/`POST /api/payment-gateway/config` and
//! `GET /api/payment-gateway/webhook-logs`.
//!
//! QRIS Mandiri settings are not here yet.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use sqlx::{MySql, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::require,
    collector::iso,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    customer_reads::Page,
    error::ApiError,
    query::Params,
};

const PERMISSION: [&str; 1] = ["settings.payment"];

/// A column of `payment_gateways` the page may write.
#[derive(Clone, Copy)]
enum Column {
    Flag,
    /// Has a default, never empty of value.
    Required,
    Optional,
}

const COLUMNS: [(&str, Column); 15] = [
    ("name", Column::Required),
    ("isActive", Column::Flag),
    ("midtransClientKey", Column::Optional),
    ("midtransServerKey", Column::Optional),
    ("midtransEnvironment", Column::Required),
    ("xenditApiKey", Column::Optional),
    ("xenditWebhookToken", Column::Optional),
    ("xenditEnvironment", Column::Required),
    ("duitkuMerchantCode", Column::Optional),
    ("duitkuApiKey", Column::Optional),
    ("duitkuEnvironment", Column::Required),
    ("tripayMerchantCode", Column::Optional),
    ("tripayApiKey", Column::Optional),
    ("tripayPrivateKey", Column::Optional),
    ("tripayEnvironment", Column::Required),
];

/// The fields in the order the legacy list names them, then in the order the legacy database layer returns a row.
const LISTED: [&str; 17] = [
    "id",
    "provider",
    "name",
    "isActive",
    "midtransClientKey",
    "midtransServerKey",
    "midtransEnvironment",
    "xenditApiKey",
    "xenditWebhookToken",
    "xenditEnvironment",
    "duitkuMerchantCode",
    "duitkuApiKey",
    "duitkuEnvironment",
    "tripayMerchantCode",
    "tripayApiKey",
    "tripayPrivateKey",
    "tripayEnvironment",
];
const SAVED: [&str; 19] = [
    "id",
    "name",
    "isActive",
    "createdAt",
    "updatedAt",
    "midtransClientKey",
    "midtransEnvironment",
    "midtransServerKey",
    "provider",
    "xenditApiKey",
    "xenditEnvironment",
    "xenditWebhookToken",
    "duitkuMerchantCode",
    "duitkuApiKey",
    "duitkuEnvironment",
    "tripayMerchantCode",
    "tripayApiKey",
    "tripayPrivateKey",
    "tripayEnvironment",
];

fn shown(row: &MySqlRow, fields: &[&str]) -> Result<Value, sqlx::Error> {
    let mut shown = Map::new();
    for &field in fields {
        let value = match field {
            "isActive" => json!(row.try_get::<bool, _>(field)?),
            "createdAt" | "updatedAt" => iso(when(row, field)),
            _ => json!(text(row, field)),
        };
        shown.insert(field.to_owned(), value);
    }
    Ok(Value::Object(shown))
}

fn server_error(error: sqlx::Error, message: &str) -> Response {
    tracing::error!(%error, message);
    (
        StatusCode::INTERNAL_SERVER_ERROR,
        Json(json!({ "error": message })),
    )
        .into_response()
}

pub async fn configs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &PERMISSION).await?;
    let listed = sqlx::query("SELECT * FROM payment_gateways")
        .fetch_all(&state.pool)
        .await
        .and_then(|rows| {
            rows.iter()
                .map(|row| shown(row, &LISTED))
                .collect::<Result<Vec<_>, _>>()
        });
    Ok(match listed {
        Ok(listed) => Json(listed).into_response(),
        Err(error) => server_error(error, "Failed to fetch payment gateway configs"),
    })
}

/// What one request writes. `None` when a field is unknown or of the wrong kind, which the legacy database layer
/// refuses as a whole. Stricter than legacy: the id and the times cannot be set.
fn changes(body: &Map<String, Value>) -> Option<Vec<(&'static str, &Value)>> {
    body.iter()
        .filter(|(name, _)| *name != "provider")
        .map(|(name, value)| {
            let (column, kind) = COLUMNS.iter().find(|(column, _)| column == name)?;
            let fits = match kind {
                Column::Flag => value.is_boolean(),
                Column::Required => value.is_string(),
                Column::Optional => value.is_string() || value.is_null(),
            };
            fits.then_some((*column, value))
        })
        .collect()
}

pub async fn save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &PERMISSION).await?;
    const FAILED: &str = "Failed to save payment gateway config";
    let failed = || {
        (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": FAILED })),
        )
            .into_response()
    };
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(&bytes) else {
        return Ok(failed());
    };
    let provider = match body.get("provider") {
        Some(Value::String(provider)) if !provider.is_empty() => provider,
        None | Some(Value::Null | Value::Bool(false) | Value::String(_)) => {
            return Ok((
                StatusCode::BAD_REQUEST,
                Json(json!({ "error": "Provider is required" })),
            )
                .into_response());
        }
        Some(_) => return Ok(failed()),
    };
    let Some(changes) = changes(&body) else {
        return Ok(failed());
    };
    Ok(match store(&state, provider, &changes).await {
        Ok(saved) => Json(saved).into_response(),
        Err(error) => server_error(error, FAILED),
    })
}

async fn store(
    state: &AppState,
    provider: &str,
    changes: &[(&'static str, &Value)],
) -> Result<Value, sqlx::Error> {
    let now = now_ms();
    let existing: Option<String> =
        sqlx::query_scalar("SELECT id FROM payment_gateways WHERE provider = ?")
            .bind(provider)
            .fetch_optional(&state.pool)
            .await?;
    if existing.is_none() {
        let named = changes.iter().any(|(column, _)| *column == "name");
        let mut letters = provider.chars();
        let name = letters.next().map_or_else(String::new, |first| {
            first.to_uppercase().collect::<String>() + letters.as_str()
        });
        let mut insert = QueryBuilder::<MySql>::new(
            "INSERT INTO payment_gateways (id, provider, createdAt, updatedAt",
        );
        // Column names come from `COLUMNS`, never from the request.
        for (column, _) in changes {
            insert.push(", ").push(*column);
        }
        if !named {
            insert.push(", name");
        }
        insert.push(") VALUES (");
        let mut values = insert.separated(", ");
        values
            .push_bind(uuid::Uuid::new_v4().to_string())
            .push_bind(provider)
            .push_bind(now)
            .push_bind(now);
        for (_, value) in changes {
            match value {
                Value::Bool(flag) => values.push_bind(*flag),
                other => values.push_bind(other.as_str()),
            };
        }
        if !named {
            values.push_bind(name);
        }
        insert.push(")");
        insert.build().execute(&state.pool).await?;
    } else if !changes.is_empty() {
        let mut update = QueryBuilder::<MySql>::new("UPDATE payment_gateways SET updatedAt = ");
        update.push_bind(now);
        for (column, value) in changes {
            update.push(", ").push(*column).push(" = ");
            match value {
                Value::Bool(flag) => update.push_bind(*flag),
                other => update.push_bind(other.as_str()),
            };
        }
        update.push(" WHERE provider = ").push_bind(provider);
        update.build().execute(&state.pool).await?;
    }
    let row = sqlx::query("SELECT * FROM payment_gateways WHERE provider = ?")
        .bind(provider)
        .fetch_one(&state.pool)
        .await?;
    shown(&row, &SAVED)
}

// ── The log ──

fn filtered(query: &mut QueryBuilder<MySql>, params: &Params) {
    query.push(" FROM webhook_logs WHERE 1 = 1");
    if let Some(gateway) = params.non_empty("gateway") {
        query.push(" AND gateway = ").push_bind(gateway);
    }
    if let Some(order) = params.non_empty("orderId") {
        let part = order
            .replace('\\', "\\\\")
            .replace('%', "\\%")
            .replace('_', "\\_");
        query
            .push(" AND orderId LIKE ")
            .push_bind(format!("%{part}%"));
    }
    if let Some(status) = params.non_empty("status") {
        query.push(" AND status = ").push_bind(status);
    }
    if let Some(success) = params.get("success") {
        query.push(" AND success = ").push_bind(success == "true");
    }
}

pub async fn webhook_logs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    require(&state, &headers, &PERMISSION).await?;
    const FAILED: &str = "Failed to fetch webhook logs";
    let params = Params::parse(raw.as_deref());
    let Some(page) = Page::read(&params, 50) else {
        return Ok((
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": FAILED })),
        )
            .into_response());
    };
    Ok(match logged(&state, &params, &page).await {
        Ok(body) => Json(body).into_response(),
        Err(error) => server_error(error, FAILED),
    })
}

async fn logged(state: &AppState, params: &Params, page: &Page) -> Result<Value, sqlx::Error> {
    let mut query = QueryBuilder::<MySql>::new(
        "SELECT id, gateway, orderId, status, transactionId, amount, success, errorMessage, createdAt, payload, response",
    );
    filtered(&mut query, params);
    page.push(&mut query, "createdAt");
    let mut rows = query.build().fetch_all(&state.pool).await?;
    page.arrange(&mut rows);
    let mut count = QueryBuilder::<MySql>::new("SELECT COUNT(*)");
    filtered(&mut count, params);
    let total: i64 = count.build_query_scalar().fetch_one(&state.pool).await?;
    let logs = rows
        .iter()
        .map(|row| {
            Ok(json!({
                "id": row.try_get::<String, _>("id")?,
                "gateway": text(row, "gateway"),
                "orderId": text(row, "orderId"),
                "status": text(row, "status"),
                "transactionId": text(row, "transactionId"),
                "amount": row.try_get::<Option<i32>, _>("amount")?,
                "success": row.try_get::<bool, _>("success")?,
                "errorMessage": text(row, "errorMessage"),
                "createdAt": iso(when(row, "createdAt")),
                "payload": text(row, "payload"),
                "response": text(row, "response"),
            }))
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    Ok(json!({ "logs": logs, "pagination": page.json(total) }))
}

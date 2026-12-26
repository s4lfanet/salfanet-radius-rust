//! QRIS Mandiri settings: `GET`/`POST /api/payment-gateway/qris-mandiri`. They live in the company row.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use salfanet_domain::qris_code;
use serde_json::{Map, Value, json};
use sqlx::{MySql, QueryBuilder, Row};

use crate::{
    AppState, admin::require, collector_pay::text, collector_setoran::now_ms, error::ApiError,
};

const PERMISSION: [&str; 1] = ["settings.payment"];

fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub async fn config(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &PERMISSION).await?;
    Ok(match read(&state).await {
        Ok(body) => Json(body).into_response(),
        Err(error) => {
            tracing::error!(%error, "Get QRIS Mandiri config error");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch QRIS Mandiri config",
            )
        }
    })
}

async fn read(state: &AppState) -> Result<Value, sqlx::Error> {
    let row = sqlx::query(
        "SELECT qrisEnabled, qrisStaticCode, qrisMerchantName, qrisDeviceKey, qrisDeviceSecret,
                qrisUniqueMin, qrisUniqueMax FROM companies LIMIT 1",
    )
    .fetch_optional(&state.pool)
    .await?;
    let Some(row) = row else {
        return Ok(json!({
            "qrisEnabled": false,
            "qrisStaticCode": "",
            "qrisMerchantName": "",
            "qrisDeviceKey": "",
            "qrisUniqueMin": 1,
            "qrisUniqueMax": 999,
        }));
    };
    let code = text(&row, "qrisStaticCode").unwrap_or_default();
    let merchant = (!code.is_empty()).then(|| qris_code::merchant(&code));
    let valid = !code.is_empty() && qris_code::is_valid(&code);
    let name = text(&row, "qrisMerchantName")
        .filter(|name| !name.is_empty())
        .or_else(|| merchant.as_ref().map(|m| m.name.clone()))
        .unwrap_or_default();
    Ok(json!({
        "qrisEnabled": row.try_get::<Option<bool>, _>("qrisEnabled")?.unwrap_or(false),
        "qrisStaticCode": code,
        "qrisMerchantName": name,
        "qrisDeviceKey": text(&row, "qrisDeviceKey").unwrap_or_default(),
        "qrisDeviceSecret": text(&row, "qrisDeviceSecret").unwrap_or_default(),
        "qrisUniqueMin": row.try_get::<Option<i32>, _>("qrisUniqueMin")?.unwrap_or(1),
        "qrisUniqueMax": row.try_get::<Option<i32>, _>("qrisUniqueMax")?.unwrap_or(999),
        "isValid": valid,
        "merchantInfo": merchant.map(|m| json!({
            "merchantName": m.name,
            "merchantCity": m.city,
            "merchantId": m.id,
            "isValid": valid,
        })),
    }))
}

/// JavaScript truthiness.
pub(crate) fn truthy(value: Option<&Value>) -> bool {
    match value {
        None | Some(Value::Null) => false,
        Some(Value::Bool(flag)) => *flag,
        Some(Value::Number(n)) => n.as_f64() != Some(0.0),
        Some(Value::String(s)) => !s.is_empty(),
        Some(_) => true,
    }
}

/// A text field of the request: not sent, emptied, or a value. `Err` for another kind of value.
fn sent(body: &Map<String, Value>, name: &str) -> Result<Option<Option<String>>, ()> {
    Ok(match body.get(name) {
        None => None,
        Some(Value::Null | Value::Bool(false)) => Some(None),
        Some(Value::String(s)) => Some(Some(s.trim().to_owned()).filter(|s| !s.is_empty())),
        Some(_) => return Err(()),
    })
}

/// The unique code bound, clamped to 1..=999. Stricter than legacy, which answers success to a value that is not a
/// whole number: that is refused here.
fn bound(value: Option<&Value>) -> Result<Option<i32>, ()> {
    let number = match value {
        None | Some(Value::Null) => return Ok(None),
        Some(Value::Number(n)) => n.as_f64().ok_or(())?,
        Some(Value::String(s)) if s.trim().is_empty() => 0.0,
        Some(Value::String(s)) => s.trim().parse::<f64>().map_err(|_| ())?,
        Some(_) => return Err(()),
    };
    if number.is_nan() {
        return Err(());
    }
    let clamped = number.clamp(1.0, 999.0);
    if clamped.fract() != 0.0 {
        return Err(());
    }
    format!("{clamped:.0}").parse().map(Some).map_err(|_| ())
}

fn credential() -> String {
    uuid::Uuid::new_v4().simple().to_string()
}

pub async fn save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &PERMISSION).await?;
    Ok(match store(&state, &bytes).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(%error, "Save QRIS Mandiri config error");
            failed()
        }
    })
}

fn failed() -> Response {
    refused(
        StatusCode::INTERNAL_SERVER_ERROR,
        "Failed to save QRIS Mandiri config",
    )
}

async fn store(state: &AppState, bytes: &[u8]) -> Result<Response, sqlx::Error> {
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(bytes) else {
        return Ok(failed());
    };
    // Stricter than legacy: a value of the wrong kind is refused, never stored as text.
    let code = match body.get("qrisStaticCode") {
        None => None,
        Some(Value::Null) => Some(None),
        Some(Value::String(s)) => Some(Some(s.trim()).filter(|s| !s.is_empty())),
        Some(_) => return Ok(failed()),
    };
    if let Some(Some(code)) = code
        && !qris_code::is_valid(code)
    {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            "QRIS static code tidak valid. Pastikan kode QRIS benar dari bank/merchant.",
        ));
    }
    let company = sqlx::query("SELECT id, qrisDeviceKey, qrisDeviceSecret FROM companies LIMIT 1")
        .fetch_optional(&state.pool)
        .await?;
    let Some(company) = company else {
        return Ok(refused(StatusCode::NOT_FOUND, "Company not found"));
    };

    let enabled = truthy(body.get("qrisEnabled"));
    let (Ok(key), Ok(secret), Ok(min), Ok(max)) = (
        sent(&body, "qrisDeviceKey"),
        sent(&body, "qrisDeviceSecret"),
        bound(body.get("qrisUniqueMin")),
        bound(body.get("qrisUniqueMax")),
    ) else {
        return Ok(failed());
    };
    // What was sent, else what is stored. A new one is made only when asked for, or when QRIS is on and there is
    // none: one minted on every save would cut off the listener phones already set up.
    let mut key = key.unwrap_or_else(|| text(&company, "qrisDeviceKey"));
    if enabled && key.as_ref().is_none_or(String::is_empty) {
        key = Some(credential());
    }
    let mut secret = secret.unwrap_or_else(|| text(&company, "qrisDeviceSecret"));
    if truthy(body.get("generateSecret"))
        || (enabled && secret.as_ref().is_none_or(String::is_empty))
    {
        secret = Some(credential());
    }
    if let (Some(min), Some(max)) = (min, max)
        && min > max
    {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            "Angka unik minimum tidak boleh lebih besar dari maksimum",
        ));
    }
    let name = match body.get("qrisMerchantName") {
        Some(Value::String(name)) => Some(name.as_str()).filter(|name| !name.is_empty()),
        other if !truthy(other) => None,
        _ => return Ok(failed()),
    };

    let mut update = QueryBuilder::<MySql>::new("UPDATE companies SET updatedAt = ");
    update.push_bind(now_ms());
    update.push(", qrisEnabled = ").push_bind(enabled);
    if let Some(code) = code {
        update.push(", qrisStaticCode = ").push_bind(code);
    }
    update.push(", qrisMerchantName = ").push_bind(name);
    update.push(", qrisDeviceKey = ").push_bind(key.clone());
    update
        .push(", qrisDeviceSecret = ")
        .push_bind(secret.clone());
    if let Some(min) = min {
        update.push(", qrisUniqueMin = ").push_bind(min);
    }
    if let Some(max) = max {
        update.push(", qrisUniqueMax = ").push_bind(max);
    }
    update
        .push(" WHERE id = ")
        .push_bind(company.try_get::<String, _>("id")?);
    update.build().execute(&state.pool).await?;

    Ok(Json(json!({
        "success": true,
        "message": "QRIS Mandiri config saved successfully",
        "qrisDeviceKey": key,
        "qrisDeviceSecret": secret,
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bounds_are_clamped_like_legacy() {
        assert_eq!(bound(None), Ok(None));
        assert_eq!(bound(Some(&json!(0))), Ok(Some(1)));
        assert_eq!(bound(Some(&json!("5000"))), Ok(Some(999)));
        assert_eq!(bound(Some(&json!(""))), Ok(Some(1)));
        assert_eq!(bound(Some(&json!(2.5))), Err(()));
        assert_eq!(bound(Some(&json!("abc"))), Err(()));
    }
}

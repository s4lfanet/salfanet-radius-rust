//! The pages a customer opens from a payment link, without signing in: `GET /api/pay/{token}`,
//! `GET /api/pay/manual?token=` and `POST /api/upload/payment-proof`.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{ConnectInfo, Multipart, Path, Query, State, multipart::MultipartRejection},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use chrono::NaiveDateTime;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector::iso,
    rate_limit::{self, Preset},
};

/// `RateLimitPresets.strict`
const STRICT: Preset = Preset {
    max: 5,
    window_ms: 60_000,
};
const MAX_PROOF: usize = 5 * 1024 * 1024;
const TOO_LARGE: &str = "File size exceeds 5MB limit.";
const UPLOAD_FAILED: &str = "Upload failed";

fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "success": false, "error": message }))).into_response()
}

fn failed(error: sqlx::Error, message: &str) -> Response {
    tracing::error!(%error, message);
    refused(StatusCode::INTERNAL_SERVER_ERROR, message)
}

fn optional(row: &MySqlRow, column: &str) -> Result<Option<String>, sqlx::Error> {
    row.try_get(column)
}

fn time(row: &MySqlRow, column: &str) -> Result<Value, sqlx::Error> {
    Ok(iso(row.try_get::<Option<NaiveDateTime>, _>(column)?))
}

/// The first of these that is not empty, as the legacy `a || b || c`.
fn either(values: [Option<String>; 2], otherwise: &str) -> String {
    values
        .into_iter()
        .flatten()
        .find(|value| !value.is_empty())
        .unwrap_or_else(|| otherwise.to_owned())
}

// ── `GET /api/pay/{token}` ──

pub async fn by_token(State(state): State<Arc<AppState>>, Path(token): Path<String>) -> Response {
    open_bill(&state.pool, token.trim())
        .await
        .unwrap_or_else(|error| failed(error, "Gagal memuat invoice"))
}

async fn open_bill(pool: &MySqlPool, token: &str) -> Result<Response, sqlx::Error> {
    const SELECT: &str =
        "SELECT i.id, i.invoiceNumber, i.amount, i.status, i.dueDate, i.paidAt, i.userId,
            i.customerName, i.customerUsername, i.customerPhone,
            u.name AS userName, u.username, u.phone AS userPhone
         FROM invoices i LEFT JOIN pppoe_users u ON u.id = i.userId";
    let mut found = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{SELECT} WHERE i.paymentToken = ? LIMIT 1"
    )))
    .bind(token)
    .fetch_optional(pool)
    .await?;
    // A link may also carry the bill's number.
    if found.is_none() {
        found = sqlx::query(sqlx::AssertSqlSafe(format!(
            "{SELECT} WHERE i.invoiceNumber = ? LIMIT 1"
        )))
        .bind(token)
        .fetch_optional(pool)
        .await?;
    }
    let Some(row) = found else {
        return Ok(refused(
            StatusCode::NOT_FOUND,
            "Invoice tidak ditemukan atau token tidak valid",
        ));
    };
    let id: String = row.try_get("id")?;
    let status: String = row.try_get("status")?;
    if status == "PAID" {
        return Ok(refused(StatusCode::BAD_REQUEST, "Invoice ini sudah lunas"));
    }
    let transfer = sqlx::query_scalar::<_, String>(
        "SELECT status FROM manual_payments
         WHERE invoiceId = ? AND status IN ('PENDING', 'APPROVED') LIMIT 1",
    )
    .bind(&id)
    .fetch_optional(pool)
    .await?;
    match transfer.as_deref() {
        Some("PENDING") => {
            return Ok(refused(
                StatusCode::BAD_REQUEST,
                "Konfirmasi pembayaran untuk invoice ini sedang dalam proses review. Silakan tunggu verifikasi dari admin.",
            ));
        }
        Some(_) => {
            return Ok(refused(
                StatusCode::BAD_REQUEST,
                "Pembayaran untuk invoice ini sudah disetujui sebelumnya.",
            ));
        }
        None => {}
    }
    Ok(Json(json!({
        "success": true,
        "invoice": {
            "id": id,
            "invoiceNumber": row.try_get::<String, _>("invoiceNumber")?,
            "amount": row.try_get::<i32, _>("amount")?,
            "status": status,
            "dueDate": time(&row, "dueDate")?,
            "paidAt": time(&row, "paidAt")?,
            "customerName": either([optional(&row, "customerName")?, optional(&row, "userName")?], "Customer"),
            "customerUsername": either([optional(&row, "customerUsername")?, optional(&row, "username")?], ""),
            "customerPhone": either([optional(&row, "customerPhone")?, optional(&row, "userPhone")?], ""),
            "userId": optional(&row, "userId")?,
        },
    }))
    .into_response())
}

// ── `GET /api/pay/manual?token=` ──

#[derive(Deserialize)]
pub struct Link {
    token: Option<String>,
}

pub async fn manual(State(state): State<Arc<AppState>>, Query(link): Query<Link>) -> Response {
    let Some(token) = link.token.filter(|token| !token.is_empty()) else {
        return refused(StatusCode::BAD_REQUEST, "Payment token required");
    };
    transfer_page(&state.pool, &token)
        .await
        .unwrap_or_else(|error| failed(error, "Failed to fetch payment information"))
}

async fn transfer_page(pool: &MySqlPool, token: &str) -> Result<Response, sqlx::Error> {
    let Some(row) = sqlx::query(
        "SELECT i.id, i.invoiceNumber, i.amount, i.status, i.dueDate, i.customerName, i.customerPhone,
                u.id AS userId, u.name AS userName, u.username, u.phone AS userPhone, u.email,
                p.name AS profileName
         FROM invoices i
         LEFT JOIN pppoe_users u ON u.id = i.userId
         LEFT JOIN pppoe_profiles p ON p.id = u.profileId
         WHERE i.paymentToken = ?",
    )
    .bind(token)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(refused(StatusCode::NOT_FOUND, "Invoice not found"));
    };
    let id: String = row.try_get("id")?;
    let status: String = row.try_get("status")?;
    if status == "PAID" {
        return Ok((
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "Invoice already paid", "isPaid": true })),
        )
            .into_response());
    }
    // Text, because MySQL 8 has a real `JSON` type that sqlx does not decode as a string.
    let accounts = sqlx::query_scalar::<_, Option<String>>(
        "SELECT CAST(bankAccounts AS CHAR) FROM companies LIMIT 1",
    )
    .fetch_optional(pool)
    .await?
    .flatten();
    let pending = sqlx::query(
        "SELECT id, CAST(amount AS CHAR) AS amount, bankName, accountName, paymentDate, status, createdAt
         FROM manual_payments WHERE invoiceId = ? AND status = 'PENDING' LIMIT 1",
    )
    .bind(&id)
    .fetch_optional(pool)
    .await?;

    let user = match optional(&row, "userId")? {
        None => Value::Null,
        Some(user_id) => {
            let mut user = Map::new();
            user.insert("id".to_owned(), json!(user_id));
            user.insert("name".to_owned(), json!(optional(&row, "userName")?));
            user.insert("username".to_owned(), json!(optional(&row, "username")?));
            user.insert("phone".to_owned(), json!(optional(&row, "userPhone")?));
            user.insert("email".to_owned(), json!(optional(&row, "email")?));
            if let Some(profile) = optional(&row, "profileName")? {
                user.insert("profileName".to_owned(), json!(profile));
            }
            Value::Object(user)
        }
    };
    let waiting = pending.as_ref().map(waiting_transfer).transpose()?;
    Ok(Json(json!({
        "success": true,
        "data": {
            "invoice": {
                "id": id,
                "invoiceNumber": row.try_get::<String, _>("invoiceNumber")?,
                "amount": row.try_get::<i32, _>("amount")?,
                "dueDate": time(&row, "dueDate")?,
                "status": status,
                "customerName": optional(&row, "customerName")?,
                "customerPhone": optional(&row, "customerPhone")?,
            },
            "user": user,
            "bankAccounts": bank_accounts(accounts.as_deref()),
            "hasPendingPayment": waiting.is_some(),
            "pendingPayment": waiting,
        },
    }))
    .into_response())
}

fn waiting_transfer(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    let amount: String = row.try_get("amount")?;
    Ok(json!({
        "id": row.try_get::<String, _>("id")?,
        "amount": trimmed(&amount),
        "bankName": row.try_get::<String, _>("bankName")?,
        "accountName": row.try_get::<String, _>("accountName")?,
        "paymentDate": time(row, "paymentDate")?,
        "status": row.try_get::<String, _>("status")?,
        "createdAt": time(row, "createdAt")?,
    }))
}

/// A decimal as Prisma writes it: no trailing zeros.
fn trimmed(amount: &str) -> &str {
    if amount.contains('.') {
        amount.trim_end_matches('0').trim_end_matches('.')
    } else {
        amount
    }
}

/// The column holds JSON, or a JSON text that holds JSON; anything unreadable is an empty list.
fn bank_accounts(column: Option<&str>) -> Value {
    let empty = || json!([]);
    match column.and_then(|text| serde_json::from_str::<Value>(text).ok()) {
        Some(Value::String(inner)) if !inner.is_empty() => {
            serde_json::from_str(&inner).unwrap_or_else(|_| empty())
        }
        Some(Value::Null | Value::Bool(false) | Value::String(_)) | None => empty(),
        Some(value) => value,
    }
}

// ── `POST /api/upload/payment-proof` ──

/// The type by the file's first bytes. The name and the declared type are the sender's, so neither is used.
pub(crate) fn image_type(bytes: &[u8]) -> Option<&'static str> {
    if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        Some("png")
    } else if bytes.starts_with(&[0xff, 0xd8, 0xff]) {
        Some("jpg")
    } else if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && &bytes[8..12] == b"WEBP" {
        Some("webp")
    } else {
        None
    }
}

/// No sign-in: the payment link's page sends the receipt before the transfer is filed.
pub async fn upload(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    form: Result<Multipart, MultipartRejection>,
) -> Response {
    if state.limiter.limited(
        &headers,
        Some(peer.ip()),
        uri.path(),
        STRICT,
        rate_limit::now_ms(),
    ) {
        // Read what is being sent first: closing on a sender mid-body loses the answer.
        if let Ok(mut form) = form {
            drain(&mut form).await;
        }
        return refused(
            StatusCode::TOO_MANY_REQUESTS,
            "Too many uploads. Try again later.",
        );
    }
    match store(&state, form).await {
        Ok(filename) => Json(json!({
            "success": true,
            "url": format!("/uploads/payment-proofs/{filename}"),
            "filename": filename,
        }))
        .into_response(),
        Err(response) => response,
    }
}

/// Reads the rest of a form and throws it away; the route's body limit bounds it.
async fn drain(form: &mut Multipart) {
    while let Ok(Some(mut field)) = form.next_field().await {
        while let Ok(Some(_)) = field.chunk().await {}
    }
}

async fn store(
    state: &AppState,
    form: Result<Multipart, MultipartRejection>,
) -> Result<String, Response> {
    let broken = || refused(StatusCode::INTERNAL_SERVER_ERROR, UPLOAD_FAILED);
    let unreadable = |status: StatusCode| {
        if status == StatusCode::PAYLOAD_TOO_LARGE {
            refused(StatusCode::BAD_REQUEST, TOO_LARGE)
        } else {
            broken()
        }
    };
    let mut form = form.map_err(|_| broken())?;
    let mut file = None;
    while let Some(field) = form
        .next_field()
        .await
        .map_err(|e| unreadable(e.status()))?
    {
        if file.is_none() && field.name() == Some("file") {
            file = Some(field.bytes().await.map_err(|e| unreadable(e.status()))?);
        }
    }
    let Some(file) = file else {
        return Err(refused(StatusCode::BAD_REQUEST, "No file uploaded"));
    };
    if file.len() > MAX_PROOF {
        return Err(refused(StatusCode::BAD_REQUEST, TOO_LARGE));
    }
    let Some(kind) = image_type(&file) else {
        return Err(refused(
            StatusCode::BAD_REQUEST,
            "Invalid file type. Only JPG, PNG, and WebP are allowed.",
        ));
    };
    let mut id = [0_u8; 8];
    getrandom::fill(&mut id).map_err(|error| {
        tracing::error!(%error, "no random bytes");
        broken()
    })?;
    let filename = format!(
        "payment-proof-{}-{:016x}.{kind}",
        rate_limit::now_ms(),
        u64::from_be_bytes(id)
    );
    let directory = state.upload_dir.join("payment-proofs");
    let written = async {
        tokio::fs::create_dir_all(&directory).await?;
        tokio::fs::write(directory.join(&filename), &file).await
    };
    written.await.map_err(|error| {
        tracing::error!(%error, "payment proof not stored");
        broken()
    })?;
    Ok(filename)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn knows_an_image_by_its_bytes() {
        assert_eq!(image_type(b"\x89PNG\r\n\x1a\nrest"), Some("png"));
        assert_eq!(image_type(&[0xff, 0xd8, 0xff, 0xe0]), Some("jpg"));
        assert_eq!(image_type(b"RIFF....WEBPrest"), Some("webp"));
        assert_eq!(image_type(b"RIFF....WAVE"), None);
        assert_eq!(image_type(b"<svg onload=alert(1)>"), None);
    }

    #[test]
    fn reads_bank_accounts_stored_either_way() {
        let list = json!([{ "bankName": "BCA" }]);
        assert_eq!(bank_accounts(Some(r#"[{"bankName":"BCA"}]"#)), list);
        assert_eq!(bank_accounts(Some(r#""[{\"bankName\":\"BCA\"}]""#)), list);
        assert_eq!(bank_accounts(Some("\"not json\"")), json!([]));
        assert_eq!(bank_accounts(None), json!([]));
        assert_eq!(trimmed("150000.00"), "150000");
        assert_eq!(trimmed("10.50"), "10.5");
    }
}

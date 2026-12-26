//! `/api/payment/qris-notify`: the listener on the merchant's phone reports money received. A signed notification
//! whose amount matches one waiting QR settles that order, through the same path as a gateway callback.
//!
//! The signature is HMAC-SHA256 of `device_key|amount|timestamp|nonce` with the device secret. A used nonce is
//! remembered in memory, as in legacy, so it is forgotten at a restart and not shared with the Node process.

use std::{
    collections::HashMap,
    net::SocketAddr,
    sync::{Arc, LazyLock, Mutex, PoisonError},
};

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use chrono::Duration;
use hmac::{Hmac, KeyInit, Mac};
use salfanet_domain::qris_text;
use serde_json::{Map, Value, json};
use sha2::Sha256;
use sqlx::Row;

use crate::{
    AppState,
    collector::iso,
    collector_pay::text,
    collector_setoran::now_ms,
    collector_users::thousands,
    qris_manual::{self, PENDING, Pending},
    rate_limit::{self, Preset},
    webhook_balance::Failure,
};

/// `RateLimitPresets.strict`
const STRICT: Preset = Preset {
    max: 5,
    window_ms: 60_000,
};
const CLOCK_SKEW_SECONDS: f64 = 300.0;
const NONCE_TTL_MS: u64 = 600_000;

static NONCES: LazyLock<Mutex<HashMap<String, u64>>> = LazyLock::new(Mutex::default);

/// `false` when this nonce was used in the last ten minutes.
fn claim_nonce(key: String, now: u64) -> bool {
    let mut used = NONCES.lock().unwrap_or_else(PoisonError::into_inner);
    used.retain(|_, at| now.saturating_sub(*at) <= NONCE_TTL_MS);
    used.insert(key, now).is_none()
}

fn answer(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn ok(body: Value) -> Response {
    answer(StatusCode::OK, body)
}

/// Opened in a browser to check the address.
pub async fn hello() -> Response {
    ok(json!({
        "ok": true,
        "message": "Endpoint QRIS aktif. Kasir QRIS di aplikasi Admin mengirim notifikasi pembayaran ke sini dengan POST; gunakan Tes koneksi ke server di Kasir QRIS untuk memeriksa Device Key dan Device Secret.",
    }))
}

pub async fn receive(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    bytes: Bytes,
) -> Response {
    if state.limiter.limited(
        &headers,
        Some(peer.ip()),
        uri.path(),
        STRICT,
        rate_limit::now_ms(),
    ) {
        return answer(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "error": "Too many requests" }),
        );
    }
    let failed = || {
        answer(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({ "error": "Failed to process QRIS notification" }),
        )
    };
    let Ok(Value::Object(body)) = serde_json::from_slice::<Value>(&bytes) else {
        return failed();
    };
    match notified(&state, &body).await {
        Ok(response) => response,
        Err(error) => {
            tracing::error!(%error, "QRIS notification not processed");
            failed()
        }
    }
}

/// What the phone sent. A text field of another kind counts as not sent.
struct Signed<'a> {
    key: &'a str,
    timestamp: f64,
    nonce: &'a str,
    signature: &'a str,
}

impl<'a> Signed<'a> {
    fn read(body: &'a Map<String, Value>) -> Self {
        let field = |name: &str| body.get(name).and_then(Value::as_str).unwrap_or_default();
        Self {
            key: field("device_key"),
            timestamp: body.get("timestamp").and_then(Value::as_f64).unwrap_or(0.0),
            nonce: field("nonce"),
            signature: field("signature"),
        }
    }

    /// `Err` carries the legacy reason.
    fn verify(&self, secret: &str, amount: i64, now_ms: u64) -> Result<(), &'static str> {
        if !(8..=128).contains(&self.nonce.encode_utf16().count()) {
            return Err("invalid_nonce");
        }
        if self.signature.is_empty() {
            return Err("missing_signature");
        }
        if self.timestamp <= 0.0 {
            return Err("invalid_timestamp");
        }
        let now = std::time::Duration::from_millis(now_ms).as_secs();
        #[allow(clippy::cast_precision_loss)]
        let skew = (now as f64 - self.timestamp).abs();
        if skew > CLOCK_SKEW_SECONDS {
            return Err("timestamp_out_of_window");
        }
        let given = self.signature.to_lowercase();
        let given = given.trim();
        // The legacy comparison throws on another length.
        if given.len() != 64 {
            return Err("exception");
        }
        let canonical = format!("{}|{amount}|{}|{}", self.key, self.timestamp, self.nonce);
        let Ok(mut mac) = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes()) else {
            return Err("exception");
        };
        mac.update(canonical.as_bytes());
        let expected: Vec<u8> = mac
            .finalize()
            .into_bytes()
            .iter()
            .flat_map(|b| format!("{b:02x}").into_bytes())
            .collect();
        if same(&expected, given.as_bytes()) {
            Ok(())
        } else {
            Err("signature_mismatch")
        }
    }
}

/// Equality that takes as long wherever the first difference is.
fn same(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0, |all, (x, y)| all | (x ^ y)) == 0
}

struct Device {
    key: Option<String>,
    secret: Option<String>,
    enabled: bool,
}

async fn device(state: &AppState) -> Result<Device, sqlx::Error> {
    let row =
        sqlx::query("SELECT qrisDeviceKey, qrisDeviceSecret, qrisEnabled FROM companies LIMIT 1")
            .fetch_optional(&state.pool)
            .await?;
    let Some(row) = row else {
        return Ok(Device {
            key: None,
            secret: None,
            enabled: false,
        });
    };
    let filled = |name: &str| text(&row, name).filter(|v| !v.is_empty());
    Ok(Device {
        key: filled("qrisDeviceKey"),
        secret: filled("qrisDeviceSecret"),
        enabled: row
            .try_get::<Option<bool>, _>("qrisEnabled")?
            .unwrap_or(false),
    })
}

impl Device {
    fn knows(&self, key: &str) -> bool {
        self.key
            .as_deref()
            .is_some_and(|ours| same(ours.as_bytes(), key.as_bytes()))
    }
}

/// The app's "test connection": checks the key and the signature of amount 0, touching no payment.
async fn connection_test(state: &AppState, signed: &Signed<'_>) -> Result<Response, sqlx::Error> {
    let refused = |message: &str| {
        answer(
            StatusCode::UNAUTHORIZED,
            json!({ "success": false, "error": message }),
        )
    };
    let device = device(state).await?;
    if !device.knows(signed.key) {
        return Ok(refused(
            "Device Key tidak cocok dengan pengaturan QRIS Mandiri di server.",
        ));
    }
    let Some(secret) = device.secret.as_deref() else {
        return Ok(refused(
            "Server belum punya Device Secret. Buat di Payment Gateway → QRIS Mandiri.",
        ));
    };
    if let Err(reason) = signed.verify(secret, 0, rate_limit::now_ms()) {
        return Ok(refused(&match reason {
            "missing_signature" => "Device Secret belum diisi di aplikasi.".to_owned(),
            "signature_mismatch" => {
                "Device Secret di aplikasi tidak sama dengan di server.".to_owned()
            }
            "timestamp_out_of_window" => {
                "Jam HP berbeda lebih dari 5 menit dari server. Aktifkan waktu otomatis.".to_owned()
            }
            other => format!("Tanda tangan ditolak ({other})."),
        }));
    }
    Ok(ok(json!({
        "success": true,
        "message": if device.enabled {
            "Koneksi OK: Device Key dan Device Secret cocok."
        } else {
            "Kunci cocok, tetapi QRIS Mandiri sedang nonaktif di server."
        },
    })))
}

/// Keeps a notification for the admin. A failure to write it is only logged.
async fn note(
    state: &AppState,
    status: &str,
    amount: i64,
    detail: Map<String, Value>,
    error: Option<&str>,
) {
    let order = detail.get("orderId").and_then(Value::as_str).map_or_else(
        || format!("QRIS-{}-{}", status.to_uppercase(), rate_limit::now_ms()),
        str::to_owned,
    );
    let payload: String = Value::Object(detail)
        .to_string()
        .chars()
        .take(2000)
        .collect();
    let written = sqlx::query(
        "INSERT INTO webhook_logs (id, gateway, orderId, status, amount, payload, success, errorMessage, createdAt)
         VALUES (?, 'qris_own', ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(order)
    .bind(status)
    .bind(amount)
    .bind(payload)
    .bind(error.is_none())
    .bind(error)
    .bind(now_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = written {
        tracing::error!(%error, "QRIS notification not kept");
    }
}

/// An object whose fields are left out when not sent, as `JSON.stringify` does.
fn detail(fields: &[(&str, Option<&Value>)]) -> Map<String, Value> {
    fields
        .iter()
        .filter_map(|(name, value)| value.map(|v| ((*name).to_owned(), v.clone())))
        .collect()
}

fn already(invoice: Option<&str>) -> Response {
    ok(json!({
        "success": true,
        "paid": true,
        "message": "Pembayaran sudah diproses sebelumnya",
        "invoiceId": invoice,
    }))
}

async fn notified(state: &AppState, body: &Map<String, Value>) -> Result<Response, Failure> {
    let signed = Signed::read(body);
    if body.get("test") == Some(&Value::Bool(true)) {
        return Ok(connection_test(state, &signed).await?);
    }
    // 255 characters, as the legacy code cuts it.
    let raw: String = body
        .get("raw_text")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .chars()
        .take(255)
        .collect();
    if qris_text::is_outgoing(&raw) {
        return Ok(ok(json!({
            "success": false,
            "ignored": true,
            "error": "Notifikasi uang keluar diabaikan",
        })));
    }
    // JavaScript's `Math.round`.
    #[allow(clippy::cast_possible_truncation)]
    let mut amount = body
        .get("amount")
        .and_then(Value::as_f64)
        .map_or(0, |a| (a + 0.5).floor() as i64);
    if amount <= 0 {
        amount = qris_text::incoming_amount(&raw).unwrap_or(0);
    }
    if signed.key.is_empty() || amount <= 0 {
        return Ok(answer(
            StatusCode::BAD_REQUEST,
            json!({ "error": "device_key dan amount wajib diisi" }),
        ));
    }
    let unauthorized = |body: Value| answer(StatusCode::UNAUTHORIZED, body);
    let device = device(state).await?;
    if !device.knows(signed.key) {
        return Ok(unauthorized(json!({ "error": "Unauthorized" })));
    }
    let Some(secret) = device.secret.as_deref() else {
        return Ok(unauthorized(json!({
            "error": "Device secret belum dibuat. Buka Payment Gateway → QRIS Mandiri, buat device secret, lalu isi di aplikasi listener.",
        })));
    };
    if signed.signature.is_empty() {
        return Ok(unauthorized(json!({
            "error": "Notifikasi wajib ditandatangani. Isi Device Secret di aplikasi listener.",
            "reason": "signature_required",
        })));
    }
    let clock = rate_limit::now_ms();
    let checked = signed.verify(secret, amount, clock).and_then(|()| {
        claim_nonce(format!("{}:{}", signed.key, signed.nonce), clock)
            .then_some(())
            .ok_or("nonce_replay")
    });
    if let Err(reason) = checked {
        tracing::error!(reason, "QRIS notification signature rejected");
        return Ok(unauthorized(
            json!({ "error": "Invalid signature", "reason": reason }),
        ));
    }
    let source = body.get("source_app");
    settle_amount(state, amount, source, &json!(raw)).await
}

async fn settle_amount(
    state: &AppState,
    amount: i64,
    source: Option<&Value>,
    raw: &Value,
) -> Result<Response, Failure> {
    let now = now_ms();
    let candidates = sqlx::query(sqlx::AssertSqlSafe(format!(
        "{PENDING}uniqueAmount = ? AND status = 'pending' AND expiresAt > ? LIMIT 2"
    )))
    .bind(amount)
    .bind(now)
    .fetch_all(&state.pool)
    .await?
    .iter()
    .map(Pending::read)
    .collect::<Result<Vec<_>, _>>()?;

    let pending = match candidates.as_slice() {
        [pending] => pending,
        [] => {
            // Phones repeat notifications: the same money again is not a missing payment.
            let recent: Option<Option<String>> = sqlx::query_scalar(
                "SELECT invoiceId FROM qris_pending
                  WHERE uniqueAmount = ? AND status = 'paid' AND paidAt > ? LIMIT 1",
            )
            .bind(amount)
            .bind(now - Duration::minutes(30))
            .fetch_optional(&state.pool)
            .await?;
            if let Some(invoice) = recent {
                return Ok(already(invoice.as_deref()));
            }
            let kept = detail(&[("sourceApp", source), ("rawText", Some(raw))]);
            let why = "Tidak ada QRIS pending dengan nominal ini (mungkin kedaluwarsa)";
            note(state, "unmatched", amount, kept, Some(why)).await;
            return Ok(ok(json!({
                "success": false,
                "error": format!(
                    "Tidak ada tagihan QRIS yang menunggu Rp{} (mungkin kedaluwarsa). Dicatat di log webhook untuk dicek admin.",
                    thousands(amount)
                ),
            })));
        }
        several => {
            let ids = json!(several.iter().map(|p| &p.id).collect::<Vec<_>>());
            let kept = detail(&[
                ("sourceApp", source),
                ("rawText", Some(raw)),
                ("pendingIds", Some(&ids)),
            ]);
            let why = "Lebih dari satu QRIS pending dengan nominal sama";
            note(state, "ambiguous", amount, kept, Some(why)).await;
            return Ok(ok(json!({
                "success": false,
                "error": "Nominal cocok dengan lebih dari satu tagihan; dicatat untuk dicek admin.",
            })));
        }
    };

    let app = source.and_then(Value::as_str);
    let stored: String = app.unwrap_or("unknown").chars().take(100).collect();
    // Only one of two notifications at once wins.
    if !qris_manual::claim(state, &pending.id, &stored, now).await? {
        return Ok(already(pending.invoice_id.as_deref()));
    }
    let method = app.filter(|a| !a.is_empty()).unwrap_or("listener");
    let order = json!(pending.order_id);
    if let Err(failure) = qris_manual::settle(state, pending, method, now).await {
        tracing::error!(%failure, order = pending.order_id, "QRIS settlement failed");
        let kept = detail(&[("orderId", Some(&order)), ("sourceApp", source)]);
        note(
            state,
            "error",
            amount,
            kept,
            Some(&qris_manual::reason(&failure)),
        )
        .await;
        return Ok(answer(
            StatusCode::INTERNAL_SERVER_ERROR,
            json!({
                "success": false,
                "error": "Pembayaran diterima tapi gagal diproses; dicatat untuk dicek admin.",
            }),
        ));
    }
    let invoice = json!(pending.invoice_id);
    let kept = detail(&[
        ("orderId", Some(&order)),
        ("sourceApp", source),
        ("invoiceId", Some(&invoice)),
    ]);
    note(state, "settlement", amount, kept, None).await;
    Ok(ok(json!({
        "success": true,
        "message": "Pembayaran QRIS berhasil diverifikasi otomatis",
        "invoiceId": pending.invoice_id,
        "amount": pending.base,
        "paidAt": iso(Some(now)),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    const NOW_MS: u64 = 1_798_000_000_000;

    #[test]
    fn a_signature_is_checked_like_legacy() {
        let secret = "made-up-for-test";
        let mut mac = <Hmac<Sha256> as KeyInit>::new_from_slice(secret.as_bytes())
            .unwrap_or_else(|_| unreachable!());
        mac.update(b"kunci|150001|1798000000|nonce-123");
        let good: String = mac
            .finalize()
            .into_bytes()
            .iter()
            .map(|b| format!("{b:02X}"))
            .collect();
        let padded = format!(" {good} ");
        let signed = |signature, nonce, timestamp| Signed {
            key: "kunci",
            timestamp,
            nonce,
            signature,
        };
        let check = |s: Signed<'_>, amount| s.verify(secret, amount, NOW_MS);
        assert_eq!(
            check(signed(&padded, "nonce-123", 1_798_000_000.0), 150_001),
            Ok(())
        );
        assert_eq!(
            check(signed(&good, "nonce-123", 1_798_000_000.0), 150_002),
            Err("signature_mismatch")
        );
        assert_eq!(
            check(signed("abc", "nonce-123", 1_798_000_000.0), 1),
            Err("exception")
        );
        assert_eq!(
            check(signed("", "nonce-123", 1_798_000_000.0), 1),
            Err("missing_signature")
        );
        assert_eq!(
            check(signed(&good, "short", 1_798_000_000.0), 1),
            Err("invalid_nonce")
        );
        assert_eq!(
            check(signed(&good, "nonce-123", 0.0), 1),
            Err("invalid_timestamp")
        );
        assert_eq!(
            check(signed(&good, "nonce-123", 1_797_999_000.0), 1),
            Err("timestamp_out_of_window")
        );
    }

    #[test]
    fn a_nonce_is_used_once_until_it_ages_out() {
        assert!(claim_nonce("uji:sekali".to_owned(), 1_000));
        assert!(!claim_nonce("uji:sekali".to_owned(), 2_000));
        assert!(claim_nonce(
            "uji:sekali".to_owned(),
            2_000 + NONCE_TTL_MS + 1
        ));
    }
}

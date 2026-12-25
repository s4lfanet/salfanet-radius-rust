//! `POST /api/payment/create`: a payment page for a PPPoE bill or an e-voucher order, at a gateway or by hand. No
//! sign-in: the pay pages call it.
//!
//! Not in Rust yet: QRIS Mandiri (`qris_own`), refused here.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use chrono::{Duration, NaiveDateTime, SecondsFormat};
use salfanet_integrations::payment_gateway::{Buyer, Created, Keys, Kind, Order};
use serde_json::{Map, Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    rate_limit::{self, Preset},
};

/// `RateLimitPresets.strict`
const STRICT: Preset = Preset {
    max: 5,
    window_ms: 60_000,
};
const GATEWAYS: [&str; 8] = [
    "midtrans", "xendit", "duitku", "tripay", "manual", "cash", "transfer", "qris_own",
];
const UNAVAILABLE: &str = "Payment gateway not available";

enum Failure {
    Reply(Response),
    Database(sqlx::Error),
}

impl From<sqlx::Error> for Failure {
    fn from(error: sqlx::Error) -> Self {
        Self::Database(error)
    }
}

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refused(status: StatusCode, message: &str) -> Failure {
    Failure::Reply(reply(status, json!({ "error": message })))
}

fn bad(message: &str) -> Failure {
    refused(StatusCode::BAD_REQUEST, message)
}

pub async fn not_allowed() -> Response {
    reply(
        StatusCode::METHOD_NOT_ALLOWED,
        json!({ "error": "Method not allowed. Use POST to create payment." }),
    )
}

#[derive(Debug, Default, PartialEq, Eq)]
struct Asked {
    invoice: Option<String>,
    order_number: Option<String>,
    gateway: String,
    voucher: bool,
    method: Option<String>,
    token: Option<String>,
    amount: bool,
}

/// What JSON calls a value, as the legacy validator's messages do.
fn kind_of(value: Option<&Value>) -> &'static str {
    match value {
        None => "undefined",
        Some(Value::Null) => "null",
        Some(Value::Bool(_)) => "boolean",
        Some(Value::Number(_)) => "number",
        Some(Value::String(_)) => "string",
        Some(Value::Array(_)) => "array",
        Some(Value::Object(_)) => "object",
    }
}

/// An optional text of `min..=max` characters.
fn optional(
    body: &Map<String, Value>,
    name: &str,
    min: usize,
    max: usize,
    errors: &mut Map<String, Value>,
) -> Option<String> {
    let problem = match body.get(name) {
        None => return None,
        Some(Value::String(text)) => {
            // As JavaScript counts.
            let length = text.encode_utf16().count();
            if length < min {
                format!("Too small: expected string to have >={min} characters")
            } else if length > max {
                format!("Too big: expected string to have <={max} characters")
            } else {
                return Some(text.clone());
            }
        }
        other => format!(
            "Invalid input: expected string, received {}",
            kind_of(other)
        ),
    };
    errors.insert(name.to_owned(), json!([problem]));
    None
}

fn choice(options: &[&str]) -> String {
    let listed: Vec<String> = options.iter().map(|o| format!("\"{o}\"")).collect();
    format!("Invalid option: expected one of {}", listed.join("|"))
}

/// The legacy schema; `Err` holds its `fieldErrors`.
fn asked(body: &Value) -> Result<Asked, Value> {
    let Some(body) = body.as_object() else {
        return Err(json!({}));
    };
    let mut errors = Map::new();
    let invoice = optional(body, "invoiceId", 1, usize::MAX, &mut errors);
    let order_number = optional(body, "orderNumber", 0, 64, &mut errors);
    let mut amount = false;
    match body.get("amount") {
        None => {}
        Some(Value::Number(number)) => {
            let value = number.as_f64().unwrap_or(0.0);
            let mut problems = Vec::new();
            if value.fract() != 0.0 {
                problems.push("Invalid input: expected int, received number");
            }
            if value <= 0.0 {
                problems.push("Too small: expected number to be >0");
            }
            amount = problems.is_empty();
            if !amount {
                errors.insert("amount".to_owned(), json!(problems));
            }
        }
        other => {
            let problem = format!(
                "Invalid input: expected number, received {}",
                kind_of(other)
            );
            errors.insert("amount".to_owned(), json!([problem]));
        }
    }
    let gateway = body
        .get("gateway")
        .and_then(Value::as_str)
        .filter(|g| GATEWAYS.contains(g));
    if gateway.is_none() {
        errors.insert("gateway".to_owned(), json!([choice(&GATEWAYS)]));
    }
    let kind = body.get("type");
    if kind.is_some_and(|k| !matches!(k.as_str(), Some("invoice" | "voucher"))) {
        errors.insert("type".to_owned(), json!([choice(&["invoice", "voucher"])]));
    }
    let method = optional(body, "paymentMethod", 0, 64, &mut errors);
    let token = optional(body, "paymentToken", 0, 128, &mut errors);
    if !errors.is_empty() {
        return Err(Value::Object(errors));
    }
    let numbered = order_number.as_ref().is_some_and(|n| !n.is_empty()) && amount;
    if invoice.is_none() && !numbered {
        return Err(json!({}));
    }
    Ok(Asked {
        invoice,
        order_number,
        gateway: gateway.unwrap_or_default().to_owned(),
        voucher: kind.and_then(Value::as_str) == Some("voucher"),
        method: method.filter(|m| !m.is_empty()),
        token: token.filter(|t| !t.is_empty()),
        amount,
    })
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    raw: Bytes,
) -> Response {
    if state.limiter.limited(
        &headers,
        Some(peer.ip()),
        uri.path(),
        STRICT,
        rate_limit::now_ms(),
    ) {
        return reply(
            StatusCode::TOO_MANY_REQUESTS,
            json!({ "error": "Too many requests. Please try again later." }),
        );
    }
    let Ok(body) = serde_json::from_slice::<Value>(&raw) else {
        return reply(
            StatusCode::BAD_REQUEST,
            json!({ "error": "Invalid request body" }),
        );
    };
    let asked = match asked(&body) {
        Ok(asked) => asked,
        Err(details) => {
            return reply(
                StatusCode::BAD_REQUEST,
                json!({ "error": "Validation failed", "details": details }),
            );
        }
    };
    let made = if asked.voucher {
        for_voucher(&state, &asked).await
    } else {
        for_invoice(&state, &asked, &headers).await
    };
    match made {
        Ok(response) | Err(Failure::Reply(response)) => response,
        Err(Failure::Database(error)) => {
            tracing::error!(%error, "payment not created");
            reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": "Failed to create payment", "details": "Unknown error" }),
            )
        }
    }
}

/// One gateway's row, if it is switched on.
struct Config {
    id: String,
    kind: Kind,
    keys: Keys,
    /// Midtrans needs both its keys, Xendit its secret.
    missing: Option<&'static str>,
}

async fn config(pool: &MySqlPool, gateway: &str) -> Result<Config, Failure> {
    let row = sqlx::query(
        "SELECT id, isActive, midtransClientKey, midtransServerKey, midtransEnvironment, xenditApiKey,
                duitkuMerchantCode, duitkuApiKey, duitkuEnvironment, tripayMerchantCode, tripayApiKey,
                tripayPrivateKey, tripayEnvironment
           FROM payment_gateways WHERE provider = ?",
    )
    .bind(gateway)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Err(bad(UNAVAILABLE));
    };
    if !row.try_get::<bool, _>("isActive")? {
        return Err(bad(UNAVAILABLE));
    }
    let own = |column: &str| text(&row, column).unwrap_or_default();
    let (kind, keys, missing) = match gateway {
        "midtrans" => (
            Kind::Midtrans,
            Keys {
                production: own("midtransEnvironment") == "production",
                api_key: own("midtransServerKey"),
                ..Keys::default()
            },
            (own("midtransServerKey").is_empty() || own("midtransClientKey").is_empty())
                .then_some("Midtrans keys are not configured"),
        ),
        "xendit" => (
            Kind::Xendit,
            Keys {
                api_key: own("xenditApiKey"),
                ..Keys::default()
            },
            own("xenditApiKey")
                .is_empty()
                .then_some("Xendit API key is not configured"),
        ),
        "duitku" => (
            Kind::Duitku,
            Keys {
                production: own("duitkuEnvironment") != "sandbox",
                merchant_code: own("duitkuMerchantCode"),
                api_key: own("duitkuApiKey"),
                ..Keys::default()
            },
            None,
        ),
        _ => (
            Kind::Tripay,
            Keys {
                production: own("tripayEnvironment") != "sandbox",
                merchant_code: own("tripayMerchantCode"),
                api_key: own("tripayApiKey"),
                private_key: own("tripayPrivateKey"),
            },
            None,
        ),
    };
    Ok(Config {
        id: row.try_get("id")?,
        kind,
        keys,
        missing,
    })
}

/// Asks the gateway; a refusal is answered as the legacy route does.
async fn ask(
    state: &AppState,
    config: &Config,
    order: &Order<'_>,
    voucher: bool,
) -> Result<Created, Failure> {
    let now = now_ms();
    let expires = (now + Duration::days(1))
        .and_utc()
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    let made = match config.missing {
        Some(missing) => Err(missing.to_owned()),
        None => {
            state
                .gateways
                .create(
                    config.kind,
                    &config.keys,
                    order,
                    now.and_utc().timestamp(),
                    &expires,
                )
                .await
        }
    };
    made.map_err(|details| {
        tracing::warn!(order = order.order_id, details, "gateway made no payment");
        let (status, error) = match config.kind {
            // Duitku's refusals the customer can act on are passed on.
            Kind::Duitku
                if !voucher
                    && (details.contains("Minimum Payment")
                        || details.contains("not available")) =>
            {
                (StatusCode::BAD_REQUEST, details.clone())
            }
            Kind::Duitku if !voucher => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "Gagal membuat pembayaran Duitku".to_owned(),
            ),
            kind => (
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("Failed to create {kind:?} payment"),
            ),
        };
        Failure::Reply(reply(status, json!({ "error": error, "details": details })))
    })
}

async fn base_setting(pool: &MySqlPool) -> Result<Option<String>, sqlx::Error> {
    let row = sqlx::query("SELECT baseUrl FROM companies LIMIT 1")
        .fetch_optional(pool)
        .await?;
    Ok(row
        .and_then(|row| text(&row, "baseUrl"))
        .filter(|url| !url.is_empty()))
}

fn environment_base() -> String {
    std::env::var("NEXT_PUBLIC_APP_URL")
        .ok()
        .filter(|url| !url.is_empty())
        .unwrap_or_else(|| "http://localhost:3000".to_owned())
}

/// The company's address, else the one the request came to; `localhost` only when there is nothing else.
fn base_of(configured: Option<String>, headers: &HeaderMap) -> String {
    let named = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
    };
    let public = |url: &str| !url.contains("localhost");
    if let Some(url) = configured.as_deref().filter(|url| public(url)) {
        return url.to_owned();
    }
    let inferred = named("x-forwarded-host")
        .or_else(|| named("host"))
        .map(|host| format!("{}://{host}", named("x-forwarded-proto").unwrap_or("http")));
    inferred
        .filter(|url| public(url))
        .or(configured)
        .unwrap_or_else(environment_base)
}

/// Offline and gateway payments both leave a line here, which the admin's payment log lists.
async fn note(
    pool: &MySqlPool,
    gateway: &str,
    order: &str,
    transaction: Option<&str>,
    amount: i64,
    payload: Value,
    response: Value,
) {
    let stored = sqlx::query(
        "INSERT INTO webhook_logs (id, gateway, orderId, status, transactionId, amount, payload, response, success, createdAt)
         VALUES (?, ?, ?, 'pending', ?, ?, ?, ?, 1, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(gateway)
    .bind(order)
    .bind(transaction)
    .bind(amount)
    .bind(payload.to_string())
    .bind(response.to_string())
    .bind(now_ms())
    .execute(pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "payment log not written");
    }
}

/// The legacy `payments` row of a bill not yet paid. A bill has one; a second is left out.
async fn pending_payment(
    pool: &MySqlPool,
    invoice: &str,
    amount: i64,
    method: &str,
    gateway: Option<&str>,
) {
    let now = now_ms();
    let stored = sqlx::query(
        "INSERT INTO payments (id, invoiceId, amount, method, gatewayId, status, paidAt, createdAt)
         VALUES (?, ?, ?, ?, ?, 'pending', ?, ?) ON DUPLICATE KEY UPDATE id = id",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(invoice)
    .bind(amount)
    .bind(method)
    .bind(gateway)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "payment row not written");
    }
}

fn iso(at: NaiveDateTime) -> String {
    at.and_utc().to_rfc3339_opts(SecondsFormat::Millis, true)
}

fn answer(payment_id: Option<&str>, order: &str, made: &Created) -> Response {
    let mut body = Map::new();
    body.insert("success".to_owned(), json!(true));
    if let Some(id) = payment_id {
        body.insert("paymentId".to_owned(), json!(id));
    }
    body.insert("orderId".to_owned(), json!(order));
    body.insert("paymentUrl".to_owned(), json!(made.payment_url));
    body.insert("snapToken".to_owned(), json!(made.snap_token));
    if !made.qr_string.is_empty() {
        body.insert("qrString".to_owned(), json!(made.qr_string));
    }
    reply(StatusCode::OK, Value::Object(body))
}

const BILL: &str =
    "SELECT i.id, i.invoiceNumber, i.amount, CAST(i.status AS CHAR) AS status, i.paymentToken,
        i.customerName, i.customerPhone, u.name, u.phone, u.email
   FROM invoices i LEFT JOIN pppoe_users u ON u.id = i.userId WHERE i.id = ?";

async fn for_invoice(
    state: &AppState,
    asked: &Asked,
    headers: &HeaderMap,
) -> Result<Response, Failure> {
    let pool = &state.pool;
    let Some(invoice) = asked.invoice.as_deref() else {
        return Err(bad("Invoice ID and gateway are required"));
    };
    let Some(bill) = sqlx::query(BILL).bind(invoice).fetch_optional(pool).await? else {
        return Err(refused(StatusCode::NOT_FOUND, "Invoice not found"));
    };
    let own = |column: &str| text(&bill, column).filter(|v| !v.is_empty());
    if own("status").as_deref() == Some("PAID") {
        return Err(bad("Invoice already paid"));
    }
    let Some(token) = own("paymentToken") else {
        return Err(bad("Invoice payment token not found"));
    };
    // Checked only when sent, as before: older pages do not send it.
    if asked.token.as_ref().is_some_and(|sent| *sent != token) {
        return Err(refused(
            StatusCode::FORBIDDEN,
            "Invalid payment token — not authorized to pay this invoice",
        ));
    }
    let id: String = bill.try_get("id")?;
    let number: String = bill.try_get("invoiceNumber")?;
    let amount: i64 = bill.try_get("amount")?;
    let random = crate::invoice_generate::random::<4>()
        .map_err(|_| sqlx::Error::Protocol("no random".into()))?;
    let order = format!(
        "{number}-{}-{}",
        now_ms().and_utc().timestamp_millis(),
        random
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    );
    let gateway = asked.gateway.as_str();
    if gateway == "qris_own" {
        return Err(bad("QRIS Mandiri belum tersedia di backend Rust"));
    }
    if matches!(gateway, "manual" | "cash" | "transfer") {
        pending_payment(pool, &id, amount, gateway, None).await;
        note(
            pool,
            gateway,
            &order,
            None,
            amount,
            json!({ "type": "invoice", "invoiceId": id, "method": gateway, "createdAt": iso(now_ms()) }),
            json!({ "method": gateway, "note": "Offline payment — awaiting confirmation" }),
        )
        .await;
        let how = match gateway {
            "cash" => "Pembayaran tunai — konfirmasi ke admin",
            "transfer" => "Transfer manual — konfirmasi bukti transfer ke admin",
            _ => "Pembayaran manual — konfirmasi ke admin",
        };
        return Ok(reply(
            StatusCode::OK,
            json!({ "success": true, "orderId": order, "paymentUrl": "", "snapToken": "",
                    "gateway": gateway, "isOffline": true, "note": how }),
        ));
    }
    let config = config(pool, gateway).await?;
    let name = own("name")
        .or_else(|| own("customerName"))
        .unwrap_or_else(|| "Customer".to_owned());
    let phone = own("phone")
        .or_else(|| own("customerPhone"))
        .unwrap_or_else(|| "08123456789".to_owned());
    let email = own("email").unwrap_or_else(|| format!("invoice-{number}@example.com"));
    let base = base_of(base_setting(pool).await?, headers);
    let page = |status: &str| format!("{base}/payment/{status}?token={token}");
    let description = format!("Payment for Invoice {number}");
    let made = ask(
        state,
        &config,
        &Order {
            order_id: &order,
            amount,
            buyer: Buyer {
                name: &name,
                email: &email,
                phone: &phone,
            },
            description: &description,
            item_id: &id,
            item_name: &format!("Invoice {number}"),
            success_url: &page("success"),
            failed_url: &page("failed"),
            pending_url: &page("pending"),
            return_url: &format!("{base}/pay/{token}"),
            callback_url: &format!("{base}/api/payment/webhook"),
            method: asked.method.as_deref().unwrap_or(match config.kind {
                Kind::Duitku => "SP",
                _ => "QRIS",
            }),
        },
        false,
    )
    .await?;

    let attempt = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    let filled = |value: &str| Some(value.to_owned()).filter(|v| !v.is_empty());
    let mut tx = pool.begin().await?;
    // The bill has one payment in flight: the newest.
    sqlx::query(
        "UPDATE payment_attempts SET status = 'CANCELLED', updatedAt = ?
          WHERE invoiceId = ? AND status IN ('CREATED', 'PROCESSING', 'PENDING')",
    )
    .bind(now)
    .bind(&id)
    .execute(&mut *tx)
    .await?;
    sqlx::query(
        "INSERT INTO payment_attempts (id, invoiceId, orderId, gateway, amount, paymentToken, paymentUrl, snapToken,
                qrString, status, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'PENDING', ?, ?)",
    )
    .bind(&attempt)
    .bind(&id)
    .bind(&order)
    .bind(gateway)
    .bind(amount)
    .bind(&token)
    .bind(&made.payment_url)
    .bind(filled(&made.snap_token))
    .bind(filled(&made.qr_string))
    .bind(now)
    .bind(now)
    .execute(&mut *tx)
    .await?;
    tx.commit().await?;
    let method = format!(
        "{gateway}_{}",
        if gateway == "midtrans" {
            "snap"
        } else {
            "invoice"
        }
    );
    pending_payment(pool, &id, amount, &method, Some(&config.id)).await;
    note(
        pool,
        gateway,
        &order,
        filled(&made.transaction_id).as_deref(),
        amount,
        json!({ "type": "invoice", "invoiceId": id, "createdAt": iso(now_ms()) }),
        json!({ "paymentUrl": made.payment_url, "snapToken": filled(&made.snap_token) }),
    )
    .await;
    Ok(answer(Some(&attempt), &order, &made))
}

const ORDER: &str = "SELECT o.id, o.orderNumber, o.quantity, o.customerName, o.customerPhone, o.customerEmail,
        o.totalAmount, CAST(o.status AS CHAR) AS status, o.paymentToken, o.createdAt, p.name AS profile
   FROM voucher_orders o JOIN hotspot_profiles p ON p.id = o.profileId WHERE o.orderNumber = ? LIMIT 1";

async fn for_voucher(state: &AppState, asked: &Asked) -> Result<Response, Failure> {
    let pool = &state.pool;
    let Some(number) = asked
        .order_number
        .as_deref()
        .filter(|n| !n.is_empty() && asked.amount)
    else {
        return Err(bad(
            "Order number, amount and gateway are required for voucher orders",
        ));
    };
    let Some(row): Option<MySqlRow> = sqlx::query(ORDER).bind(number).fetch_optional(pool).await?
    else {
        return Err(refused(StatusCode::NOT_FOUND, "Voucher order not found"));
    };
    let own = |column: &str| text(&row, column).unwrap_or_default();
    let status = own("status");
    if status == "PAID" {
        return Err(bad("Order already paid"));
    }
    let lapsed = when(&row, "createdAt").is_none_or(|made| made + Duration::hours(24) < now_ms());
    if status != "PENDING" || lapsed {
        return Err(bad(
            "Pesanan ini sudah kedaluwarsa atau dibatalkan. Silakan buat pesanan baru.",
        ));
    }
    let gateway = asked.gateway.as_str();
    if gateway == "qris_own" {
        return Err(bad("QRIS Mandiri belum tersedia di backend Rust"));
    }
    let config = config(pool, gateway).await?;
    let number = own("orderNumber");
    let id = own("id");
    let amount: i64 = row.try_get("totalAmount")?;
    let quantity: i64 = row.try_get("quantity")?;
    let profile = own("profile");
    let email = Some(own("customerEmail"))
        .filter(|e| !e.is_empty())
        .unwrap_or_else(|| format!("order-{number}@example.com"));
    let order = format!("{number}-{}", now_ms().and_utc().timestamp_millis());
    let base = base_setting(pool).await?.unwrap_or_else(environment_base);
    let page = format!("{base}/evoucher/pay/{}", own("paymentToken"));
    let description = format!("Payment for Voucher Order {number}");
    let item = match config.kind {
        Kind::Midtrans => format!("Voucher {profile} ({quantity}x)"),
        _ => format!("Voucher {profile}"),
    };
    let made = ask(
        state,
        &config,
        &Order {
            order_id: &order,
            amount,
            buyer: Buyer {
                name: &own("customerName"),
                email: &email,
                phone: &own("customerPhone"),
            },
            description: &description,
            item_id: &id,
            item_name: &item,
            success_url: &format!("{page}?status=success"),
            failed_url: &format!("{page}?status=failed"),
            pending_url: &format!("{page}?status=pending"),
            return_url: &page,
            callback_url: &format!("{base}/api/payment/webhook"),
            method: match config.kind {
                Kind::Duitku => "SP",
                _ => "QRIS",
            },
        },
        true,
    )
    .await?;
    let snap = Some(made.snap_token.clone()).filter(|t| !t.is_empty());
    note(
        pool,
        gateway,
        &order,
        None,
        amount,
        json!({ "type": "voucher", "orderId": id, "orderNumber": number, "createdAt": iso(now_ms()) }),
        json!({ "paymentUrl": made.payment_url, "snapToken": snap }),
    )
    .await;
    Ok(answer(None, &order, &made))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn says_what_is_wrong_as_the_legacy_schema_does() {
        assert_eq!(
            asked(&json!({ "invoiceId": "", "gateway": "cash" })),
            Err(json!({ "invoiceId": ["Too small: expected string to have >=1 characters"] }))
        );
        assert_eq!(asked(&json!({ "gateway": "cash" })), Err(json!({})));
        assert_eq!(asked(&json!([1])), Err(json!({})));
    }
}

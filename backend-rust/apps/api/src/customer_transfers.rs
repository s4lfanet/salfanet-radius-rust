//! The customer portal's channel list and manual payments: `GET /api/customer/payment-methods` and
//! `GET`/`POST /api/customer/payments`, and `POST .../payments/{id}/proof` for the picture of a transfer.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Multipart, Path, RawQuery, State, multipart::MultipartRejection},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{Duration, NaiveDateTime};
use serde_json::{Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    body::{Body, truthy},
    collector::iso,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    customer_reads::{Page, Says, filled, known_customer},
    pppoe_update::leading,
    public_pay::image_type,
    push,
    query::Params,
    rate_limit,
};

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

fn refused(message: &str) -> Response {
    reply(StatusCode::BAD_REQUEST, json!({ "error": message }))
}

/// A number as JavaScript writes it: no `.0` on a whole one.
fn number(value: f64) -> Value {
    if value.fract() == 0.0 && value.abs() < 9e15 {
        #[allow(clippy::cast_possible_truncation)]
        let whole = value as i64;
        json!(whole)
    } else {
        json!(value)
    }
}

// ── Channels ──

/// Offered when Duitku does not list its own.
const DUITKU_DEFAULTS: [(&str, &str, i64); 7] = [
    ("BC", "BCA Virtual Account", 4000),
    ("M2", "Mandiri Virtual Account", 4000),
    ("I1", "BNI Virtual Account", 4000),
    ("B1", "CIMB Niaga Virtual Account", 4000),
    ("BT", "Permata Virtual Account", 4000),
    ("OV", "OVO", 0),
    ("SP", "ShopeePay", 0),
];

/// The named fields under the portal's names, absent ones left out.
fn channel(listed: &Value, code: &str, name: &str, fee: Value, icon: &str) -> Value {
    let mut channel = serde_json::Map::new();
    if let Some(code) = listed.get(code) {
        channel.insert("code".to_owned(), code.clone());
    }
    if let Some(name) = listed.get(name) {
        channel.insert("name".to_owned(), name.clone());
    }
    channel.insert("totalFee".to_owned(), fee);
    channel.insert(
        "iconUrl".to_owned(),
        listed.get(icon).cloned().unwrap_or(Value::Null),
    );
    Value::Object(channel)
}

/// Tripay's flat fee plus its share of the amount, rounded as `Math.round` does.
fn tripay_fee(listed: &Value, amount: i64) -> Value {
    let part = |name: &str| match listed.get(name) {
        Some(Value::Number(n)) => n.as_f64().unwrap_or(0.0),
        Some(Value::String(s)) => s.trim().parse().unwrap_or(0.0),
        _ => 0.0,
    };
    #[allow(clippy::cast_precision_loss)]
    let share = (amount as f64 * part("fee_percent") / 100.0 + 0.5).floor();
    number(part("fee_flat") + share)
}

pub async fn payment_methods(
    State(state): State<Arc<AppState>>,
    RawQuery(raw): RawQuery,
) -> Response {
    let params = Params::parse(raw.as_deref());
    let amount = params.number("amount").unwrap_or(0);
    let Some(gateway) = params.non_empty("gateway").filter(|_| amount >= 1) else {
        return refused("gateway and amount are required");
    };
    if gateway == "qris_own" {
        return reply(StatusCode::OK, json!({ "success": true, "methods": [] }));
    }
    match channels(&state, &gateway, amount).await {
        Ok(Ok(methods)) => reply(
            StatusCode::OK,
            json!({ "success": true, "methods": methods }),
        ),
        Ok(Err(message)) => refused(message),
        Err(details) => {
            tracing::error!(details, "payment channels not read");
            reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "error": "Failed to get payment methods" }),
            )
        }
    }
}

/// The inner `Err` is what the customer is told with a 400.
async fn channels(
    state: &AppState,
    gateway: &str,
    amount: i64,
) -> Result<Result<Vec<Value>, &'static str>, String> {
    let row = sqlx::query(
        "SELECT duitkuMerchantCode, duitkuApiKey, duitkuEnvironment, tripayMerchantCode, tripayApiKey,
                tripayPrivateKey, tripayEnvironment
           FROM payment_gateways WHERE provider = ? AND isActive = 1",
    )
    .bind(gateway)
    .fetch_optional(&state.pool)
    .await
    .map_err(|e| e.to_string())?;
    let Some(row) = row else {
        return Ok(Err("Payment gateway not available"));
    };
    let own = |column: &str| text(&row, column).unwrap_or_default();
    let elsewhere =
        |code: &str, name: &str| vec![json!({ "code": code, "name": name, "totalFee": 0 })];
    Ok(Ok(match gateway {
        "duitku" => {
            let (merchant, key) = (own("duitkuMerchantCode"), own("duitkuApiKey"));
            if merchant.is_empty() || key.is_empty() {
                return Ok(Err("Duitku not configured"));
            }
            // Duitku signs with Jakarta time, whatever the server's clock says.
            let jakarta = (now_ms() + Duration::hours(7))
                .format("%Y-%m-%d %H:%M:%S")
                .to_string();
            let listed = state
                .gateways
                .duitku_methods(
                    own("duitkuEnvironment") != "sandbox",
                    &merchant,
                    &key,
                    Some(amount),
                    &jakarta,
                )
                .await;
            match listed {
                Ok(listed) => listed
                    .iter()
                    .map(|m| {
                        let fee = m.get("totalFee").filter(|f| !f.is_null());
                        channel(
                            m,
                            "paymentMethod",
                            "paymentName",
                            fee.cloned().unwrap_or_else(|| json!(0)),
                            "paymentImage",
                        )
                    })
                    .collect(),
                Err(details) => {
                    tracing::warn!(details, "Duitku listed no channels");
                    DUITKU_DEFAULTS
                        .iter()
                        .map(|(code, name, fee)| json!({ "code": code, "name": name, "totalFee": fee }))
                        .collect()
                }
            }
        }
        "tripay" => {
            let (merchant, key) = (own("tripayMerchantCode"), own("tripayApiKey"));
            if merchant.is_empty() || key.is_empty() || own("tripayPrivateKey").is_empty() {
                return Ok(Err("Tripay not configured"));
            }
            let answer = state
                .gateways
                .tripay_channels(own("tripayEnvironment") != "sandbox", &key)
                .await?;
            answer
                .get("data")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter(|ch| ch.get("active").is_some_and(truthy))
                        .map(|ch| channel(ch, "code", "name", tripay_fee(ch, amount), "icon_url"))
                        .collect()
                })
                .unwrap_or_default()
        }
        "midtrans" => elsewhere("snap", "Midtrans (Pilih di halaman pembayaran)"),
        "xendit" => elsewhere("invoice", "Xendit (Pilih di halaman pembayaran)"),
        _ => elsewhere("default", "Pembayaran Online"),
    }))
}

// ── Manual payments ──

async fn signed(state: &AppState, headers: &HeaderMap) -> Result<MySqlRow, Response> {
    // This route says `message` where the other portal routes say `error`.
    known_customer(state, headers)
        .await
        .map_err(|_| Says::Message.refuse(StatusCode::UNAUTHORIZED, "Unauthorized"))
}

const LISTED: &str = " FROM invoices i WHERE i.userId = ";
const SHOWN: &str =
    " AND (i.status = 'PAID' OR EXISTS (SELECT 1 FROM manual_payments m WHERE m.invoiceId = i.id))";

/// `GET /api/customer/payments?page=&limit=`: paid bills, and bills with a transfer claimed.
pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Response {
    let customer = match signed(&state, &headers).await {
        Ok(customer) => customer,
        Err(response) => return response,
    };
    let params = Params::parse(raw.as_deref());
    let Some(page) = Page::read(&params, 10) else {
        return Says::Message.failed();
    };
    match listed(&state.pool, &customer, &page).await {
        Ok(body) => reply(StatusCode::OK, body),
        Err(error) => Says::Message.sql()(error),
    }
}

async fn listed(pool: &MySqlPool, customer: &MySqlRow, page: &Page) -> Result<Value, sqlx::Error> {
    let user = text(customer, "id").unwrap_or_default();
    let mut query = QueryBuilder::<MySql>::new(
        "SELECT i.id, i.invoiceNumber, i.amount, CAST(i.status AS CHAR) AS status, i.dueDate, i.paidAt, i.createdAt,
                CAST(i.invoiceType AS CHAR) AS invoice_type",
    );
    query.push(LISTED).push_bind(&user).push(SHOWN);
    page.push(&mut query, "i.createdAt");
    let mut rows = query.build().fetch_all(pool).await?;
    page.arrange(&mut rows);
    let mut count = QueryBuilder::<MySql>::new("SELECT COUNT(*)");
    count.push(LISTED).push_bind(&user).push(SHOWN);
    let total: i64 = count.build_query_scalar().fetch_one(pool).await?;

    let package = filled(customer, "profile_name");
    let mut payments = Vec::with_capacity(rows.len());
    for row in &rows {
        let id: String = row.try_get("id")?;
        let gateway = sqlx::query(
            "SELECT method FROM payments WHERE invoiceId = ? ORDER BY paidAt DESC LIMIT 1",
        )
        .bind(&id)
        .fetch_optional(pool)
        .await?;
        let manual = sqlx::query(
            "SELECT id, bankName, accountNumber, accountName, CAST(status AS CHAR) AS status, notes, receiptImage,
                    createdAt, approvedAt, rejectionReason
               FROM manual_payments WHERE invoiceId = ? ORDER BY createdAt DESC LIMIT 1",
        )
        .bind(&id)
        .fetch_optional(pool)
        .await?;
        payments.push(entry(row, gateway.as_ref(), manual.as_ref(), &package)?);
    }
    Ok(json!({
        "success": true,
        "data": { "payments": payments, "pagination": page.json(total) },
    }))
}

/// `Bank_va` as the portal shows it: a capital first, spaces for underscores.
fn label(method: &str) -> String {
    let mut letters = method.chars();
    letters.next().map_or_else(String::new, |first| {
        first.to_uppercase().collect::<String>() + &letters.as_str().replace('_', " ")
    })
}

fn entry(
    row: &MySqlRow,
    gateway: Option<&MySqlRow>,
    manual: Option<&MySqlRow>,
    package: &Option<String>,
) -> Result<Value, sqlx::Error> {
    let id: String = row.try_get("id")?;
    let invoice_status = text(row, "status").unwrap_or_default();
    let paid = invoice_status == "PAID";
    let of = |name: &str| manual.and_then(|m| filled(m, name));
    let manual_status = of("status");
    let bank = of("bankName");
    let approved = manual_status.as_deref() == Some("APPROVED");

    let by_gateway = gateway.filter(|_| paid);
    let (source, method) = if let Some(gateway) = by_gateway {
        let method =
            filled(gateway, "method").map_or_else(|| "Payment Gateway".to_owned(), |m| label(&m));
        ("gateway", method)
    } else if manual.is_some() {
        (
            "manual",
            bank.clone().unwrap_or_else(|| "Transfer Bank".to_owned()),
        )
    } else if paid {
        ("admin", "Dikonfirmasi Admin".to_owned())
    } else {
        ("unknown", "Transfer Bank".to_owned())
    };
    let status = if paid && matches!(source, "gateway" | "admin") {
        "paid".to_owned()
    } else if paid && approved {
        "approved".to_owned()
    } else {
        manual_status
            .as_deref()
            .map_or_else(|| "pending".to_owned(), str::to_lowercase)
    };
    let decided: Option<NaiveDateTime> = manual.and_then(|m| when(m, "approvedAt"));
    let claimed = manual.and_then(|m| when(m, "createdAt"));
    let settled_at = when(row, "paidAt");

    Ok(json!({
        "id": of("id").unwrap_or_else(|| id.clone()),
        "invoiceId": id,
        "invoiceNumber": row.try_get::<String, _>("invoiceNumber")?,
        "amount": row.try_get::<i64, _>("amount")?,
        "method": method,
        "paymentSource": source,
        "bankName": if source == "manual" { bank } else { None },
        "accountNumber": of("accountNumber"),
        "accountName": of("accountName"),
        "status": status,
        "invoiceStatus": invoice_status,
        "invoicePaidAt": iso(settled_at),
        "invoiceDueDate": iso(when(row, "dueDate")),
        "invoiceType": filled(row, "invoice_type"),
        "packageName": package,
        "notes": of("notes"),
        "proofUrl": of("receiptImage"),
        "createdAt": iso(claimed.or_else(|| when(row, "createdAt"))),
        "confirmedAt": iso(decided.or(settled_at)),
        "rejectedAt": iso(decided.filter(|_| manual_status.as_deref() == Some("REJECTED"))),
        "rejectionReason": of("rejectionReason"),
    }))
}

/// `POST /api/customer/payments`: `{ invoiceId, amount, method, accountName, accountNumber?, notes? }`, a transfer
/// for the admin to check. The bill's own amount is what an approval books, not the one sent here.
pub async fn claim(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Response {
    let customer = match signed(&state, &headers).await {
        Ok(customer) => customer,
        Err(response) => return response,
    };
    let Some(body) = Body::parse(&bytes) else {
        return Says::Message.failed();
    };
    let sent = |name: &str| body.get(name).filter(|v| truthy(v));
    let (Some(invoice), Some(amount), Some(method)) =
        (sent("invoiceId"), sent("amount"), sent("method"))
    else {
        return Says::Message.refuse(
            StatusCode::BAD_REQUEST,
            "Invoice ID, amount, dan metode pembayaran harus diisi",
        );
    };
    let Some(holder) = sent("accountName") else {
        return Says::Message.refuse(StatusCode::BAD_REQUEST, "Nama lengkap pengirim harus diisi");
    };
    // What the legacy database layer refuses.
    let optional = |name: &str| sent(name).map(|v| v.as_str().ok_or(())).transpose();
    let amount = match amount {
        Value::Number(n) => n.as_f64(),
        Value::String(s) => leading(s, true),
        _ => None,
    }
    .filter(|n| n.abs() < 1e8);
    let (Some(invoice), Some(amount), Some(method), Some(holder), Ok(account), Ok(notes)) = (
        invoice.as_str(),
        amount,
        method.as_str(),
        holder.as_str(),
        optional("accountNumber"),
        optional("notes"),
    ) else {
        return Says::Message.failed();
    };
    let claimed = Claimed {
        invoice,
        amount,
        method,
        holder,
        account,
        notes,
    };
    match store(&state, &customer, &claimed).await {
        Ok(Some(body)) => reply(StatusCode::OK, body),
        Ok(None) => Says::Message.refuse(StatusCode::NOT_FOUND, "Invoice tidak ditemukan"),
        Err(error) => Says::Message.sql()(error),
    }
}

struct Claimed<'a> {
    invoice: &'a str,
    amount: f64,
    method: &'a str,
    holder: &'a str,
    account: Option<&'a str>,
    notes: Option<&'a str>,
}

async fn store(
    state: &AppState,
    customer: &MySqlRow,
    claimed: &Claimed<'_>,
) -> Result<Option<Value>, sqlx::Error> {
    let user = text(customer, "id").unwrap_or_default();
    let number: Option<String> =
        sqlx::query_scalar("SELECT invoiceNumber FROM invoices WHERE id = ? AND userId = ?")
            .bind(claimed.invoice)
            .bind(&user)
            .fetch_optional(&state.pool)
            .await?;
    let Some(number) = number else {
        return Ok(None);
    };
    let id = uuid::Uuid::new_v4().to_string();
    let now = now_ms();
    sqlx::query(
        "INSERT INTO manual_payments (id, userId, invoiceId, amount, paymentDate, bankName, accountNumber, accountName,
            notes, status, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, 'PENDING', ?, ?)",
    )
    .bind(&id)
    .bind(&user)
    .bind(claimed.invoice)
    .bind(format!("{:.2}", claimed.amount))
    .bind(now)
    .bind(claimed.method)
    .bind(claimed.account)
    .bind(claimed.holder)
    .bind(claimed.notes)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;
    let stored: String =
        sqlx::query_scalar("SELECT CAST(amount AS CHAR) FROM manual_payments WHERE id = ?")
            .bind(&id)
            .fetch_one(&state.pool)
            .await?;
    let name = filled(customer, "name")
        .or_else(|| text(customer, "username"))
        .unwrap_or_default();
    push::notify_admins(
        state,
        "manual_payment_submitted",
        "Pembayaran Manual Baru",
        format!("{name} membuat pembayaran manual untuk invoice {number}").trim(),
        "/admin/manual-payments",
    )
    .await;
    Ok(Some(json!({
        "success": true,
        "message": "Pembayaran berhasil dibuat. Menunggu konfirmasi admin.",
        "data": {
            "id": id,
            "invoiceId": claimed.invoice,
            "invoiceNumber": number,
            "amount": number_of(&stored),
            "method": claimed.method,
            "status": "pending",
            "notes": claimed.notes,
            "createdAt": iso(Some(now)),
        },
    })))
}

fn number_of(stored: &str) -> Value {
    stored.parse().map_or(Value::Null, number)
}

// ── The picture ──

const MAX_PROOF: usize = 5 * 1024 * 1024;
const TYPES: [&str; 4] = ["image/jpeg", "image/jpg", "image/png", "image/webp"];
const NOT_AN_IMAGE: &str = "File harus berupa gambar (JPG, PNG, WEBP)";
const TOO_LARGE: &str = "Ukuran file maksimal 5MB";

/// `POST /api/customer/payments/{id}/proof`, a form with `file`. The claim goes back to the admin to check.
///
/// Stricter than legacy on purpose: the bytes must be an image and name the extension (legacy takes it from the
/// sender's file name), and an approved claim is left alone (legacy sets it back to pending).
pub async fn proof(
    State(state): State<Arc<AppState>>,
    Path(payment): Path<String>,
    headers: HeaderMap,
    form: Result<Multipart, MultipartRejection>,
) -> Response {
    let customer = match may_send(&state, &headers, &payment).await {
        Ok(customer) => customer,
        Err(response) => {
            // Read what is still coming, or the sender may lose the answer with the connection.
            drain(form).await;
            return response;
        }
    };
    let (bytes, kind) = match picture(form).await {
        Ok(picture) => picture,
        Err(response) => return response,
    };
    // The id is one the database has for this customer, so it is safe in a file name.
    let filename = format!("payment-proof-{payment}-{}.{kind}", rate_limit::now_ms());
    let directory = state.upload_dir.join("payments");
    let written = async {
        tokio::fs::create_dir_all(&directory).await?;
        tokio::fs::write(directory.join(&filename), &bytes).await
    };
    if let Err(error) = written.await {
        tracing::error!(%error, "payment proof not stored");
        return Says::Message.failed();
    }
    let url = format!("/uploads/payments/{filename}");
    let updated = sqlx::query(
        "UPDATE manual_payments SET receiptImage = ?, status = 'PENDING', updatedAt = ?
          WHERE id = ? AND status <> 'APPROVED'",
    )
    .bind(&url)
    .bind(now_ms())
    .bind(&payment)
    .execute(&state.pool)
    .await;
    if let Err(error) = updated {
        return Says::Message.sql()(error);
    }
    let name = filled(&customer, "name")
        .or_else(|| text(&customer, "username"))
        .unwrap_or_default();
    push::notify_admins(
        &state,
        "manual_payment_submitted",
        "Bukti Pembayaran Baru",
        &format!("{name} mengunggah bukti pembayaran"),
        "/admin/manual-payments",
    )
    .await;
    reply(
        StatusCode::OK,
        json!({
            "success": true,
            "message": "Bukti pembayaran berhasil diupload. Menunggu konfirmasi admin.",
            "data": { "id": payment, "proofUrl": url, "status": "pending" },
        }),
    )
}

/// The customer, if this claim is theirs and still open to a picture.
async fn may_send(
    state: &AppState,
    headers: &HeaderMap,
    payment: &str,
) -> Result<MySqlRow, Response> {
    let customer = signed(state, headers).await?;
    let status: Option<String> = sqlx::query_scalar(
        "SELECT CAST(status AS CHAR) FROM manual_payments WHERE id = ? AND userId = ?",
    )
    .bind(payment)
    .bind(text(&customer, "id").unwrap_or_default())
    .fetch_optional(&state.pool)
    .await
    .map_err(Says::Message.sql())?;
    match status.as_deref() {
        Some("APPROVED") => {
            Err(Says::Message.refuse(StatusCode::BAD_REQUEST, "Pembayaran ini sudah disetujui"))
        }
        Some(_) => Ok(customer),
        None => Err(Says::Message.refuse(StatusCode::NOT_FOUND, "Payment tidak ditemukan")),
    }
}

/// Reads a refused form to its end; the route's size and time limits bound it.
async fn drain(form: Result<Multipart, MultipartRejection>) {
    let Ok(mut form) = form else { return };
    while let Ok(Some(mut field)) = form.next_field().await {
        while let Ok(Some(_)) = field.chunk().await {}
    }
}

/// The `file` field's bytes and the extension they call for.
async fn picture(
    form: Result<Multipart, MultipartRejection>,
) -> Result<(Bytes, &'static str), Response> {
    let refused = |message: &str| Says::Message.refuse(StatusCode::BAD_REQUEST, message);
    let unreadable = |status: StatusCode| {
        if status == StatusCode::PAYLOAD_TOO_LARGE {
            refused(TOO_LARGE)
        } else {
            Says::Message.failed()
        }
    };
    let mut form = form.map_err(|_| Says::Message.failed())?;
    while let Some(field) = form
        .next_field()
        .await
        .map_err(|e| unreadable(e.status()))?
    {
        if field.name() != Some("file") {
            continue;
        }
        let declared = field.content_type().is_some_and(|t| TYPES.contains(&t));
        let bytes = field.bytes().await.map_err(|e| unreadable(e.status()))?;
        let Some(kind) = image_type(&bytes).filter(|_| declared) else {
            return Err(refused(NOT_AN_IMAGE));
        };
        if bytes.len() > MAX_PROOF {
            return Err(refused(TOO_LARGE));
        }
        return Ok((bytes, kind));
    }
    Err(refused("File tidak ditemukan"))
}

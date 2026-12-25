//! What a signed-in customer reads about their own account: profile, plan, bills, payments, usage, referral rewards
//! and app notices, and the two small switches beside them (auto-renewal, the read mark that stores nothing).
//! Every query is limited to the customer the token belongs to.

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Datelike, Duration, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use salfanet_platform::time::now_utc_ms;
use serde_json::{Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    body::{Body, truthy},
    collector::iso,
    collector_pay::{text, when},
    customer_auth::session_customer,
    query::Params,
};

/// Where the legacy routes show the engine's own error text.
const INTERNAL: &str = "Internal server error";

pub(crate) type Reply = Result<Response, Response>;

fn reply(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

pub(crate) fn ok(body: Value) -> Reply {
    Ok(reply(StatusCode::OK, body))
}

/// The routes fall in two families: one says `error`, the other `message`.
#[derive(Clone, Copy)]
pub(crate) enum Says {
    Error,
    Message,
}

impl Says {
    pub(crate) fn refuse(self, status: StatusCode, text: &str) -> Response {
        let key = match self {
            Self::Error => "error",
            Self::Message => "message",
        };
        reply(status, json!({ "success": false, key: text }))
    }

    pub(crate) fn failed(self) -> Response {
        match self {
            Self::Error => self.refuse(StatusCode::INTERNAL_SERVER_ERROR, INTERNAL),
            Self::Message => reply(
                StatusCode::INTERNAL_SERVER_ERROR,
                json!({ "success": false, "message": "Terjadi kesalahan", "error": INTERNAL }),
            ),
        }
    }

    pub(crate) fn sql(self) -> impl Fn(sqlx::Error) -> Response {
        move |error| {
            tracing::error!(%error, "customer query failed");
            self.failed()
        }
    }

    /// The customer id of the token.
    pub(crate) async fn signed_in(
        self,
        state: &AppState,
        headers: &HeaderMap,
    ) -> Result<String, Response> {
        session_customer(&state.pool, headers)
            .await
            .map_err(self.sql())?
            .map_err(|text| self.refuse(StatusCode::UNAUTHORIZED, text))
    }
}

/// `verifyCustomerToken`: any failure, a deleted customer included, is a plain "Unauthorized".
pub(crate) async fn known_customer(
    state: &AppState,
    headers: &HeaderMap,
) -> Result<MySqlRow, Response> {
    let refused = || Says::Error.refuse(StatusCode::UNAUTHORIZED, "Unauthorized");
    let Ok(Ok(id)) = session_customer(&state.pool, headers).await else {
        return Err(refused());
    };
    match account(&state.pool, &id).await {
        Ok(Some(row)) => Ok(row),
        Ok(None) => Err(refused()),
        Err(error) => {
            tracing::error!(%error, "customer token check failed");
            Err(refused())
        }
    }
}

async fn account(pool: &MySqlPool, id: &str) -> Result<Option<MySqlRow>, sqlx::Error> {
    sqlx::query(
        "SELECT u.id, u.username, u.customer_id, u.name, u.phone, u.email, u.status, u.expiredAt, u.balance,
                p.id AS profile_id, p.name AS profile_name, p.downloadSpeed, p.uploadSpeed, p.price, p.ppnActive,
                p.ppnRate, p.description
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId WHERE u.id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
}

pub(crate) fn int(row: &MySqlRow, name: &str) -> i64 {
    row.try_get::<Option<i32>, _>(name)
        .ok()
        .flatten()
        .map_or(0, i64::from)
}

pub(crate) fn filled(row: &MySqlRow, name: &str) -> Option<String> {
    text(row, name).filter(|v| !v.is_empty())
}

/// `page` and `limit` as the legacy routes use them. `None` where Prisma refuses the numbers.
#[derive(Debug, PartialEq)]
pub(crate) struct Page {
    page: i64,
    limit: i64,
    skip: i64,
}

impl Page {
    pub(crate) fn read(params: &Params, default_limit: i64) -> Option<Self> {
        let number = |name: &str, default| match params.get(name) {
            None | Some("") => Some(default),
            Some(_) => params.number(name),
        };
        let page = number("page", 1)?;
        let limit = number("limit", default_limit)?;
        let skip = page.checked_sub(1)?.checked_mul(limit)?;
        (skip >= 0).then_some(Self { page, limit, skip })
    }

    /// Ends a query that has no ORDER BY yet. A negative `take` means the last rows, so the order is turned round
    /// here and the rows are turned back by [`Page::arrange`].
    pub(crate) fn push(&self, query: &mut QueryBuilder<MySql>, column: &'static str) {
        query
            .push(" ORDER BY ")
            .push(column)
            .push(if self.limit < 0 { " ASC" } else { " DESC" })
            .push(" LIMIT ")
            .push_bind(self.limit.unsigned_abs())
            .push(" OFFSET ")
            .push_bind(self.skip);
    }

    pub(crate) fn arrange(&self, rows: &mut [MySqlRow]) {
        if self.limit < 0 {
            rows.reverse();
        }
    }

    pub(crate) fn json(&self, total: i64) -> Value {
        // `Math.ceil(total / 0)` is Infinity or NaN, which JSON writes as null.
        let pages = (self.limit != 0).then(|| -((-total).div_euclid(self.limit)));
        let pages = if self.limit < 0 {
            // div_euclid rounds away from zero for a negative divisor; Math.ceil goes toward zero.
            Some(total / self.limit)
        } else {
            pages
        };
        json!({ "page": self.page, "limit": self.limit, "total": total, "totalPages": pages })
    }
}

/// `GET /api/customer/profile`
pub async fn profile(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    let says = Says::Message;
    let id = says.signed_in(&state, &headers).await?;
    let Some(row) = account(&state.pool, &id).await.map_err(says.sql())? else {
        return Err(says.refuse(StatusCode::NOT_FOUND, "User not found"));
    };
    let username = text(&row, "username").unwrap_or_default();
    ok(json!({
        "success": true,
        "user": {
            "id": id,
            "customerId": text(&row, "customer_id").unwrap_or_default(),
            "username": username,
            "name": filled(&row, "name").unwrap_or_else(|| username.clone()),
            "email": text(&row, "email").unwrap_or_default(),
            "phone": text(&row, "phone").unwrap_or_default(),
            "status": text(&row, "status"),
            "profileName": filled(&row, "profile_name").unwrap_or_else(|| "Unknown".to_owned()),
            "profileId": text(&row, "profile_id").unwrap_or_default(),
            "price": int(&row, "price"),
            "downloadSpeed": int(&row, "downloadSpeed"),
            "uploadSpeed": int(&row, "uploadSpeed"),
            "expiredAt": iso(when(&row, "expiredAt")),
            "balance": int(&row, "balance"),
        },
    }))
}

/// `PATCH /api/customer/profile`: customers may not edit their own data; answered before any check.
pub async fn update_profile() -> Response {
    Says::Message.refuse(
        StatusCode::FORBIDDEN,
        "Perubahan data profil hanya dapat dilakukan oleh admin. Silakan hubungi admin.",
    )
}

/// `Math.round(price + price * rate / 100)` for whole numbers: halves go up.
fn with_tax(price: i64, rate: i64) -> i64 {
    price + (price * rate + 50).div_euclid(100)
}

/// `GET /api/customer/packages`: only the customer's own plan.
pub async fn packages(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    let row = known_customer(&state, &headers).await?;
    let packages = match text(&row, "profile_id") {
        None => json!([]),
        Some(id) => {
            let price = int(&row, "price");
            let taxed = row.try_get::<bool, _>("ppnActive").unwrap_or(false);
            let rate = if taxed { int(&row, "ppnRate") } else { 0 };
            json!([{
                "id": id,
                "name": text(&row, "profile_name"),
                "downloadSpeed": int(&row, "downloadSpeed"),
                "uploadSpeed": int(&row, "uploadSpeed"),
                "price": price,
                "displayPrice": if rate > 0 { with_tax(price, rate) } else { price },
                "ppnRate": rate,
                "description": text(&row, "description"),
            }])
        }
    };
    ok(json!({ "success": true, "packages": packages }))
}

/// The newest manual payment and the payment of each invoice, by invoice id.
async fn settlements(
    pool: &MySqlPool,
    invoices: &[MySqlRow],
) -> Result<(HashMap<String, MySqlRow>, HashMap<String, MySqlRow>), sqlx::Error> {
    if invoices.is_empty() {
        return Ok((HashMap::new(), HashMap::new()));
    }
    let load = async |select: &'static str, order: &'static str| {
        let mut query = QueryBuilder::<MySql>::new(select);
        let mut ids = query.separated(", ");
        for invoice in invoices {
            ids.push_bind(text(invoice, "id").unwrap_or_default());
        }
        query.push(order);
        let mut first = HashMap::new();
        for row in query.build().fetch_all(pool).await? {
            if let Some(id) = text(&row, "invoiceId") {
                first.entry(id).or_insert(row);
            }
        }
        Ok::<_, sqlx::Error>(first)
    };
    let payments = load(
        "SELECT id, invoiceId, amount, method, status, paidAt FROM payments WHERE invoiceId IN (",
        ") ORDER BY paidAt DESC",
    )
    .await?;
    let manual = load(
        "SELECT id, invoiceId, bankName, accountName, CAST(status AS CHAR) AS status, rejectionReason
           FROM manual_payments WHERE invoiceId IN (",
        ") ORDER BY createdAt DESC",
    )
    .await?;
    Ok((payments, manual))
}

/// `GET /api/customer/invoices?page=&limit=&status=`
pub async fn invoices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Reply {
    let says = Says::Error;
    let id = says.signed_in(&state, &headers).await?;
    let params = Params::parse(raw.as_deref());
    let page = Page::read(&params, 10).ok_or_else(|| says.failed())?;
    let status = match params.non_empty("status").map(|s| s.to_uppercase()) {
        None => "",
        Some(s) => match s.as_str() {
            "PENDING" | "UNPAID" => " AND i.status IN ('PENDING', 'OVERDUE')",
            "PAID" => " AND i.status = 'PAID'",
            "OVERDUE" => " AND i.status = 'OVERDUE'",
            "CANCELLED" => " AND i.status = 'CANCELLED'",
            // Not a value of the column: Prisma refuses the query.
            _ => return Err(says.failed()),
        },
    };

    let mut query = QueryBuilder::<MySql>::new(
        "SELECT i.id, i.invoiceNumber, i.amount, CAST(i.status AS CHAR) AS status, i.dueDate, i.paidAt, i.paymentToken,
                i.paymentLink, i.createdAt, CAST(i.invoiceType AS CHAR) AS invoice_type, p.name AS profile_name
           FROM invoices i
           LEFT JOIN pppoe_users u ON u.id = i.userId
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE i.userId = ",
    );
    query.push_bind(&id).push(status);
    page.push(&mut query, "i.dueDate");
    let mut rows = query
        .build()
        .fetch_all(&state.pool)
        .await
        .map_err(says.sql())?;
    page.arrange(&mut rows);
    let mut count = QueryBuilder::<MySql>::new("SELECT COUNT(*) FROM invoices i WHERE i.userId = ");
    count.push_bind(&id).push(status);
    let total: i64 = count
        .build_query_scalar()
        .fetch_one(&state.pool)
        .await
        .map_err(says.sql())?;
    let (payments, manual) = settlements(&state.pool, &rows).await.map_err(says.sql())?;

    let list: Vec<Value> = rows
        .iter()
        .map(|row| {
            let id = text(row, "id").unwrap_or_default();
            let (payment, manual) = (payments.get(&id), manual.get(&id));
            let status = text(row, "status").unwrap_or_default();
            let manual_status = manual.and_then(|m| text(m, "status"));
            let source = if payment.is_some() && status == "PAID" {
                Some("gateway")
            } else if manual_status.as_deref() == Some("APPROVED") {
                Some("manual")
            } else if status == "PAID" && payment.is_none() && manual.is_none() {
                Some("admin")
            } else {
                None
            };
            json!({
                "id": id,
                "invoiceNumber": text(row, "invoiceNumber"),
                "amount": int(row, "amount"),
                "status": status,
                "dueDate": iso(when(row, "dueDate")),
                "paidAt": iso(when(row, "paidAt")),
                "paymentToken": text(row, "paymentToken"),
                "paymentLink": text(row, "paymentLink"),
                "createdAt": iso(when(row, "createdAt")),
                "invoiceType": filled(row, "invoice_type").unwrap_or_else(|| "MONTHLY".to_owned()),
                "profileName": filled(row, "profile_name"),
                "paymentSource": source,
                "manualPaymentStatus": manual_status.map(|s| s.to_lowercase()),
                "manualPaymentBank": manual.and_then(|m| filled(m, "bankName")),
                "payments": payment.map(|p| json!({
                    "id": text(p, "id"),
                    "amount": int(p, "amount"),
                    "method": text(p, "method"),
                    "status": text(p, "status"),
                    "paidAt": iso(when(p, "paidAt")),
                })).into_iter().collect::<Vec<_>>(),
            })
        })
        .collect();
    ok(json!({ "success": true, "data": { "invoices": list, "pagination": page.json(total) } }))
}

/// The description of a plan change kept in `additionalFees`, when the invoice is one.
fn package_change(fees: Option<String>) -> Option<Value> {
    let fees: Value = serde_json::from_str(&fees?).ok()?;
    let item = &fees["items"][0];
    let metadata = &item["metadata"];
    if metadata["type"] != "package_change" {
        return None;
    }
    if truthy(&item["description"]) {
        return Some(item["description"].clone());
    }
    let name = match &metadata["newPackageName"] {
        Value::String(s) => s.clone(),
        other if truthy(other) => other.to_string(),
        _ => String::new(),
    };
    Some(json!(format!("Ganti Paket ke {name}")))
}

/// `GET /api/customer/payment-history`: every invoice, newest first.
pub async fn payment_history(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    let says = Says::Error;
    let user = known_customer(&state, &headers).await?;
    let rows = sqlx::query(
        "SELECT id, invoiceNumber, amount, CAST(status AS CHAR) AS status, dueDate, paidAt, paymentToken, paymentLink,
                createdAt, CAST(invoiceType AS CHAR) AS invoice_type, CAST(additionalFees AS CHAR) AS fees
           FROM invoices WHERE userId = ? ORDER BY createdAt DESC",
    )
    .bind(text(&user, "id"))
    .fetch_all(&state.pool)
    .await
    .map_err(says.sql())?;
    let (payments, manual) = settlements(&state.pool, &rows).await.map_err(says.sql())?;

    let list: Vec<Value> = rows
        .iter()
        .map(|row| {
            let id = text(row, "id").unwrap_or_default();
            let (payment, manual) = (payments.get(&id), manual.get(&id));
            let status = text(row, "status").unwrap_or_default();
            let paid = status == "PAID";
            let manual_status = manual.and_then(|m| text(m, "status"));
            let source = if payment.is_some() && paid {
                Some("gateway")
            } else if manual_status.as_deref() == Some("APPROVED") || (manual.is_some() && paid) {
                Some("manual")
            } else if paid {
                Some("admin")
            } else {
                None
            };
            let change = package_change(text(row, "fees"));
            let of_manual = |name: &str| manual.and_then(|m| filled(m, name));
            json!({
                "id": id,
                "invoiceNumber": text(row, "invoiceNumber"),
                "amount": int(row, "amount"),
                "status": status,
                "dueDate": iso(when(row, "dueDate")),
                "paidAt": iso(when(row, "paidAt")),
                "paymentToken": text(row, "paymentToken"),
                "paymentLink": text(row, "paymentLink"),
                "createdAt": iso(when(row, "createdAt")),
                "invoiceType": text(row, "invoice_type"),
                "isPackageChange": change.is_some(),
                "packageChangeDescription": change,
                "manualPaymentId": of_manual("id"),
                "manualPaymentStatus": manual_status.map(|s| s.to_lowercase()),
                "manualPaymentBank": of_manual("bankName"),
                "manualPaymentAccountName": of_manual("accountName"),
                "manualPaymentRejectionReason": of_manual("rejectionReason"),
                "paymentSource": source,
            })
        })
        .collect();
    ok(json!({ "success": true, "payments": list }))
}

/// `new Date(year, month, 1)` in company time, as UTC. The legacy route uses the zone of its server process, which is
/// the same in the shipped deployment.
pub(crate) fn month_start(clock: &CompanyClock, now: DateTime<Utc>) -> Option<NaiveDateTime> {
    let first = clock.today(now).with_day(1)?.format("%Y-%m-%d").to_string();
    clock.days(&first, &first).map(|(start, _)| start)
}

/// `GET /api/customer/usage`: this month's traffic, or with `?history=sessions` the ended sessions of thirty days.
pub async fn usage(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Reply {
    const SHOWN: usize = 50;
    let says = Says::Message;
    let id = says.signed_in(&state, &headers).await?;
    let username: Option<String> =
        sqlx::query_scalar("SELECT username FROM pppoe_users WHERE id = ?")
            .bind(&id)
            .fetch_optional(&state.pool)
            .await
            .map_err(says.sql())?;
    let Some(username) = username else {
        return Err(says.refuse(StatusCode::NOT_FOUND, "User not found"));
    };
    let octets = |row: &MySqlRow, name: &str| {
        row.try_get::<Option<i64>, _>(name)
            .ok()
            .flatten()
            .unwrap_or(0)
    };

    if Params::parse(raw.as_deref()).get("history") == Some("sessions") {
        let rows = sqlx::query(
            "SELECT acctstarttime, acctstoptime, CAST(acctinputoctets AS SIGNED) AS sent,
                    CAST(acctoutputoctets AS SIGNED) AS received
               FROM radacct WHERE username = ? AND acctstoptime >= ? AND acctstarttime IS NOT NULL
              ORDER BY acctstoptime DESC, radacctid DESC LIMIT 51",
        )
        .bind(&username)
        .bind(now_utc_ms() - Duration::days(30))
        .fetch_all(&state.pool)
        .await
        .map_err(says.sql())?;
        let sessions: Vec<Value> = rows
            .iter()
            .take(SHOWN)
            .map(|row| {
                json!({
                    "startedAt": iso(when(row, "acctstarttime")),
                    "endedAt": iso(when(row, "acctstoptime")),
                    "upload": octets(row, "sent"),
                    "download": octets(row, "received"),
                })
            })
            .collect();
        return ok(json!({
            "success": true, "data": { "sessions": sessions, "hasMore": rows.len() > SHOWN },
        }));
    }

    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(says.sql())?;
    let now = Utc::now();
    let start = month_start(&clock, now).ok_or_else(|| says.failed())?;
    let row = sqlx::query(
        "SELECT CAST(SUM(acctinputoctets) AS SIGNED) AS sent, CAST(SUM(acctoutputoctets) AS SIGNED) AS received
           FROM radacct WHERE username = ? AND acctstarttime >= ?",
    )
    .bind(&username)
    .bind(start)
    .fetch_one(&state.pool)
    .await
    .map_err(says.sql())?;
    let (upload, download) = (octets(&row, "sent"), octets(&row, "received"));
    ok(json!({
        "success": true,
        "data": {
            "upload": upload, "download": download, "total": upload + download,
            "period": { "start": iso(Some(start)), "end": iso(Some(now.naive_utc())) },
        },
    }))
}

/// `GET /api/customer/app-notices`: the pushes of the last seven days, for apps on a server without Firebase.
pub async fn app_notices(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    let says = Says::Error;
    let Ok(id) = session_customer(&state.pool, &headers)
        .await
        .map_err(says.sql())?
    else {
        return Err(says.refuse(StatusCode::UNAUTHORIZED, "Unauthorized"));
    };
    let rows = sqlx::query(
        "SELECT id, title, body, url, createdAt FROM customer_app_notices
          WHERE userId = ? AND createdAt >= ? ORDER BY createdAt DESC LIMIT 30",
    )
    .bind(&id)
    .bind(now_utc_ms() - Duration::days(7))
    .fetch_all(&state.pool)
    .await
    .map_err(says.sql())?;
    let notices: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": text(row, "id"), "title": text(row, "title"), "body": text(row, "body"),
                "url": text(row, "url"), "createdAt": iso(when(row, "createdAt")),
            })
        })
        .collect();
    ok(json!({ "success": true, "notices": notices }))
}

/// `GET /api/customer/referral/rewards?page=&limit=`
pub async fn referral_rewards(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Reply {
    let says = Says::Error;
    let id = says.signed_in(&state, &headers).await?;
    let page = Page::read(&Params::parse(raw.as_deref()), 20).ok_or_else(|| says.failed())?;
    let mut query = QueryBuilder::<MySql>::new(
        "SELECT r.id, r.referrerId, r.referredId, r.amount, r.status, r.type, r.creditedAt, r.createdAt, r.updatedAt,
                u.name AS referred_name, u.createdAt AS referred_since
           FROM referral_rewards r JOIN pppoe_users u ON u.id = r.referredId WHERE r.referrerId = ",
    );
    query.push_bind(&id);
    page.push(&mut query, "r.createdAt");
    let mut rows = query
        .build()
        .fetch_all(&state.pool)
        .await
        .map_err(says.sql())?;
    page.arrange(&mut rows);
    let total: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM referral_rewards WHERE referrerId = ?")
            .bind(&id)
            .fetch_one(&state.pool)
            .await
            .map_err(says.sql())?;
    let rewards: Vec<Value> = rows
        .iter()
        .map(|row| {
            json!({
                "id": text(row, "id"),
                "referrerId": text(row, "referrerId"),
                "referredId": text(row, "referredId"),
                "amount": int(row, "amount"),
                "status": text(row, "status"),
                "type": text(row, "type"),
                "creditedAt": iso(when(row, "creditedAt")),
                "createdAt": iso(when(row, "createdAt")),
                "updatedAt": iso(when(row, "updatedAt")),
                "referred": {
                    "id": text(row, "referredId"),
                    "name": text(row, "referred_name"),
                    "createdAt": iso(when(row, "referred_since")),
                },
            })
        })
        .collect();
    ok(json!({ "success": true, "rewards": rewards, "pagination": page.json(total) }))
}

/// `POST /api/customer/auto-renewal`: `{ enabled }`
pub async fn auto_renewal(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Reply {
    let says = Says::Error;
    let id = says.signed_in(&state, &headers).await?;
    let body = Body::parse(&bytes).ok_or_else(|| says.failed())?;
    let Some(enabled) = body.get("enabled").and_then(Value::as_bool) else {
        return Err(says.refuse(StatusCode::BAD_REQUEST, "Invalid data"));
    };
    let updated = sqlx::query("UPDATE pppoe_users SET autoRenewal = ?, updatedAt = ? WHERE id = ?")
        .bind(enabled)
        .bind(now_utc_ms())
        .bind(&id)
        .execute(&state.pool)
        .await
        .map_err(says.sql())?;
    if updated.rows_affected() == 0 {
        // A session of a deleted customer: Prisma throws.
        return Err(says.failed());
    }
    let message = if enabled {
        "Auto-renewal diaktifkan"
    } else {
        "Auto-renewal dinonaktifkan"
    };
    ok(json!({ "success": true, "message": message, "autoRenewal": enabled }))
}

/// `POST /api/customer/notifications/:id/read`: the app keeps the read marks itself, so nothing is stored.
pub async fn read_notification(State(state): State<Arc<AppState>>, headers: HeaderMap) -> Reply {
    known_customer(&state, &headers).await?;
    ok(json!({ "success": true }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pages_follow_prisma_and_math_ceil() {
        let read = |q: &str| Page::read(&Params::parse(Some(q)), 10);
        assert_eq!(
            read(""),
            Some(Page {
                page: 1,
                limit: 10,
                skip: 0
            })
        );
        assert_eq!(
            read("page=3&limit=5x"),
            Some(Page {
                page: 3,
                limit: 5,
                skip: 10
            })
        );
        assert_eq!(
            read("page=0&limit=-5"),
            Some(Page {
                page: 0,
                limit: -5,
                skip: 5
            })
        );
        for bad in ["page=x", "limit=x", "page=0", "page=2&limit=-5"] {
            assert_eq!(read(bad), None, "{bad}");
        }
        let pages = |limit, total| {
            Page {
                page: 1,
                limit,
                skip: 0,
            }
            .json(total)["totalPages"]
                .clone()
        };
        assert_eq!(pages(10, 0), json!(0));
        assert_eq!(pages(10, 11), json!(2));
        assert_eq!(pages(-5, 12), json!(-2));
        assert_eq!(pages(0, 3), Value::Null);
    }

    #[test]
    fn tax_rounds_half_up() {
        assert_eq!(with_tax(150_000, 11), 166_500);
        assert_eq!(with_tax(50, 11), 56);
        assert_eq!(with_tax(49, 11), 54);
    }

    #[test]
    fn plan_changes_are_recognised() {
        let read = |v: Value| package_change(Some(v.to_string()));
        let item = |extra: Value| json!({ "items": [extra] });
        assert_eq!(
            read(item(
                json!({ "metadata": { "type": "package_change", "newPackageName": "A" } })
            )),
            Some(json!("Ganti Paket ke A"))
        );
        assert_eq!(
            read(item(
                json!({ "description": "x", "metadata": { "type": "package_change" } })
            )),
            Some(json!("x"))
        );
        assert_eq!(read(item(json!({ "metadata": { "type": "lain" } }))), None);
        assert_eq!(read(json!([1])), None);
        assert_eq!(package_change(None), None);
    }
}

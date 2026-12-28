//! `GET /api/pppoe/users/check-isolation`: what the public `/isolated` page asks about a
//! customer, by username or by the address of their session. No sign-in, like the legacy route.

use std::sync::Arc;

use axum::{
    Json,
    extract::{RawQuery, State},
    http::StatusCode,
};
use chrono::{Duration, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    auto_isolir::{encode, fill, long_date, wa_link_number},
    collector::iso,
    customer_notices::rupiah,
    query::Params,
};

type Answer = (StatusCode, Json<Value>);

fn refused(status: StatusCode, message: &str) -> Answer {
    (status, Json(json!({ "success": false, "error": message })))
}

fn escape(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&#39;")
}

/// The user of the newest session on `ip` that is open, or started in the last ten minutes.
/// `radacct` is written on the company's wall clock, so the ten minutes are counted there.
async fn by_address(
    pool: &MySqlPool,
    ip: &str,
    fallback: chrono_tz::Tz,
) -> Result<Option<String>, sqlx::Error> {
    let clock = CompanyClock::load(pool, fallback).await?;
    let since = clock.local(Utc::now()) - Duration::minutes(10);
    sqlx::query_scalar(
        "SELECT username FROM radacct WHERE framedipaddress = ?
            AND (acctstoptime IS NULL OR acctstarttime >= ?) ORDER BY acctstarttime DESC LIMIT 1",
    )
    .bind(ip)
    .bind(since)
    .fetch_optional(pool)
    .await
}

struct Company {
    name: String,
    phone: String,
    email: String,
    base: String,
    rate: String,
    template: String,
}

async fn company(pool: &MySqlPool) -> Result<Option<Company>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT name, phone, email, baseUrl, isolationRateLimit, isolationHtmlTemplateId FROM companies LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        let text = |column: &str| {
            row.try_get::<Option<String>, _>(column)
                .map(Option::unwrap_or_default)
        };
        Ok(Company {
            name: text("name")?,
            phone: text("phone")?,
            email: text("email")?,
            base: text("baseUrl")?.trim_end_matches('/').to_owned(),
            rate: text("isolationRateLimit")?,
            template: text("isolationHtmlTemplateId")?,
        })
    })
    .transpose()
}

/// The chosen landing page while it is active, else the oldest active one.
async fn page(pool: &MySqlPool, selected: &str) -> Result<Option<String>, sqlx::Error> {
    if !selected.is_empty() {
        let found: Option<String> = sqlx::query_scalar(
            "SELECT message FROM isolation_templates WHERE id = ? AND type = 'html_page' AND isActive = 1",
        )
        .bind(selected)
        .fetch_optional(pool)
        .await?;
        if found.is_some() {
            return Ok(found);
        }
    }
    sqlx::query_scalar(
        "SELECT message FROM isolation_templates WHERE type = 'html_page' AND isActive = 1
          ORDER BY createdAt ASC LIMIT 1",
    )
    .fetch_optional(pool)
    .await
}

fn rendered(
    template: &str,
    user: &MySqlRow,
    company: Option<&Company>,
    pay: Option<String>,
    owed: i64,
) -> Result<String, sqlx::Error> {
    let text = |column: &str| {
        user.try_get::<Option<String>, _>(column)
            .map(Option::unwrap_or_default)
    };
    let or_dash = |value: String| {
        if value.is_empty() {
            "-".to_owned()
        } else {
            value
        }
    };
    let of = |pick: fn(&Company) -> &String| company.map(|c| pick(c).clone()).unwrap_or_default();
    let base = of(|c| &c.base);
    let link = pay.unwrap_or_else(|| format!("{base}/customer"));
    let username = text("username")?;
    let name = Some(text("name")?)
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| username.clone());
    let phone = of(|c| &c.phone);
    let expired = user.try_get::<Option<NaiveDateTime>, _>("expiredAt")?;
    let plain = [
        ("customerName", name),
        ("customerId", or_dash(text("customerId")?)),
        ("username", username),
        ("phoneNumber", or_dash(text("phone")?)),
        ("profileName", or_dash(text("profile")?)),
        ("area", or_dash(text("area")?)),
        ("address", or_dash(text("address")?)),
        (
            "expiredDate",
            expired.map_or_else(|| "-".to_owned(), long_date),
        ),
        ("gracePeriodEnd", "-".to_owned()),
        (
            "totalUnpaid",
            if owed > 0 {
                rupiah(owed)
            } else {
                "-".to_owned()
            },
        ),
        ("rateLimit", or_dash(of(|c| &c.rate))),
        ("qrCode", link.clone()),
        ("companyName", of(|c| &c.name)),
        ("companyPhone", phone.clone()),
        ("companyWhatsapp", phone.clone()),
        ("companyPhoneClean", wa_link_number(&phone)),
        ("companyEmail", of(|c| &c.email)),
        ("companyWebsite", base),
    ];
    let mut values: Vec<(&str, String)> = plain
        .into_iter()
        .map(|(key, value)| (key, escape(&value)))
        .collect();
    // The two addresses go in as they are.
    values.push((
        "qrCodeImage",
        format!(
            "https://api.qrserver.com/v1/create-qr-code/?size=200x200&data={}",
            encode(&link)
        ),
    ));
    values.push(("paymentLink", link));
    Ok(fill(template, &values))
}

async fn answer(
    pool: &MySqlPool,
    username: Option<String>,
    ip: Option<String>,
    fallback: chrono_tz::Tz,
) -> Result<Answer, sqlx::Error> {
    let username = match (username, ip) {
        (Some(name), _) => Some(name),
        (None, Some(ip)) => by_address(pool, &ip, fallback).await?,
        (None, None) => {
            return Ok(refused(
                StatusCode::BAD_REQUEST,
                "Username or IP is required",
            ));
        }
    };
    let Some(username) = username else {
        return Ok(refused(StatusCode::NOT_FOUND, "User not found"));
    };
    let Some(user) = sqlx::query(
        "SELECT u.id, u.username, u.name, u.phone, u.email, u.address, u.customer_id AS customerId,
                CAST(u.status AS CHAR) AS status, u.expiredAt, p.name AS profile,
                CAST(p.price AS SIGNED) AS price, a.name AS area
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE u.username = ?",
    )
    .bind(&username)
    .fetch_optional(pool)
    .await?
    else {
        return Ok(refused(StatusCode::NOT_FOUND, "User not found"));
    };
    if user.try_get::<String, _>("status")? != "isolated" {
        return Ok((
            StatusCode::OK,
            Json(json!({ "success": true, "isolated": false, "message": "User is not isolated" })),
        ));
    }

    let rows = sqlx::query(
        "SELECT id, invoiceNumber, CAST(amount AS SIGNED) AS amount, dueDate, paymentLink, paymentToken
           FROM invoices WHERE userId = ? AND status IN ('PENDING', 'OVERDUE') ORDER BY dueDate ASC",
    )
    .bind(user.try_get::<String, _>("id")?)
    .fetch_all(pool)
    .await?;
    let mut owed = 0_i64;
    let mut pay = None;
    let mut unpaid = Vec::with_capacity(rows.len());
    for row in &rows {
        let amount: i64 = row.try_get("amount")?;
        let link: Option<String> = row.try_get("paymentLink")?;
        owed = owed.saturating_add(amount);
        if pay.is_none() {
            pay = link.clone().filter(|l| !l.is_empty());
        }
        unpaid.push(json!({
            "id": row.try_get::<String, _>("id")?,
            "invoiceNumber": row.try_get::<String, _>("invoiceNumber")?,
            "amount": amount,
            "dueDate": iso(row.try_get::<Option<NaiveDateTime>, _>("dueDate")?),
            "paymentLink": link,
            "paymentToken": row.try_get::<Option<String>, _>("paymentToken")?,
        }));
    }
    let gateways = sqlx::query(
        "SELECT provider, name FROM payment_gateways WHERE isActive = 1 ORDER BY createdAt ASC",
    )
    .fetch_all(pool)
    .await?
    .iter()
    .map(|row| {
        Ok(json!({
            "provider": row.try_get::<String, _>("provider")?,
            "name": row.try_get::<String, _>("name")?,
        }))
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;

    // The page falls back to its own layout when no template can be rendered.
    let html = async {
        let company = company(pool).await?;
        let selected = company.as_ref().map_or("", |c| c.template.as_str());
        match page(pool, selected).await? {
            Some(template) => rendered(&template, &user, company.as_ref(), pay, owed).map(Some),
            None => Ok::<_, sqlx::Error>(None),
        }
    }
    .await
    .unwrap_or_else(|error| {
        tracing::error!(%error, "isolation landing page not rendered");
        None
    });

    let text = |column: &str| user.try_get::<Option<String>, _>(column);
    let mut data = json!({
        "username": text("username")?,
        "name": text("name")?,
        "phone": text("phone")?,
        "email": text("email")?,
        "address": text("address")?,
        "customerId": text("customerId")?,
        "area": text("area")?,
        "expiredAt": iso(user.try_get::<Option<NaiveDateTime>, _>("expiredAt")?),
        "profileName": text("profile")?,
        "profilePrice": user.try_get::<Option<i64>, _>("price")?,
        "unpaidInvoices": unpaid,
    });
    // The legacy answer leaves the name out when the plan is gone.
    if let (Value::Object(fields), None) = (&mut data, text("profile")?) {
        fields.shift_remove("profileName");
    }
    Ok((
        StatusCode::OK,
        Json(json!({
            "success": true,
            "isolated": true,
            "htmlPage": html,
            "availableGateways": gateways,
            "data": data,
        })),
    ))
}

pub async fn check(State(state): State<Arc<AppState>>, RawQuery(raw): RawQuery) -> Answer {
    let params = Params::parse(raw.as_deref());
    answer(
        &state.pool,
        params.non_empty("username"),
        params.non_empty("ip"),
        state.fallback_timezone,
    )
    .await
    .unwrap_or_else(|error| {
        tracing::error!(%error, "isolation check failed");
        refused(StatusCode::INTERNAL_SERVER_ERROR, "Internal server error")
    })
}

//! `GET /api/pppoe/users/export`: the customer list, filtered like the screen, as an Excel file or as
//! the table the browser turns into a PDF. Passwords only for a Super Admin who asks for them.

use std::sync::Arc;

use axum::{
    Json,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use rust_xlsxwriter::{Workbook, XlsxError};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState, admin, collector_users::scope_of, error::ApiError, query::Params,
    sessions_export::MONTHS,
};

const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
/// Title, width.
const COLUMNS: [(&str, f64); 22] = [
    ("No", 6.0),
    ("ID Pelanggan", 14.0),
    ("Username", 20.0),
    ("Password", 20.0),
    ("Nama", 25.0),
    ("Telepon", 15.0),
    ("Email", 25.0),
    ("Alamat", 35.0),
    ("Area", 18.0),
    ("Instalatur", 20.0),
    ("Profile", 15.0),
    ("Tipe Langganan", 15.0),
    ("Status", 12.0),
    ("IP Address", 15.0),
    ("MAC Address", 18.0),
    ("Hari Tagihan", 12.0),
    ("Expired", 15.0),
    ("Komentar", 25.0),
    ("Router", 15.0),
    ("Latitude", 14.0),
    ("Longitude", 14.0),
    ("Created", 15.0),
];

#[derive(Default)]
struct Customer {
    customer_id: String,
    username: String,
    password: String,
    name: String,
    phone: String,
    email: String,
    address: String,
    area: String,
    installer: String,
    profile: String,
    subscription: String,
    status: String,
    ip: String,
    mac: String,
    billing_day: String,
    expired: String,
    comment: String,
    router: String,
    latitude: String,
    longitude: String,
    created: String,
}

impl Customer {
    fn status_label(&self) -> &'static str {
        match self.status.as_str() {
            "active" => "Aktif",
            "isolated" => "Isolir",
            "blocked" => "Block",
            _ => "Stop",
        }
    }

    fn cells(&self) -> [&str; 21] {
        [
            &self.customer_id,
            &self.username,
            &self.password,
            &self.name,
            &self.phone,
            &self.email,
            &self.address,
            &self.area,
            &self.installer,
            &self.profile,
            &self.subscription,
            self.status_label(),
            &self.ip,
            &self.mac,
            &self.billing_day,
            &self.expired,
            &self.comment,
            &self.router,
            &self.latitude,
            &self.longitude,
            &self.created,
        ]
    }
}

/// The bills that count for the payment filters: not cancelled, not a top-up, due inside the range.
fn push_bills(
    sql: &mut QueryBuilder<MySql>,
    exists: &str,
    range: (Option<NaiveDateTime>, Option<NaiveDateTime>),
    extra: &str,
) {
    sql.push(" AND ").push(exists).push(
        " (SELECT 1 FROM invoices i WHERE i.userId = u.id AND i.invoiceType <> 'TOPUP' AND i.status <> 'CANCELLED'",
    );
    if let Some(from) = range.0 {
        sql.push(" AND i.dueDate >= ").push_bind(from);
    }
    if let Some(to) = range.1 {
        sql.push(" AND i.dueDate <= ").push_bind(to);
    }
    sql.push(extra.to_owned()).push(")");
}

/// An open bill that is marked late, or still pending past its due time.
fn push_overdue(
    sql: &mut QueryBuilder<MySql>,
    range: (Option<NaiveDateTime>, Option<NaiveDateTime>),
) {
    sql.push(" AND EXISTS (SELECT 1 FROM invoices i WHERE i.userId = u.id AND i.invoiceType <> 'TOPUP' AND i.status <> 'CANCELLED'");
    if let Some(from) = range.0 {
        sql.push(" AND i.dueDate >= ").push_bind(from);
    }
    if let Some(to) = range.1 {
        sql.push(" AND i.dueDate <= ").push_bind(to);
    }
    sql.push(" AND (i.status = 'OVERDUE' OR (i.status = 'PENDING' AND i.dueDate < ")
        .push_bind(Utc::now().naive_utc())
        .push(")))");
}

/// `parseInvoiceFilter` and `invoiceFilterWhere`.
fn push_payment(sql: &mut QueryBuilder<MySql>, params: &Params, clock: &CompanyClock) {
    const OPEN: &str = " AND i.status IN ('PENDING', 'OVERDUE')";
    let status = params
        .get("paymentStatus")
        .filter(|s| ["paid", "unpaid", "overdue", "none"].contains(s));
    let days = |text: Option<&str>| text.and_then(|t| clock.days_lenient(t, t));
    let (a, b) = (params.get("dueFrom"), params.get("dueTo"));
    let mut from = days(a).map(|(start, _)| start);
    let mut to = days(b).map(|(_, end)| end);
    if let (Some(f), Some(t)) = (from, to)
        && f > t
    {
        from = days(b).map(|(start, _)| start);
        to = days(a).map(|(_, end)| end);
    }
    let range = (from, to);
    let dated = from.is_some() || to.is_some();
    match status {
        Some("unpaid") => push_bills(sql, "EXISTS", range, OPEN),
        Some("overdue") => push_overdue(sql, range),
        Some("paid") => {
            if dated {
                push_bills(sql, "EXISTS", range, "");
            }
            push_bills(sql, "NOT EXISTS", range, OPEN);
        }
        Some("none") => push_bills(sql, "NOT EXISTS", range, ""),
        _ if dated => push_bills(sql, "EXISTS", range, ""),
        _ => {}
    }
}

async fn customers(
    pool: &MySqlPool,
    params: &Params,
    clock: &CompanyClock,
    passwords: bool,
) -> Result<Vec<Customer>, ApiError> {
    let failed = |error: sqlx::Error| {
        tracing::error!(%error, "customer export failed");
        ApiError::Failed("Internal server error")
    };
    let given = |name: &str| params.get(name).filter(|v| !v.is_empty());
    let mut sql = QueryBuilder::<MySql>::new(
        "SELECT u.customer_id AS customerId, u.username, u.password, u.name, u.phone, u.email, u.address,
                a.name AS area, t.name AS installer, p.name AS profile,
                CAST(u.subscriptionType AS CHAR) AS subscription, CAST(u.status AS CHAR) AS status,
                u.ipAddress, u.macAddress, CAST(u.billingDay AS SIGNED) AS billingDay, u.expiredAt,
                u.comment, r.name AS router, u.latitude, u.longitude, u.createdAt
           FROM pppoe_users u
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
           LEFT JOIN installers t ON t.id = u.installer_id
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN nas r ON r.id = u.routerId
          WHERE 1 = 1",
    );
    if let Some(profile) = given("profileId") {
        sql.push(" AND u.profileId = ")
            .push_bind(profile.to_owned());
    }
    match given("routerId") {
        Some("global") => {
            sql.push(" AND u.routerId IS NULL");
        }
        Some(router) => {
            sql.push(" AND u.routerId = ").push_bind(router.to_owned());
        }
        None => {}
    }
    // "Isolated" as a payment status replaces whatever status was asked for.
    let status = if params.get("paymentStatus") == Some("isolated") {
        Some("isolated")
    } else {
        given("status")
    };
    if let Some(status) = status {
        sql.push(" AND u.status = ").push_bind(status.to_owned());
    }
    if let Some(area) = given("areaId") {
        sql.push(" AND u.areaId = ").push_bind(area.to_owned());
    }
    if let Some(search) = params
        .get("search")
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        let pattern = format!("%{search}%");
        sql.push(" AND (u.username LIKE ")
            .push_bind(pattern.clone());
        sql.push(" OR u.name LIKE ").push_bind(pattern.clone());
        sql.push(" OR u.phone LIKE ").push_bind(pattern.clone());
        sql.push(" OR u.customer_id LIKE ").push_bind(pattern);
        sql.push(")");
    }
    match params.get("installerId").map(str::trim) {
        None | Some("" | "all") => {}
        Some("none") => {
            sql.push(" AND u.installer_id IS NULL");
        }
        Some(id) => {
            sql.push(" AND u.installer_id = ").push_bind(id.to_owned());
        }
    }
    push_payment(&mut sql, params, clock);
    if let Some(collector) = given("collectorId") {
        match scope_of(pool, collector).await? {
            None => {
                sql.push(" AND 1 = 0");
            }
            Some((area, routers)) => {
                if let Some(area) = area {
                    sql.push(" AND u.areaId = ").push_bind(area);
                }
                if !routers.is_empty() {
                    sql.push(" AND u.routerId IN (");
                    let mut list = sql.separated(", ");
                    for id in routers {
                        list.push_bind(id);
                    }
                    sql.push(")");
                }
            }
        }
    }
    sql.push(" ORDER BY u.createdAt DESC");

    let day = |value: Option<NaiveDateTime>| {
        value.map_or_else(String::new, |at| {
            clock
                .local(DateTime::<Utc>::from_naive_utc_and_offset(at, Utc))
                .format("%d/%m/%Y")
                .to_string()
        })
    };
    let read = |row: &MySqlRow| -> Result<Customer, sqlx::Error> {
        let text = |name: &str| {
            row.try_get::<Option<String>, _>(name)
                .map(Option::unwrap_or_default)
        };
        let number = |name: &str| {
            row.try_get::<Option<f64>, _>(name)
                .map(|n| n.map_or_else(String::new, |n| n.to_string()))
        };
        let or = |value: String, instead: &str| {
            if value.is_empty() {
                instead.to_owned()
            } else {
                value
            }
        };
        Ok(Customer {
            customer_id: text("customerId")?,
            username: text("username")?,
            password: if passwords {
                text("password")?
            } else {
                String::new()
            },
            name: text("name")?,
            phone: text("phone")?,
            email: text("email")?,
            address: text("address")?,
            area: text("area")?,
            installer: or(text("installer")?, "Belum ditentukan"),
            profile: or(text("profile")?, "Tanpa Paket"),
            subscription: or(text("subscription")?, "POSTPAID"),
            status: text("status")?,
            ip: text("ipAddress")?,
            mac: text("macAddress")?,
            billing_day: row
                .try_get::<Option<i64>, _>("billingDay")?
                .map_or_else(String::new, |n| n.to_string()),
            expired: day(row.try_get("expiredAt")?),
            comment: text("comment")?,
            router: or(text("router")?, "Global"),
            latitude: number("latitude")?,
            longitude: number("longitude")?,
            created: day(row.try_get("createdAt")?),
        })
    };
    sql.build()
        .fetch_all(pool)
        .await
        .map_err(failed)?
        .iter()
        .map(read)
        .collect::<Result<_, _>>()
        .map_err(failed)
}

fn workbook(customers: &[Customer]) -> Result<Vec<u8>, XlsxError> {
    let mut book = Workbook::new();
    let sheet = book.add_worksheet();
    sheet.set_name("PPPoE Users")?;
    for (at, (title, width)) in (0u16..).zip(COLUMNS) {
        sheet.set_column_width(at, width)?;
        sheet.write_string(0, at, title)?;
    }
    for (row, customer) in (1u32..).zip(customers) {
        sheet.write_number(row, 0, f64::from(row))?;
        for (at, cell) in (1u16..).zip(customer.cells()) {
            sheet.write_string(row, at, cell)?;
        }
    }
    book.save_to_buffer()
}

fn table(customers: &[Customer], passwords: bool, now: NaiveDateTime) -> Value {
    let rows: Vec<Value> = (1usize..)
        .zip(customers)
        .map(|(no, c)| {
            json!([
                no,
                c.username,
                if passwords {
                    c.password.as_str()
                } else {
                    "••••••"
                },
                c.name,
                c.phone,
                c.profile,
                c.installer,
                c.status_label(),
                if c.expired.is_empty() {
                    "-"
                } else {
                    c.expired.as_str()
                },
                c.router,
            ])
        })
        .collect();
    let count = |status: &str| customers.iter().filter(|c| c.status == status).count();
    let month = MONTHS
        .get(now.month0() as usize)
        .copied()
        .unwrap_or_default();
    json!({ "pdfData": {
        "title": "Daftar Pelanggan PPPoE - SALFANET RADIUS",
        "headers": ["No", "Username", "Password", "Nama", "Phone", "Profile", "Instalatur", "Status", "Expired", "Router"],
        "rows": rows,
        "summary": [
            { "label": "Total Pelanggan", "value": customers.len().to_string() },
            { "label": "Aktif", "value": count("active").to_string() },
            { "label": "Isolir", "value": count("isolated").to_string() },
            { "label": "Block", "value": count("blocked").to_string() },
            { "label": "Stop", "value": count("stop").to_string() },
        ],
        "generatedAt": format!("{} {month} {}", now.format("%d"), now.format("%Y %H:%M")),
    } })
}

pub async fn export(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    let (admin, _) = admin::require_admin(&state, &headers, &["customers.view"]).await?;
    let params = Params::parse(raw.as_deref());
    let passwords = params.get("includePassword") == Some("true");
    if passwords && admin.role != "SUPER_ADMIN" {
        return Ok((
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Hanya Super Admin yang bisa mengekspor password pelanggan." })),
        )
            .into_response());
    }
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(|error| {
            tracing::error!(%error, "customer export failed");
            ApiError::Failed("Internal server error")
        })?;
    let customers = customers(&state.pool, &params, &clock, passwords).await?;
    if params.get("format") == Some("pdf") {
        return Ok(Json(table(&customers, passwords, clock.local(Utc::now()))).into_response());
    }
    let file = workbook(&customers).map_err(|_| ApiError::Failed("Internal server error"))?;
    let name = format!("PPPoE-Users-{}.xlsx", Utc::now().format("%Y-%m-%d"));
    Ok((
        [
            (header::CONTENT_TYPE, XLSX.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        file,
    )
        .into_response())
}

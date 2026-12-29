//! `POST /api/pppoe/users` (`createPppoeUser`) and `DELETE /api/pppoe/users?id=` (`deletePppoeUser`).
//!
//! As in the legacy service the customer row is saved first. The RADIUS rows, the first bill and the queued router
//! work and messages follow in one transaction; when that fails it is logged, the customer stays, and the answer says
//! `radiusSynced: false`. A delete is one transaction as a whole.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{NaiveDateTime, SecondsFormat, TimeDelta, Utc};
use salfanet_auth::Admin;
use salfanet_domain::{
    audit::{self, Entry},
    customers, outbox,
    period::CompanyClock,
};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlPool, Row, Transaction};

use crate::{
    AppState,
    admin::require_admin,
    areas::client_address,
    body::{Body, truthy},
    cache::PROFILES_KEY,
    collector_setoran::now_ms,
    error::ApiError,
    first_period::{self, Calendar, Input, Quote, js_round},
    invoice_generate::{hex, random},
    js_date::parse_js_date,
    pppoe_update::{Field, billing_day, clean_mac, date, exists, given, leading, shown},
    push::{self, Audience, Message},
};

const FAILED: ApiError = ApiError::Failed("Internal server error");

fn failed(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "customer not saved");
    FAILED
}

fn refused(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Rejected(status, message.into())
}

fn bad(message: &str) -> ApiError {
    refused(StatusCode::BAD_REQUEST, message)
}

/// JavaScript `Number(value) || 0`.
fn number(value: Option<&Value>) -> f64 {
    match value {
        Some(Value::Number(n)) => n.as_f64().unwrap_or_default(),
        Some(Value::String(s)) => s
            .trim()
            .parse()
            .ok()
            .filter(|n: &f64| n.is_finite())
            .unwrap_or_default(),
        Some(Value::Bool(true)) => 1.0,
        _ => 0.0,
    }
}

/// What the account is made of: the RADIUS rows and the queued work follow from it.
pub(crate) struct Account {
    pub id: String,
    pub username: String,
    pub password: String,
    pub name: String,
    pub phone: String,
    pub email: Option<String>,
    pub customer_id: Option<String>,
    pub router: Option<String>,
    pub address: Option<String>,
    pub mac: Option<String>,
    pub connection: String,
    pub expires: Option<NaiveDateTime>,
    pub area: Option<String>,
}

pub(crate) struct Plan {
    pub name: String,
    pub group: String,
    /// The PPP profile on the router.
    pub mikrotik: Option<String>,
}

/// The one-off message key: `create` or `approve`.
pub(crate) enum Origin {
    Created,
    Approved,
}

impl Origin {
    const fn word(&self) -> &'static str {
        match self {
            Self::Created => "create",
            Self::Approved => "approve",
        }
    }
}

/// Puts the account in RADIUS and queues what the router and the customer need to hear.
pub(crate) async fn activate(
    pool: &MySqlPool,
    account: &Account,
    plan: &Plan,
    origin: &Origin,
    bill: Option<&Bill<'_>>,
) -> Result<(), sqlx::Error> {
    let now = now_ms();
    let router = account.router.as_deref();
    let username = &account.username;
    let mut tx = pool.begin().await?;
    for sql in [
        "DELETE FROM radcheck WHERE username = ? AND nas_identifier <=> ?",
        "DELETE FROM radusergroup WHERE username = ? AND nas_identifier <=> ?",
        "DELETE FROM radreply WHERE username = ? AND nas_identifier <=> ?",
    ] {
        sqlx::query(sql)
            .bind(username)
            .bind(router)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
         VALUES (?, 'Cleartext-Password', ':=', ?, ?)",
    )
    .bind(username)
    .bind(&account.password)
    .bind(router)
    .execute(&mut *tx)
    .await?;
    sqlx::query(GROUP_ROW)
        .bind(username)
        .bind(&plan.group)
        .bind(router)
        .execute(&mut *tx)
        .await?;
    if let Some(address) = &account.address {
        sqlx::query(ADDRESS_ROW)
            .bind(username)
            .bind(address)
            .bind(router)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query(
        "UPDATE pppoe_users SET syncedToRadius = 1, lastSyncAt = ?, updatedAt = ? WHERE id = ?",
    )
    .bind(now)
    .bind(now)
    .bind(&account.id)
    .execute(&mut *tx)
    .await?;
    if let Some(router) = router {
        queue_router(&mut tx, account, plan, router, now).await?;
    }
    outbox::enqueue(&mut tx, &account.id, "reload_radius", &json!({}), now).await?;
    match bill {
        // The customer hears from us when the first bill is paid.
        Some(bill) => bill.insert(&mut tx, account, now).await?,
        None => queue_messages(&mut tx, account, plan, origin, now).await?,
    }
    tx.commit().await
}

const GROUP_ROW: &str =
    "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, 0, ?)";
const ADDRESS_ROW: &str = "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
         VALUES (?, 'Framed-IP-Address', ':=', ?, ?)";

async fn queue_router(
    tx: &mut Transaction<'_, MySql>,
    account: &Account,
    plan: &Plan,
    router: &str,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let mode: Option<Option<String>> = sqlx::query_scalar("SELECT authMode FROM nas WHERE id = ?")
        .bind(router)
        .fetch_optional(&mut **tx)
        .await?;
    // A RADIUS router keeps a disabled secret as a backup.
    let disabled = mode.flatten().as_deref() == Some("radius");
    let comment = format!(
        "Salfanet-{}",
        account.id.chars().take(8).collect::<String>()
    );
    let address = account.address.as_deref().unwrap_or_default();
    let (operation, mut payload) = match account.connection.as_str() {
        "PPPOE" => (
            "sync_mikrotik_create",
            json!({
                "routerId": router, "username": account.username, "password": account.password,
                "disabled": disabled, "comment": comment,
            }),
        ),
        "STATIC_IP" => {
            let payload = json!({
                "routerId": router, "ipAddress": address,
                "macAddress": account.mac.as_deref().unwrap_or_default(), "comment": comment,
            });
            return outbox::enqueue(tx, &account.id, "sync_mikrotik_arp_create", &payload, now)
                .await;
        }
        "HOTSPOT" => (
            "sync_mikrotik_hotspot_create",
            json!({
                "routerId": router, "username": account.username, "password": account.password,
                "ipAddress": address, "disabled": disabled, "comment": comment,
            }),
        ),
        _ => return Ok(()),
    };
    if let (Value::Object(map), Some(profile)) = (&mut payload, &plan.mikrotik) {
        map.insert("profile".to_owned(), json!(profile));
    }
    outbox::enqueue(tx, &account.id, operation, &payload, now).await
}

async fn queue_messages(
    tx: &mut Transaction<'_, MySql>,
    account: &Account,
    plan: &Plan,
    origin: &Origin,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let mut data = Map::new();
    let mut put = |key: &str, value: Value| data.insert(key.to_owned(), value);
    put("customerName", json!(account.name));
    put("username", json!(account.username));
    put("password", json!(account.password));
    put("profileName", json!(plan.name));
    if let Some(area) = &account.area {
        put("area", json!(area));
    }
    let word = origin.word();
    if let Some(email) = &account.email {
        let mut data = data.clone();
        data.insert("email".to_owned(), json!(email));
        let payload = json!({
            "template": "admin_create_user", "data": data,
            "idempotencyKey": format!("{word}_user_email_{}", account.id),
        });
        outbox::enqueue(tx, &account.id, "send_email", &payload, now).await?;
    }
    data.insert("customerPhone".to_owned(), json!(account.phone));
    if let Some(id) = &account.customer_id {
        data.insert("customerId".to_owned(), json!(id));
    }
    data.insert(
        "expiredAt".to_owned(),
        json!(
            account
                .expires
                .map(|at| at.and_utc().to_rfc3339_opts(SecondsFormat::Millis, true))
        ),
    );
    let payload = json!({
        "template": "admin_create_user", "data": data,
        "idempotencyKey": format!("{word}_user_{}", account.id),
    });
    outbox::enqueue(tx, &account.id, "send_wa", &payload, now).await
}

/// The first invoice, raised with the account.
pub(crate) struct Bill<'a> {
    quote: &'a Quote,
    /// Today, for the invoice number.
    today: chrono::NaiveDate,
    due: NaiveDateTime,
}

impl Bill<'_> {
    fn notes(&self) -> Option<String> {
        let quote = self.quote;
        if quote.deferred {
            return Some(
                "Biaya instalasi. Tagihan layanan pertama dibuat otomatis bulan depan.".to_owned(),
            );
        }
        quote.prorated.then(|| {
            format!(
                "Prorata {} s/d {}: {} dari {} hari{}",
                quote.from,
                quote.until,
                quote.days,
                quote.cycle_days,
                if quote.bundled {
                    ", ditambah 1 siklus penuh"
                } else {
                    ""
                }
            )
        })
    }

    async fn insert(
        &self,
        tx: &mut Transaction<'_, MySql>,
        account: &Account,
        now: NaiveDateTime,
    ) -> Result<(), sqlx::Error> {
        let base_url: Option<Option<String>> =
            sqlx::query_scalar("SELECT baseUrl FROM companies LIMIT 1")
                .fetch_optional(&mut **tx)
                .await?;
        let base_url = base_url
            .flatten()
            .filter(|url| !url.is_empty())
            .unwrap_or_else(|| "http://localhost:3000".to_owned());
        let number = format!(
            "INV-{}-{}",
            self.today.format("%Y%m%d"),
            hex(&random::<3>()?).to_uppercase()
        );
        let token = hex(&random::<32>()?);
        sqlx::query(
            "INSERT INTO invoices (id, invoiceNumber, userId, amount, baseAmount, taxRate, dueDate, status,
                invoiceType, customerName, customerPhone, customerUsername, paymentToken, paymentLink, notes,
                createdAt, updatedAt)
             VALUES (?, ?, ?, ?, ?, ?, ?, 'PENDING', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(uuid::Uuid::new_v4().to_string())
        .bind(number)
        .bind(&account.id)
        .bind(self.quote.total)
        .bind(self.quote.base)
        .bind(self.quote.tax_rate)
        .bind(self.due)
        .bind(if self.quote.deferred {
            "INSTALLATION"
        } else {
            "MONTHLY"
        })
        .bind(&account.name)
        .bind(&account.phone)
        .bind(&account.username)
        .bind(&token)
        .bind(format!("{base_url}/pay/{token}"))
        .bind(self.notes())
        .bind(now)
        .bind(now)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }
}

/// `installerIdForTechnician`: the installer linked to the technician, by name if need be, else a new one.
pub(crate) async fn installer_of(
    pool: &MySqlPool,
    technician: &str,
) -> Result<Option<String>, sqlx::Error> {
    let linked: Option<String> =
        sqlx::query_scalar("SELECT id FROM installers WHERE technician_id = ?")
            .bind(technician)
            .fetch_optional(pool)
            .await?;
    if linked.is_some() {
        return Ok(linked);
    }
    let name: Option<String> = sqlx::query_scalar("SELECT name FROM technicians WHERE id = ?")
        .bind(technician)
        .fetch_optional(pool)
        .await?;
    let Some(name) = name else {
        return Ok(None);
    };
    let name = name.trim();
    let now = now_ms();
    let same = sqlx::query("SELECT id, technician_id FROM installers WHERE name = ?")
        .bind(name)
        .fetch_optional(pool)
        .await?;
    if let Some(row) = same {
        let id: String = row.try_get(0)?;
        if row
            .try_get::<Option<String>, _>(1)?
            .is_none_or(|t| t.is_empty())
        {
            sqlx::query("UPDATE installers SET technician_id = ?, updatedAt = ? WHERE id = ?")
                .bind(technician)
                .bind(now)
                .bind(&id)
                .execute(pool)
                .await?;
        }
        return Ok(Some(id));
    }
    let id = uuid::Uuid::new_v4().to_string();
    sqlx::query(
        "INSERT INTO installers (id, name, technician_id, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?)",
    )
    .bind(&id)
    .bind(name.chars().take(100).collect::<String>())
    .bind(technician)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(Some(id))
}

async fn new_customer_id(pool: &MySqlPool) -> Result<String, sqlx::Error> {
    let prefix: Option<Option<String>> =
        sqlx::query_scalar("SELECT customerIdPrefix FROM companies LIMIT 1")
            .fetch_optional(pool)
            .await?;
    let prefix = prefix.flatten().unwrap_or_default();
    loop {
        let number = 10_000_000 + u32::from_le_bytes(random::<4>()?) % 90_000_000;
        let id = format!("{}{number}", prefix.trim());
        if !exists(pool, "SELECT 1 FROM pppoe_users WHERE customer_id = ?", &id).await? {
            return Ok(id);
        }
    }
}

/// `generateUniqueReferralCode`: eight characters without the ones that look alike.
async fn new_referral_code(pool: &MySqlPool) -> Result<String, sqlx::Error> {
    const ALPHABET: &[u8] = b"ABCDEFGHJKMNPQRSTUVWXYZ23456789";
    loop {
        let code: String = random::<8>()?
            .iter()
            .filter_map(|b| ALPHABET.get(usize::from(*b) % ALPHABET.len()))
            .map(|c| char::from(*c))
            .collect();
        if !exists(
            pool,
            "SELECT 1 FROM pppoe_users WHERE referralCode = ?",
            &code,
        )
        .await?
        {
            return Ok(code);
        }
    }
}

struct Package {
    plan: Plan,
    price: i64,
    unit: String,
    value: i64,
    tax: Option<i64>,
}

async fn package(pool: &MySqlPool, id: &str) -> Result<Option<Package>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT name, groupName, mikrotikProfileName, price, validityUnit, validityValue, ppnActive, ppnRate
           FROM pppoe_profiles WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let rate = i64::from(row.try_get::<i32, _>("ppnRate")?);
    Ok(Some(Package {
        plan: Plan::new(
            row.try_get("name")?,
            row.try_get("groupName")?,
            row.try_get("mikrotikProfileName")?,
        ),
        price: row.try_get::<i32, _>("price")?.into(),
        unit: row.try_get("validityUnit")?,
        value: row.try_get::<i32, _>("validityValue")?.into(),
        tax: row.try_get::<bool, _>("ppnActive")?.then_some(rate),
    }))
}

impl Plan {
    pub(crate) fn new(name: String, group: String, mikrotik: Option<String>) -> Self {
        let mikrotik = [mikrotik.unwrap_or_default(), group.clone(), name.clone()]
            .into_iter()
            .find(|v| !v.is_empty());
        Self {
            name,
            group,
            mikrotik,
        }
    }
}

/// The refusals of the route itself, before anything is looked up.
fn check(body: &Body) -> Result<(), ApiError> {
    let missing = |names: &[&str]| names.iter().any(|name| !body.has(name));
    let message = if missing(&["profileId"]) {
        "Missing required field: profileId"
    } else if !body.has("noPppoeAccount") && missing(&["username", "password"]) {
        "Username dan password wajib diisi untuk akun PPPoE"
    } else if !body.has("pppoeCustomerId") && missing(&["name", "phone"]) {
        "Nama dan No. HP wajib diisi jika tidak menghubungkan ke pelanggan"
    } else if missing(&["idCardPhoto"]) {
        "Foto KTP wajib diupload"
    } else if missing(&["latitude", "longitude"]) {
        "GPS lokasi pelanggan wajib diisi"
    } else {
        return Ok(());
    };
    Err(bad(message))
}

async fn check_installer(pool: &MySqlPool, id: &str) -> Result<(), ApiError> {
    let active: Option<bool> = sqlx::query_scalar("SELECT isActive FROM installers WHERE id = ?")
        .bind(id)
        .fetch_optional(pool)
        .await
        .map_err(failed)?;
    match active {
        Some(true) => Ok(()),
        Some(false) => Err(bad("Instalatur sudah nonaktif, pilih instalatur lain")),
        None => Err(bad("Instalatur tidak ditemukan")),
    }
}

fn owned(value: Option<&str>) -> Option<String> {
    value.map(str::to_owned)
}

/// The optional columns, as sent.
fn optional_columns(
    body: &Body,
    offset: TimeDelta,
) -> Result<Vec<(&'static str, Field)>, ApiError> {
    let mut set = Vec::new();
    for (name, column) in [
        ("email", "email"),
        ("address", "address"),
        ("ipAddress", "ipAddress"),
        ("comment", "comment"),
        ("areaId", "areaId"),
        ("idCardNumber", "idCardNumber"),
        ("idCardPhoto", "idCardPhoto"),
        ("odp", "odp"),
        ("discountNote", "discountNote"),
        ("pppoeCustomerId", "pppoe_customer_id"),
        ("registeredByTechnicianId", "registered_by_technician_id"),
    ] {
        if let Some(value) = given(body, name)? {
            set.push((column, Field::Text(Some(value.to_owned()))));
        }
    }
    set.push((
        "macAddress",
        Field::Text(clean_mac(given(body, "macAddress")?)),
    ));
    for column in ["latitude", "longitude"] {
        let value = body.get(column).map(shown).unwrap_or_default();
        set.push((
            column,
            Field::Real(Some(leading(&value, true).ok_or(FAILED)?)),
        ));
    }
    if let Some(photos) = body.get("installationPhotos").filter(|v| !v.is_null()) {
        set.push(("installationPhotos", Field::Text(Some(photos.to_string()))));
    }
    set.push(("followRoad", Field::Flag(body.has("followRoad"))));
    if body.get("autoIsolationEnabled").is_some() {
        set.push((
            "autoIsolationEnabled",
            Field::Flag(body.has("autoIsolationEnabled")),
        ));
    }
    for (name, column) in [
        ("registeredAt", "createdAt"),
        ("installDate", "installDate"),
    ] {
        if let Some(value) = body.get(name).filter(|v| truthy(v)) {
            set.push((column, Field::Date(date(value, offset, false)?)));
        }
    }
    if let Some(value) = body.get("discount") {
        #[allow(clippy::cast_possible_truncation)]
        let amount = leading(&shown(value), false).map_or(0, |n| n as i64);
        set.push(("discount", Field::Number(Some(amount))));
    }
    if let Some(kind) = given(body, "connectionType")? {
        if !["PPPOE", "STATIC_IP", "HOTSPOT"].contains(&kind) {
            return Err(FAILED);
        }
        set.push(("connectionType", Field::Text(Some(kind.to_owned()))));
    }
    Ok(set)
}

async fn insert(pool: &MySqlPool, set: Vec<(&'static str, Field)>) -> Result<(), sqlx::Error> {
    let mut query = sqlx::QueryBuilder::<MySql>::new("INSERT INTO pppoe_users (");
    let mut names = query.separated(", ");
    for (column, _) in &set {
        names.push(*column);
    }
    query.push(") VALUES (");
    let mut values = query.separated(", ");
    for (_, value) in set {
        match value {
            Field::Text(v) => values.push_bind(v),
            Field::Flag(v) => values.push_bind(v),
            Field::Number(v) => values.push_bind(v),
            Field::Real(v) => values.push_bind(v),
            Field::Date(v) => values.push_bind(v),
        };
    }
    query.push(")");
    query.build().execute(pool).await?;
    Ok(())
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.create"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    check(&body)?;
    let pool = &state.pool;
    let body = &body;

    let technician = given(body, "registeredByTechnicianId")?;
    let mut installer = owned(given(body, "installerId")?);
    if let Some(id) = &installer {
        check_installer(pool, id).await?;
    }

    // The name and phone given win over those of the linked person.
    let mut name = given(body, "name")?.unwrap_or_default().to_owned();
    let mut phone = given(body, "phone")?.unwrap_or_default().to_owned();
    if (name.is_empty() || phone.is_empty())
        && let Some(person) = given(body, "pppoeCustomerId")?
    {
        let row: Option<(String, String)> =
            sqlx::query_as("SELECT name, phone FROM pppoe_customers WHERE id = ?")
                .bind(person)
                .fetch_optional(pool)
                .await
                .map_err(failed)?;
        if let Some((their_name, their_phone)) = row {
            if name.is_empty() {
                name = their_name;
            }
            if phone.is_empty() {
                phone = their_phone;
            }
        }
    }
    if phone.is_empty() {
        "-".clone_into(&mut phone);
    }

    let without_account = body.has("noPppoeAccount");
    let customer_id = new_customer_id(pool).await.map_err(failed)?;
    let username = match given(body, "username")? {
        Some(name) if !without_account => name.to_owned(),
        _ => format!("STATIC-{customer_id}"),
    };
    if name.is_empty() {
        name.clone_from(&username);
    }
    let password = body.get("password").and_then(Value::as_str).ok_or(FAILED)?;
    if exists(
        pool,
        "SELECT 1 FROM pppoe_users WHERE username = ?",
        &username,
    )
    .await
    .map_err(failed)?
    {
        return Err(refused(
            StatusCode::CONFLICT,
            format!("Username \"{username}\" already exists"),
        ));
    }
    let profile = given(body, "profileId")?.ok_or(FAILED)?;
    let Some(package) = package(pool, profile).await.map_err(failed)? else {
        return Err(refused(
            StatusCode::NOT_FOUND,
            "Profile not found not found",
        ));
    };

    let calendar = Calendar {
        days: CompanyClock::new(state.fallback_timezone),
        company: CompanyClock::load(pool, state.fallback_timezone)
            .await
            .map_err(failed)?,
    };
    let now = now_ms();
    let pending = body.has("pendingApproval");
    let terms = Terms::read(body, &package, &calendar, now, {
        !without_account && !password.is_empty() && !pending
    })?;

    let router = given(body, "routerId")?;
    if let Some(router) = router
        && !exists(pool, "SELECT 1 FROM nas WHERE id = ?", router)
            .await
            .map_err(failed)?
    {
        return Err(refused(StatusCode::NOT_FOUND, "Router not found not found"));
    }

    let id = uuid::Uuid::new_v4().to_string();
    let mut set = optional_columns(body, calendar.company.offset())?;
    if installer.is_none()
        && let Some(technician) = technician
    {
        installer = installer_of(pool, technician).await.map_err(failed)?;
    }
    let mode = match body.get("postpaidIsolirMode").and_then(Value::as_str) {
        Some(mode @ ("DUE_DATE" | "PAYMENT_DATE")) => mode.to_owned(),
        _ => sqlx::query_scalar("SELECT postpaidIsolirMode FROM companies LIMIT 1")
            .fetch_optional(pool)
            .await
            .map_err(failed)?
            .unwrap_or_else(|| "DUE_DATE".to_owned()),
    };
    let referral = new_referral_code(pool).await.map_err(failed)?;
    let text = |value: &str| Field::Text(Some(value.to_owned()));
    if !set.iter().any(|(column, _)| *column == "createdAt") {
        set.push(("createdAt", Field::Date(now)));
    }
    set.extend([
        ("id", text(&id)),
        ("username", text(&username)),
        ("customer_id", text(&customer_id)),
        ("password", text(password)),
        ("profileId", text(profile)),
        ("routerId", Field::Text(owned(router))),
        ("name", text(&name)),
        ("phone", text(&phone)),
        ("expiredAt", Field::Date(terms.expires)),
        (
            "status",
            text(if pending {
                "pending_approval"
            } else {
                "active"
            }),
        ),
        ("subscriptionType", text(terms.subscription)),
        ("billingDay", Field::Number(Some(terms.billing_day))),
        ("postpaidIsolirMode", Field::Text(Some(mode))),
        ("referralCode", Field::Text(Some(referral))),
        ("installer_id", Field::Text(installer)),
        (
            "approvalStatus",
            Field::Text(pending.then(|| "pending".to_owned())),
        ),
        ("updatedAt", Field::Date(now)),
    ]);
    insert(pool, set).await.map_err(failed)?;
    // Read before the RADIUS step: the answer shows the row as it was made.
    let mut user = customers::row(pool, &id)
        .await
        .map_err(failed)?
        .ok_or(FAILED)?;

    let address = owned(given(body, "ipAddress")?);
    let mut synced = false;
    if !without_account && !pending {
        let area = match given(body, "areaId")? {
            Some(area) => sqlx::query_scalar("SELECT name FROM pppoe_areas WHERE id = ?")
                .bind(area)
                .fetch_optional(pool)
                .await
                .map_err(failed)?,
            None => None,
        };
        let account = Account {
            id: id.clone(),
            username: username.clone(),
            password: password.to_owned(),
            name: name.clone(),
            phone: phone.clone(),
            email: owned(given(body, "email")?),
            customer_id: Some(customer_id),
            router: owned(router),
            address,
            // The router gets the address as typed, even one not kept with the customer.
            mac: owned(given(body, "macAddress")?),
            connection: given(body, "connectionType")?.unwrap_or("PPPOE").to_owned(),
            expires: Some(terms.expires),
            area,
        };
        let bill = terms.billed.then(|| Bill {
            quote: &terms.quote,
            today: calendar.days.today(Utc::now()),
            due: if terms.quote.deferred {
                first_period::installation_due(now)
            } else {
                terms.expires
            },
        });
        match activate(
            pool,
            &account,
            &package.plan,
            &Origin::Created,
            bill.as_ref(),
        )
        .await
        {
            Ok(()) => synced = true,
            Err(error) => tracing::error!(%error, "new customer not put in RADIUS"),
        }
    } else if without_account
        && !pending
        && let Some(address) = &address
        && let Err(error) = static_rows(pool, &username, address, &package.plan.group, router).await
    {
        tracing::error!(%error, "static address not put in RADIUS");
    }

    let mut metadata = json!({
        "username": username, "profileId": profile, "profileName": package.plan.name,
    });
    if let (Value::Object(map), Some(router)) = (&mut metadata, body.get("routerId")) {
        map.insert("routerId".to_owned(), router.clone());
    }
    log(
        pool,
        &headers,
        &admin,
        "CREATE_PPPOE_USER",
        format!("Created PPPoE user: {username}"),
        metadata,
    )
    .await;
    state.cache.delete(PROFILES_KEY).await;
    if let Some(technician) = technician {
        tell_technician(&state, technician, &name, &username, None).await;
    }
    if let Value::Object(map) = &mut user {
        map.insert("syncedToRadius".to_owned(), json!(synced));
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({ "success": true, "user": user, "radiusSynced": synced })),
    ))
}

/// The billing side of a sign-up.
struct Terms {
    subscription: &'static str,
    billing_day: i64,
    quote: Quote,
    expires: NaiveDateTime,
    /// Whether a first invoice is raised with the account.
    billed: bool,
}

impl Terms {
    fn read(
        body: &Body,
        package: &Package,
        calendar: &Calendar,
        now: NaiveDateTime,
        invoice_follows: bool,
    ) -> Result<Self, ApiError> {
        let subscription = match given(body, "subscriptionType")? {
            Some("PREPAID") => "PREPAID",
            Some("POSTPAID") | None => "POSTPAID",
            Some(_) => return Err(FAILED),
        };
        let prepaid = subscription == "PREPAID";
        let billing_day = if body.has("billingDay") {
            billing_day(body)?
        } else {
            1
        };
        let asked = match body.get("firstInvoice") {
            Some(value) if invoice_follows && !value.is_null() => value.as_str().unwrap_or("full"),
            _ => "none",
        };
        let picked = body.get("expiredAt").filter(|v| prepaid && truthy(v));
        let fee_billed = invoice_follows && (asked != "none" || !prepaid);
        // A past registration date bills from that day.
        let registered = body
            .get("registeredAt")
            .filter(|v| asked != "none" && truthy(v))
            .and_then(|value| {
                let day: String = shown(value).chars().take(10).collect();
                parse_js_date(
                    &Value::String(format!("{day}T12:00:00+07:00")),
                    TimeDelta::zero(),
                )
            });
        let discount = match body.get("discount") {
            Some(Value::Number(n)) => n.as_f64().unwrap_or_default(),
            Some(value) => leading(&shown(value), false).unwrap_or_default(),
            None => 0.0,
        };
        let quote = first_period::sign_up(
            calendar,
            Input {
                prepaid,
                prorate: asked == "prorate" && picked.is_none(),
                activation: registered.map_or(now, |at| at.naive_utc()),
                billing_day,
                price: package.price,
                discount,
                unit: &package.unit,
                value: package.value,
                tax_rate: package.tax,
                installation_fee: if fee_billed {
                    js_round(number(body.get("installationFee"))).max(0)
                } else {
                    0
                },
            },
            now,
        )
        .ok_or(FAILED)?;
        let expires = match picked {
            Some(value) => date(value, calendar.company.offset(), false)?,
            None => quote.expires,
        };
        Ok(Self {
            subscription,
            billing_day,
            expires,
            billed: fee_billed && quote.total > 0,
            quote,
        })
    }
}

/// A customer without a PPPoE account still gets the fixed address and group.
async fn static_rows(
    pool: &MySqlPool,
    username: &str,
    address: &str,
    group: &str,
    router: Option<&str>,
) -> Result<(), sqlx::Error> {
    for (sql, value) in [(ADDRESS_ROW, address), (GROUP_ROW, group)] {
        sqlx::query(sql)
            .bind(username)
            .bind(value)
            .bind(router)
            .execute(pool)
            .await?;
    }
    Ok(())
}

async fn log(
    pool: &MySqlPool,
    headers: &HeaderMap,
    admin: &Admin,
    action: &str,
    description: String,
    metadata: Value,
) {
    audit::record_for(
        pool,
        Some(&admin.id),
        Entry {
            username: Some(admin.username.as_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("Admin"),
            role: Some(&admin.role),
            action,
            description,
            module: "pppoe",
            ip_address: Some(&client_address(headers)),
            metadata: Some(metadata),
        },
    )
    .await;
}

/// `notifyRegisteringTechnician`: how the admin decided, on the technician's phone. Browser push is not in Rust yet.
pub(crate) async fn tell_technician(
    state: &AppState,
    technician: &str,
    name: &str,
    username: &str,
    rejected: Option<&str>,
) {
    let who = if name.is_empty() { username } else { name };
    let message = || {
        let (title, body, tag) = match rejected {
            None => (
                "Pendaftaran Disetujui",
                format!("Pelanggan {who} ({username}) sudah disetujui admin."),
                "technician_registration_approved",
            ),
            Some(reason) => (
                "Pendaftaran Ditolak",
                format!("Pelanggan {who} ({username}) ditolak: {reason}"),
                "technician_registration_rejected",
            ),
        };
        Message {
            title: title.to_owned(),
            body,
            url: Some("/technician".to_owned()),
            tag: Some(tag.to_owned()),
            data: Vec::new(),
        }
    };
    push::send(
        state,
        Audience::Technician(technician.to_owned()),
        message(),
    );
    // A technician who signs in with an admin account has the admin app.
    let admin: Result<Option<String>, sqlx::Error> = sqlx::query_scalar(
        "SELECT a.id FROM technicians t JOIN admin_users a
             ON CONCAT('admin:', a.id) = t.phoneNumber
             OR (t.phoneNumber NOT LIKE 'admin:%' AND t.phoneNumber <> '' AND a.phone = t.phoneNumber
                 AND a.role = 'TECHNICIAN' AND a.isActive = 1)
          WHERE t.id = ? LIMIT 1",
    )
    .bind(technician)
    .fetch_optional(&state.pool)
    .await;
    match admin {
        Ok(Some(admin)) => push::send(state, Audience::Admin(admin), message()),
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "technician's admin account not looked up"),
    }
}

#[derive(Deserialize)]
pub struct Target {
    id: Option<String>,
}

/// Only a super admin who types their own password again may delete a customer.
pub async fn remove(
    State(state): State<Arc<AppState>>,
    Query(target): Query<Target>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.delete"]).await?;
    let pool = &state.pool;
    let id = target
        .id
        .filter(|id| !id.is_empty())
        .ok_or_else(|| bad("User ID is required"))?;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_else(|_| json!({}));
    if body.is_null() {
        return Err(FAILED);
    }
    let Some(typed) = body.get("confirmPassword").filter(|v| truthy(v)) else {
        return Err(bad(
            "Password superadmin wajib diisi untuk menghapus pelanggan.",
        ));
    };
    let own: Option<(String, String)> =
        sqlx::query_as("SELECT role, password FROM admin_users WHERE id = ?")
            .bind(&admin.id)
            .fetch_optional(pool)
            .await
            .map_err(failed)?;
    let (role, hash) = own.ok_or(ApiError::Unauthorized)?;
    if role != "SUPER_ADMIN" {
        return Err(bad("Hanya Super Admin yang dapat menghapus pelanggan."));
    }
    let typed = typed.as_str().ok_or(FAILED)?.to_owned();
    if !crate::portal::check_password(typed, hash).await {
        return Err(bad(
            "Password superadmin yang Anda masukkan salah. Hapus pelanggan dibatalkan.",
        ));
    }

    let username = delete(pool, &id)
        .await
        .map_err(failed)?
        .ok_or_else(|| refused(StatusCode::NOT_FOUND, "User not found not found"))?;
    state.cache.delete(PROFILES_KEY).await;
    log(
        pool,
        &headers,
        &admin,
        "DELETE_PPPOE_USER",
        format!("Deleted PPPoE user: {username}"),
        json!({ "userId": id, "username": username }),
    )
    .await;
    Ok(Json(json!({
        "success": true, "message": "User deleted successfully", "deleted": true, "username": username,
    })))
}

/// Takes the customer away and queues the clean-up on the router. The name, or `None` for an unknown id.
async fn delete(pool: &MySqlPool, id: &str) -> Result<Option<String>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT username, routerId, connectionType, ipAddress, macAddress FROM pppoe_users WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(None);
    };
    let username: String = row.try_get("username")?;
    let connection: String = row.try_get("connectionType")?;
    let router: Option<String> = row.try_get("routerId")?;
    let optional = |name: &str| {
        row.try_get::<Option<String>, _>(name)
            .map(Option::unwrap_or_default)
    };
    let (address, mac) = (optional("ipAddress")?, optional("macAddress")?);

    let now = now_ms();
    let mut tx = pool.begin().await?;
    for sql in [
        "DELETE FROM radcheck WHERE username = ?",
        "DELETE FROM radreply WHERE username = ?",
        "DELETE FROM radusergroup WHERE username = ?",
    ] {
        sqlx::query(sql).bind(&username).execute(&mut *tx).await?;
    }
    sqlx::query("UPDATE radacct SET acctstoptime = ? WHERE username = ? AND acctstoptime IS NULL")
        .bind(now)
        .bind(&username)
        .execute(&mut *tx)
        .await?;
    sqlx::query("DELETE FROM pppoe_users WHERE id = ?")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let kick = json!({ "username": username });
    outbox::enqueue(&mut tx, id, "coa_disconnect", &kick, now).await?;

    let operation = match connection.as_str() {
        "STATIC_IP" => "sync_mikrotik_arp_delete",
        "HOTSPOT" => "sync_mikrotik_hotspot_delete",
        _ => "sync_mikrotik_delete",
    };
    let payload = |router: &str| {
        if connection == "STATIC_IP" {
            json!({ "routerId": router, "ipAddress": address, "macAddress": mac })
        } else {
            json!({ "routerId": router, "username": username })
        }
    };
    if let Some(router) = router.filter(|r| !r.is_empty()) {
        outbox::enqueue(&mut tx, id, operation, &payload(&router), now).await?;
    } else {
        // No router is known, so every active one is asked, and only for a secret Salfanet made itself.
        let routers: Vec<String> = sqlx::query_scalar("SELECT id FROM nas WHERE isActive = 1")
            .fetch_all(&mut *tx)
            .await?;
        for router in routers {
            let mut payload = payload(&router);
            if operation == "sync_mikrotik_delete"
                && let Value::Object(map) = &mut payload
            {
                map.insert("requireCommentPrefix".to_owned(), json!("Salfanet-"));
            }
            let entity = format!("{id}_{router}");
            outbox::enqueue(&mut tx, &entity, operation, &payload, now).await?;
        }
    }
    tx.commit().await?;
    Ok(Some(username))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_as_javascript_reads_them() {
        assert_eq!(number(Some(&json!("150000"))), 150_000.0);
        assert_eq!(number(Some(&json!("150rb"))), 0.0);
        assert_eq!(number(Some(&json!(""))), 0.0);
        assert_eq!(number(None), 0.0);
    }

    #[test]
    fn the_router_profile_falls_back_to_the_group_and_the_name() {
        let plan = |mikrotik: Option<&str>, group: &str| {
            Plan::new(
                "Paket".to_owned(),
                group.to_owned(),
                mikrotik.map(str::to_owned),
            )
            .mikrotik
        };
        assert_eq!(plan(Some("mt"), "grp").as_deref(), Some("mt"));
        assert_eq!(plan(Some(""), "grp").as_deref(), Some("grp"));
        assert_eq!(plan(None, "").as_deref(), Some("Paket"));
    }
}

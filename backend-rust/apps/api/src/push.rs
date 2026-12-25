//! Telling people that something happened: the rows behind the bells, and the push to their phones.
//!
//! The rows are always written. The phone push leaves only with `RUST_PUSH_ENABLED=true` and a Firebase service
//! account, on its own task, so no request waits for Google. Nothing here can fail its caller. Browser push (VAPID)
//! is not in Rust yet.

use std::collections::{HashMap, hash_map::Entry};

use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use salfanet_auth::Permissions;
use salfanet_domain::period::CompanyClock;
use salfanet_integrations::fcm::{self, Device};
use salfanet_platform::time::now_utc_ms;
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, mysql::MySqlRow};

use crate::{AppState, collector::iso, collector_pay::text, collector_users::thousands};

/// `PushNotificationPayload`, as far as the phone apps use it.
pub(crate) struct Message {
    pub title: String,
    pub body: String,
    pub url: Option<String>,
    pub tag: Option<String>,
    pub data: Vec<(String, String)>,
}

pub(crate) enum Audience {
    Customer(String),
    /// Every active admin who may see the bell.
    Admins,
    /// One admin account.
    Admin(String),
    Collector(String),
    Technician(String),
    AllTechnicians,
    /// A voucher agent.
    Agent(String),
}

impl Audience {
    /// Where the app's devices are registered.
    const fn table(&self) -> &'static str {
        match self {
            Self::Customer(_) => "customer_push_tokens",
            Self::Admins | Self::Admin(_) => "admin_push_tokens",
            Self::Collector(_) => "collector_push_tokens",
            Self::Technician(_) | Self::AllTechnicians => "technician_push_tokens",
            Self::Agent(_) => "agent_push_tokens",
        }
    }

    /// The name of the app, in its Android notification channel and its addresses.
    const fn app(&self) -> &'static str {
        match self {
            Self::Customer(_) => "customer",
            Self::Admins | Self::Admin(_) => "admin",
            Self::Collector(_) => "collector",
            Self::Technician(_) | Self::AllTechnicians => "technician",
            Self::Agent(_) => "agent",
        }
    }

    /// Where a tap goes when the message names no address.
    const fn home(&self) -> &'static str {
        match self {
            Self::Customer(_) => "/customer",
            Self::Admins | Self::Admin(_) => "/admin",
            Self::Collector(_) => "/collector/dashboard",
            Self::Technician(_) | Self::AllTechnicians => "/technician/dashboard",
            Self::Agent(_) => "/agent/dashboard",
        }
    }

    async fn devices(&self, pool: &MySqlPool) -> Result<Vec<Device>, sqlx::Error> {
        let query = match self {
            Self::Customer(id) => {
                sqlx::query("SELECT id, token FROM customer_push_tokens WHERE userId = ?").bind(id)
            }
            Self::Collector(id) => {
                sqlx::query("SELECT id, token FROM collector_push_tokens WHERE collectorId = ?")
                    .bind(id)
            }
            Self::Technician(id) => {
                sqlx::query("SELECT id, token FROM technician_push_tokens WHERE technicianId = ?")
                    .bind(id)
            }
            Self::Admin(id) => {
                sqlx::query("SELECT id, token FROM admin_push_tokens WHERE adminId = ?").bind(id)
            }
            Self::AllTechnicians => sqlx::query("SELECT id, token FROM technician_push_tokens"),
            Self::Agent(id) => {
                sqlx::query("SELECT id, token FROM agent_push_tokens WHERE agentId = ?").bind(id)
            }
            Self::Admins => sqlx::query(
                "SELECT t.id, t.token, t.adminId FROM admin_push_tokens t
                   JOIN admin_users a ON a.id = t.adminId WHERE a.isActive = 1",
            ),
        };
        let mut rows = query.fetch_all(pool).await?;
        if matches!(self, Self::Admins) {
            let mut allowed = HashMap::new();
            for row in &rows {
                let admin = text(row, "adminId").unwrap_or_default();
                if let Entry::Vacant(entry) = allowed.entry(admin) {
                    // An account that cannot be checked gets nothing.
                    let may = Permissions::of_user(pool, entry.key())
                        .await
                        .ok()
                        .flatten()
                        .is_some_and(|p| p.allows("notifications.view"));
                    entry.insert(may);
                }
            }
            rows.retain(|row| {
                text(row, "adminId").is_some_and(|id| allowed.get(&id) == Some(&true))
            });
        }
        rows.iter()
            .map(|row| {
                Ok(Device {
                    id: row.try_get("id")?,
                    token: row.try_get("token")?,
                })
            })
            .collect()
    }
}

/// `toFcmData`: the address first, then the tag; the message's own data wins over both.
fn data_of(message: &Message, home: &str) -> Vec<(String, String)> {
    let url = message.url.as_deref().map(str::trim);
    let mut data = vec![(
        "url".to_owned(),
        url.filter(|u| !u.is_empty())
            // An empty address means the customer app's start page, whichever app it is.
            .unwrap_or(if url.is_some() { "/customer" } else { home })
            .to_owned(),
    )];
    if let Some(tag) = message.tag.as_ref().filter(|t| !t.is_empty()) {
        data.push(("tag".to_owned(), tag.clone()));
    }
    for (key, value) in &message.data {
        match data.iter_mut().find(|(k, _)| k == key) {
            Some(entry) => entry.1.clone_from(value),
            None => data.push((key.clone(), value.clone())),
        }
    }
    data
}

/// Sends to the phones of `audience` in the background.
pub(crate) fn send(state: &AppState, audience: Audience, message: Message) {
    let Some(client) = state.push.clone() else {
        return;
    };
    let pool = state.pool.clone();
    tokio::spawn(async move {
        let table = audience.table();
        let devices = match audience.devices(&pool).await {
            Ok(devices) => devices,
            Err(error) => {
                tracing::error!(%error, table, "could not read the push tokens");
                return;
            }
        };
        let message = fcm::Message {
            data: data_of(&message, audience.home()),
            title: message.title,
            body: message.body,
            channel: format!("salfanet_{}_v2", audience.app()),
        };
        let outcome = client.send(devices, &message).await;
        if outcome.failed > 0 {
            tracing::warn!(
                table,
                sent = outcome.sent,
                failed = outcome.failed,
                "some pushes failed"
            );
        }
        if outcome.stale.is_empty() {
            return;
        }
        let mut query = QueryBuilder::<MySql>::new("DELETE FROM ");
        query.push(table).push(" WHERE id IN (");
        let mut ids = query.separated(", ");
        for id in outcome.stale {
            ids.push_bind(id);
        }
        query.push(")");
        if let Err(error) = query.build().execute(&pool).await {
            tracing::warn!(%error, table, "could not remove dead push tokens");
        }
    });
}

/// `createAdminNotification`: the row for the admin bell, and the admin app.
pub(crate) async fn notify_admins(
    state: &AppState,
    kind: &str,
    title: &str,
    message: &str,
    link: &str,
) {
    let id = uuid::Uuid::new_v4().to_string();
    let stored = sqlx::query(
        "INSERT INTO notifications (id, type, title, message, link, isRead, createdAt) VALUES (?, ?, ?, ?, ?, 0, ?)",
    )
    .bind(&id)
    .bind(kind)
    .bind(title)
    .bind(message)
    .bind(link)
    .bind(now_utc_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the admin notification");
        return;
    }
    send(
        state,
        Audience::Admins,
        Message {
            title: title.to_owned(),
            body: message.to_owned(),
            url: None,
            tag: Some(kind.to_owned()),
            data: vec![
                ("type".to_owned(), kind.to_owned()),
                ("notificationId".to_owned(), id),
                ("link".to_owned(), link.to_owned()),
            ],
        },
    );
}

fn clip(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// `notifyCollector`: the row for the collector's bell, and the collector app.
pub(crate) async fn notify(
    state: &AppState,
    collector_id: &str,
    kind: &str,
    title: &str,
    message: &str,
    link: &str,
) {
    let stored = sqlx::query(
        "INSERT INTO collector_notifications (id, collectorId, type, title, message, link, createdAt)
         VALUES (?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(collector_id)
    .bind(clip(kind, 40))
    .bind(clip(title, 160))
    .bind(clip(message, 500))
    .bind(clip(link, 200))
    .bind(now_utc_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the collector notification");
        return;
    }
    send(
        state,
        Audience::Collector(collector_id.to_owned()),
        Message {
            title: title.to_owned(),
            body: message.to_owned(),
            url: Some(link.to_owned()),
            tag: Some(format!("collector-{kind}")),
            data: Vec::new(),
        },
    );
}

/// `notifyOntTaskAssignees` for a cancelled task: the technician and the collector it was given to.
pub(crate) async fn ont_task_cancelled(state: &AppState, task: &MySqlRow, message: &str) {
    const KIND: &str = "ont-task-cancelled";
    const TITLE: &str = "Tugas Cabut ONT Dibatalkan";
    let assigned = |name: &str| text(task, name).filter(|v| !v.is_empty());
    if let Some(technician) = assigned("assigned_technician_id") {
        send(
            state,
            Audience::Technician(technician),
            Message {
                title: TITLE.to_owned(),
                body: message.to_owned(),
                url: Some("/technician/ont-removal-tasks".to_owned()),
                tag: Some(KIND.to_owned()),
                data: Vec::new(),
            },
        );
    }
    if let Some(collector) = assigned("assigned_collector_id") {
        notify(state, &collector, KIND, TITLE, message, "/collector/ont").await;
    }
}

/// `createAgentNotificationAndPush`: the row behind the agent's bell, and the phones.
pub(crate) async fn agent(state: &AppState, id: &str, kind: &str, title: &str, message: &str) {
    let stored = sqlx::query(
        "INSERT INTO agent_notifications (id, agentId, type, title, message, createdAt) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(id)
    .bind(kind)
    .bind(title)
    .bind(message)
    .bind(now_utc_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the agent's notification");
    }
    send(
        state,
        Audience::Agent(id.to_owned()),
        Message {
            title: title.to_owned(),
            body: message.to_owned(),
            url: None,
            tag: Some(kind.to_owned()),
            data: vec![pair("type", kind)],
        },
    );
}

struct Recipient {
    name: String,
    address: Option<String>,
}

async fn recipient(state: &AppState, user_id: &str) -> Option<Recipient> {
    let row = sqlx::query("SELECT name, username, address FROM pppoe_users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&state.pool)
        .await
        .inspect_err(|error| tracing::warn!(%error, "could not read the customer to notify"))
        .ok()??;
    let filled = |name: &str| text(&row, name).filter(|v| !v.is_empty());
    Some(Recipient {
        name: filled("name")
            .or_else(|| filled("username"))
            .unwrap_or_default(),
        address: filled("address"),
    })
}

/// `sendWebPushToUser`: a copy for apps that poll because the server has no Firebase, and the phones.
async fn to_customer(state: &AppState, user_id: &str, message: Message) {
    let stored = sqlx::query(
        "INSERT INTO customer_app_notices (id, userId, title, body, url, createdAt) VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(user_id)
    .bind(clip(&message.title, 255))
    .bind(&message.body)
    .bind(
        message
            .url
            .as_deref()
            .filter(|u| !u.is_empty())
            .map(|u| clip(u, 500)),
    )
    .bind(now_utc_ms())
    .execute(&state.pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the customer notice");
    }
    send(state, Audience::Customer(user_id.to_owned()), message);
}

fn pair(key: &str, value: impl Into<String>) -> (String, String) {
    (key.to_owned(), value.into())
}

/// `pushToCustomer`: a plain message.
pub(crate) async fn customer_info(state: &AppState, user_id: &str, title: &str, body: &str) {
    let Some(who) = recipient(state, user_id).await else {
        return;
    };
    let mut data = vec![pair("type", "info")];
    if !who.name.is_empty() {
        data.push(pair("customerName", who.name));
    }
    if let Some(address) = who.address {
        data.push(pair("customerAddress", address));
    }
    let message = Message {
        title: title.to_owned(),
        body: body.to_owned(),
        url: None,
        tag: Some("info".to_owned()),
        data,
    };
    to_customer(state, user_id, message).await;
}

/// The `isolation-notice` template: the browser copy and the customer app.
pub(crate) async fn isolation_notice(
    state: &AppState,
    user_id: &str,
    company: &str,
    company_phone: &str,
) {
    const LINK: &str = "/(tabs)/invoices";
    let Some(who) = recipient(state, user_id).await else {
        return;
    };
    let username: String = sqlx::query_scalar("SELECT username FROM pppoe_users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let name = Some(who.name.clone())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Pelanggan".to_owned());
    let handle = if username.is_empty() {
        String::new()
    } else {
        format!(" (@{username})")
    };
    let address = who
        .address
        .as_deref()
        .map(|a| format!("\n📍 Alamat: {a}"))
        .unwrap_or_default();
    let footer = if company_phone.is_empty() {
        format!("\n{company}")
    } else {
        format!("\n{company} ☎️ {company_phone}")
    };
    let body = format!(
        "Halo {name}{handle},\n\nLayanan internet Anda telah diisolir karena ada tagihan yang belum dibayar.{address}\n\nSilakan segera lakukan pembayaran untuk mengaktifkan kembali layanan Anda.{footer}"
    );
    let mut data = vec![pair("type", "isolation-notice")];
    if !who.name.is_empty() {
        data.push(pair("customerName", who.name));
    }
    if let Some(address) = who.address {
        data.push(pair("customerAddress", address));
    }
    if !username.is_empty() {
        data.push(pair("username", username));
    }
    data.push(pair("link", LINK));
    let message = Message {
        title: "🔒 Layanan Diisolir".to_owned(),
        body,
        url: Some(LINK.to_owned()),
        tag: Some("isolation-notice".to_owned()),
        data,
    };
    to_customer(state, user_id, message).await;
}

/// A bill that has just been raised.
pub(crate) struct Billed<'a> {
    pub invoice: &'a str,
    pub amount: i64,
    pub plan: Option<String>,
    pub due: NaiveDateTime,
}

/// The `invoice-created` template.
pub(crate) async fn invoice_created(
    state: &AppState,
    user_id: &str,
    bill: Billed<'_>,
    clock: &CompanyClock,
) {
    const LINK: &str = "/(tabs)/invoices";
    let Some(who) = recipient(state, user_id).await else {
        return;
    };
    let name = if who.name.is_empty() {
        "Pelanggan"
    } else {
        &who.name
    };
    let amount = if bill.amount == 0 {
        String::new()
    } else {
        format!("Rp {}", thousands(bill.amount))
    };
    let plan = bill.plan.filter(|v| !v.is_empty());
    let plan_line = plan
        .as_deref()
        .map(|p| format!("\n📦 Paket: {p}"))
        .unwrap_or_default();
    // The template ends with a line for the company, which this caller leaves empty.
    let body = format!(
        "Halo {name},\n\nTagihan baru untuk layanan internet Anda sudah terbit.\n\n🧾 No. Invoice: {}{plan_line}\n💰 Jumlah: {amount}\n📅 Jatuh Tempo: {}\n\nBayar sebelum jatuh tempo agar layanan tidak terganggu.\n",
        bill.invoice,
        short_date(clock, bill.due),
    );
    let mut data = vec![
        pair("type", "invoice-created"),
        pair("invoiceNumber", bill.invoice),
    ];
    if bill.amount != 0 {
        data.push(pair("amount", bill.amount.to_string()));
    }
    if let Some(due) = iso(Some(bill.due)).as_str() {
        data.push(pair("dueDate", due));
    }
    if !who.name.is_empty() {
        data.push(pair("customerName", who.name.clone()));
    }
    if let Some(address) = who.address.clone() {
        data.push(pair("customerAddress", address));
    }
    if let Some(plan) = plan {
        data.push(pair("profileName", plan));
    }
    data.push(pair("link", LINK));
    let message = Message {
        title: format!("🧾 Tagihan Baru - {}", bill.invoice),
        body,
        url: Some(LINK.to_owned()),
        tag: Some("invoice-created".to_owned()),
        data,
    };
    to_customer(state, user_id, message).await;
}

/// An unpaid bill on one of its reminder days.
pub(crate) struct Reminder<'a> {
    pub name: String,
    pub invoice: &'a str,
    pub amount: i64,
    pub plan: Option<String>,
    pub due: NaiveDateTime,
    pub days_overdue: i64,
    pub company: &'a str,
    pub company_phone: &'a str,
}

/// The `invoice-reminder` and `invoice-overdue` templates.
pub(crate) async fn invoice_reminder(
    state: &AppState,
    user_id: &str,
    bill: Reminder<'_>,
    clock: &CompanyClock,
) {
    const LINK: &str = "/(tabs)/invoices";
    let Some(who) = recipient(state, user_id).await else {
        return;
    };
    let late = bill.days_overdue > 0;
    let kind = if late {
        "invoice-overdue"
    } else {
        "invoice-reminder"
    };
    let amount = if bill.amount == 0 {
        String::new()
    } else {
        format!("Rp {}", thousands(bill.amount))
    };
    let due = short_date(clock, bill.due);
    let plan = bill.plan.filter(|v| !v.is_empty());
    let address = who
        .address
        .as_deref()
        .map(|a| format!("\n📍 Alamat: {a}"))
        .unwrap_or_default();
    let footer = if bill.company_phone.is_empty() {
        format!("\n{}", bill.company)
    } else {
        format!("\n{} ☎️ {}", bill.company, bill.company_phone)
    };
    let (name, invoice) = (&bill.name, bill.invoice);
    let (title, body) = if late {
        (
            format!("⚠️ Tagihan Jatuh Tempo - {invoice}"),
            format!(
                "Halo {name},\n\nTagihan Anda telah melewati jatuh tempo.\n\n📋 Detail Invoice:\n🧾 No. Invoice: {invoice}{address}\n💰 Jumlah: {amount}\n📅 Jatuh Tempo: {due}\n⏱️ Terlambat: {} hari\n\nMohon segera lakukan pembayaran untuk menghindari isolir layanan.{footer}",
                bill.days_overdue
            ),
        )
    } else {
        (
            format!("⏰ Pengingat Pembayaran - {invoice}"),
            format!(
                "Halo {name},\n\nIni adalah pengingat untuk tagihan Anda yang akan segera jatuh tempo.\n\n📋 Detail Invoice:\n🧾 No. Invoice: {invoice}\n📦 Paket: {}{address}\n💰 Jumlah: {amount}\n📅 Jatuh Tempo: {due}\n\nSegera lakukan pembayaran agar layanan internet Anda tidak terganggu.{footer}",
                plan.as_deref().unwrap_or_default()
            ),
        )
    };
    let mut data = vec![pair("type", kind), pair("invoiceNumber", invoice)];
    if bill.amount != 0 {
        data.push(pair("amount", bill.amount.to_string()));
    }
    if let Some(due) = iso(Some(bill.due)).as_str() {
        data.push(pair("dueDate", due));
    }
    data.push(pair("customerName", bill.name.clone()));
    if let Some(address) = who.address.clone() {
        data.push(pair("customerAddress", address));
    }
    if let Some(plan) = plan {
        data.push(pair("profileName", plan));
    }
    data.push(pair("link", LINK));
    let message = Message {
        title,
        body,
        url: Some(LINK.to_owned()),
        tag: Some(kind.to_owned()),
        data,
    };
    to_customer(state, user_id, message).await;
}

/// A period that has just been paid from the balance.
pub(crate) struct Renewal<'a> {
    pub amount: i64,
    pub plan: &'a str,
    pub balance: i64,
    pub expires: NaiveDateTime,
    pub company: &'a str,
    pub company_phone: &'a str,
}

/// The `auto-renewal-success` template.
pub(crate) async fn auto_renewal(
    state: &AppState,
    user_id: &str,
    renewal: Renewal<'_>,
    clock: &CompanyClock,
) {
    const LINK: &str = "/(tabs)";
    let Some(who) = recipient(state, user_id).await else {
        return;
    };
    let username: String = sqlx::query_scalar("SELECT username FROM pppoe_users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let name = if who.name.is_empty() {
        "Pelanggan"
    } else {
        &who.name
    };
    let amount = if renewal.amount == 0 {
        String::new()
    } else {
        format!("Rp {}", thousands(renewal.amount))
    };
    let address = who
        .address
        .as_deref()
        .map(|a| format!("\n📍 Alamat: {a}"))
        .unwrap_or_default();
    let footer = if renewal.company_phone.is_empty() {
        format!("\n{}", renewal.company)
    } else {
        format!("\n{} ☎️ {}", renewal.company, renewal.company_phone)
    };
    let body = format!(
        "Halo {name},\n\nPaket {} Anda telah diperpanjang otomatis.\n\n📋 Detail:\n💰 Biaya: {amount}\n💳 Sisa Saldo: Rp {}\n📅 Aktif hingga: {}{address}\n\nTerima kasih telah menggunakan layanan kami!{footer}",
        renewal.plan,
        thousands(renewal.balance),
        short_date(clock, renewal.expires),
    );
    let mut data = vec![pair("type", "auto-renewal-success")];
    if renewal.amount != 0 {
        data.push(pair("amount", renewal.amount.to_string()));
    }
    if let Some(expires) = iso(Some(renewal.expires)).as_str() {
        data.push(pair("expiredDate", expires));
    }
    if !who.name.is_empty() {
        data.push(pair("customerName", who.name.clone()));
    }
    if let Some(address) = who.address.clone() {
        data.push(pair("customerAddress", address));
    }
    if !renewal.plan.is_empty() {
        data.push(pair("profileName", renewal.plan));
    }
    if !username.is_empty() {
        data.push(pair("username", username));
    }
    data.push(pair("newBalance", renewal.balance.to_string()));
    data.push(pair("link", LINK));
    let message = Message {
        title: "🔄 Perpanjangan Otomatis Berhasil".to_owned(),
        body,
        url: Some(LINK.to_owned()),
        tag: Some("auto-renewal-success".to_owned()),
        data,
    };
    to_customer(state, user_id, message).await;
}

/// A bill that has just been paid.
pub(crate) struct Settled<'a> {
    pub invoice: &'a str,
    pub amount: i64,
    pub plan: Option<&'a str>,
    pub expires: Option<NaiveDateTime>,
    /// The name and phone the message is signed with; the collector route leaves that line empty.
    pub company: Option<(&'a str, &'a str)>,
}

/// `formatDate` of the push templates: `5 Des 2026`, in company time.
fn short_date(clock: &CompanyClock, at: NaiveDateTime) -> String {
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agt", "Sep", "Okt", "Nov", "Des",
    ];
    let day = clock.today(DateTime::from_naive_utc_and_offset(at, Utc));
    let month = MONTHS.get(day.month0() as usize).copied().unwrap_or("");
    format!("{} {month} {}", day.day(), day.year())
}

/// The `payment-rejected` template: a transfer the admin did not accept.
pub(crate) async fn payment_rejected(
    state: &AppState,
    user_id: &str,
    invoice: &str,
    amount: i64,
    reason: &str,
    (company, phone): (&str, &str),
) {
    const LINK: &str = "/(tabs)/invoices";
    let Some(who) = recipient(state, user_id).await else {
        return;
    };
    let name = if who.name.is_empty() {
        "Pelanggan"
    } else {
        &who.name
    };
    let sum = if amount == 0 {
        String::new()
    } else {
        format!(" sebesar Rp {}", thousands(amount))
    };
    let footer = if phone.is_empty() {
        format!("\n{company}")
    } else {
        format!("\n{company} ☎️ {phone}")
    };
    let body = format!(
        "Halo {name},\n\nPembayaran Anda untuk invoice {invoice}{sum} telah ditolak.\n\nAlasan: {reason}\n\nSilakan upload ulang bukti pembayaran yang valid atau hubungi admin untuk bantuan.{footer}"
    );
    let mut data = vec![
        pair("type", "payment-rejected"),
        pair("invoiceNumber", invoice),
    ];
    if amount != 0 {
        data.push(pair("amount", amount.to_string()));
    }
    if !who.name.is_empty() {
        data.push(pair("customerName", who.name.clone()));
    }
    if let Some(address) = who.address.clone() {
        data.push(pair("customerAddress", address));
    }
    data.push(pair("link", LINK));
    let message = Message {
        title: format!("❌ Pembayaran Ditolak - {invoice}"),
        body,
        url: Some(LINK.to_owned()),
        tag: Some("payment-rejected".to_owned()),
        data,
    };
    to_customer(state, user_id, message).await;
}

/// The `payment-success` template.
pub(crate) async fn payment_success(
    state: &AppState,
    user_id: &str,
    paid: &Settled<'_>,
    clock: &CompanyClock,
) {
    const LINK: &str = "/(tabs)/invoices";
    let Some(who) = recipient(state, user_id).await else {
        return;
    };
    let username: String = sqlx::query_scalar("SELECT username FROM pppoe_users WHERE id = ?")
        .bind(user_id)
        .fetch_optional(&state.pool)
        .await
        .ok()
        .flatten()
        .unwrap_or_default();
    let amount = if paid.amount == 0 {
        String::new()
    } else {
        format!("Rp {}", thousands(paid.amount))
    };
    let line = |label: &str, value: &str| {
        if value.is_empty() {
            String::new()
        } else {
            format!("\n{label}: {value}")
        }
    };
    let expires = paid
        .expires
        .map_or_else(String::new, |at| short_date(clock, at));
    let name = if who.name.is_empty() {
        "Pelanggan"
    } else {
        &who.name
    };
    let footer = match paid.company {
        Some((company, phone)) if !phone.is_empty() => format!("\n{company} ☎️ {phone}"),
        Some((company, _)) => format!("\n{company}"),
        None => "\n".to_owned(),
    };
    let body = format!(
        "Halo {name},\n\nTerima kasih! Pembayaran Anda telah berhasil dikonfirmasi.\n\n📋 Detail Pembayaran:\n📌 Invoice: {}\n💰 Jumlah: {amount}{}{}{}\n\n🎉 Akun Anda sekarang aktif. Terima kasih!{footer}",
        paid.invoice,
        line("👤 Username", &username),
        line("📍 Alamat", who.address.as_deref().unwrap_or_default()),
        line("📅 Aktif hingga", &expires),
    );
    let mut data = vec![pair("type", "payment-success")];
    let mut add = |key: &str, value: Option<String>| {
        if let Some(value) = value.filter(|v| !v.is_empty()) {
            data.push(pair(key, value));
        }
    };
    add("invoiceNumber", Some(paid.invoice.to_owned()));
    add(
        "amount",
        (paid.amount != 0).then(|| paid.amount.to_string()),
    );
    add("expiredDate", iso(paid.expires).as_str().map(str::to_owned));
    add("customerName", Some(who.name.clone()));
    add("customerAddress", who.address.clone());
    add("profileName", paid.plan.map(str::to_owned));
    add("username", Some(username.clone()));
    add("link", Some(LINK.to_owned()));
    let message = Message {
        title: format!("✅ Pembayaran Berhasil - {}", paid.invoice),
        body,
        url: Some(LINK.to_owned()),
        tag: Some("payment-success".to_owned()),
        data,
    };
    to_customer(state, user_id, message).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn data_starts_with_the_address_and_own_data_wins() {
        let message = |url: Option<&str>, data| Message {
            title: String::new(),
            body: String::new(),
            url: url.map(str::to_owned),
            tag: Some("t".to_owned()),
            data,
        };
        assert_eq!(
            data_of(&message(None, vec![pair("link", "/x")]), "/admin"),
            [pair("url", "/admin"), pair("tag", "t"), pair("link", "/x")]
        );
        assert_eq!(
            data_of(&message(Some(" /a "), vec![pair("tag", "own")]), "/admin"),
            [pair("url", "/a"), pair("tag", "own")]
        );
    }
}

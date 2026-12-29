//! `runAutoIsolir`: cuts off the customers whose time has run out (prepaid) or who have an overdue bill
//! (postpaid), in the database, on RADIUS and on the router, and tells them.
//!
//! Not in Rust yet: the isolation e-mail and the browser push.

use chrono::{DateTime, Datelike, Duration, NaiveDateTime, Utc};
use salfanet_integrations::mikrotik::{Endpoint, access};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState, collector_pay::text, collector_setoran::now_ms, collector_users::thousands, push,
    router_access, whatsapp,
};

pub(crate) struct Outcome {
    pub isolated: usize,
    pub total: usize,
    pub errors: Vec<String>,
}

impl Outcome {
    pub(crate) fn json(&self) -> Value {
        json!({ "isolated": self.isolated, "total": self.total, "errors": self.errors })
    }
}

struct Subscriber {
    id: String,
    username: String,
    password: String,
    connection: String,
    /// The id of the router's row, when the customer has one that exists.
    router: Option<String>,
    /// The router authenticates by itself.
    local: bool,
}

const COLUMNS: &str =
    "u.id, u.username, u.password, u.connectionType, u.expiredAt, u.postpaidIsolirMode,
    r.id AS router_id, r.authMode";

fn subscriber(row: &MySqlRow) -> Subscriber {
    let router = text(row, "router_id");
    let mode = text(row, "authMode").unwrap_or_default();
    Subscriber {
        id: text(row, "id").unwrap_or_default(),
        username: text(row, "username").unwrap_or_default(),
        password: text(row, "password").unwrap_or_default(),
        connection: text(row, "connectionType").unwrap_or_else(|| "PPPOE".to_owned()),
        local: router.is_some() && (mode.is_empty() || mode == "local"),
        router,
    }
}

/// `postpaidShouldIsolate`: on `PAYMENT_DATE` the last payment protects the customer until their date, but only
/// for one bill.
fn postpaid_is_due(
    mode: &str,
    expires: Option<NaiveDateTime>,
    overdue: i64,
    cutoff: NaiveDateTime,
) -> bool {
    match expires {
        Some(expires) if mode == "PAYMENT_DATE" && overdue == 1 => expires < cutoff,
        _ => overdue > 0,
    }
}

async fn due(pool: &MySqlPool, cutoff: NaiveDateTime) -> Result<Vec<Subscriber>, sqlx::Error> {
    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(COLUMNS).push(
        " FROM pppoe_users u LEFT JOIN nas r ON r.id = u.routerId
          WHERE u.status = 'active' AND u.autoIsolationEnabled = 1 AND u.subscriptionType = 'PREPAID'
            AND u.expiredAt < ",
    );
    query.push_bind(cutoff);
    let mut due: Vec<Subscriber> = query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(subscriber)
        .collect();

    let mut query = sqlx::QueryBuilder::new("SELECT ");
    query.push(COLUMNS).push(
        ", (SELECT COUNT(*) FROM invoices i WHERE i.userId = u.id AND i.status = 'OVERDUE' AND i.dueDate < ",
    );
    query.push_bind(cutoff);
    query.push(
        ") AS overdue FROM pppoe_users u LEFT JOIN nas r ON r.id = u.routerId
          WHERE u.status = 'active' AND u.autoIsolationEnabled = 1 AND u.subscriptionType = 'POSTPAID'",
    );
    for row in query.build().fetch_all(pool).await? {
        let overdue: i64 = row.try_get("overdue")?;
        let mode = text(&row, "postpaidIsolirMode").unwrap_or_default();
        let expires: Option<NaiveDateTime> = row.try_get("expiredAt")?;
        if postpaid_is_due(&mode, expires, overdue, cutoff) {
            due.push(subscriber(&row));
        }
    }
    Ok(due)
}

pub(crate) async fn run(state: &AppState) -> Result<Outcome, sqlx::Error> {
    let company = sqlx::query("SELECT isolationEnabled, gracePeriodDays FROM companies LIMIT 1")
        .fetch_optional(&state.pool)
        .await?;
    let mut outcome = Outcome {
        isolated: 0,
        total: 0,
        errors: Vec::new(),
    };
    let mut grace = 0_i32;
    if let Some(company) = company {
        if company.try_get::<Option<bool>, _>("isolationEnabled")? == Some(false) {
            return Ok(outcome);
        }
        grace = company
            .try_get::<Option<i32>, _>("gracePeriodDays")?
            .unwrap_or(0);
    }
    let subscribers = due(&state.pool, now_ms() - Duration::days(grace.into())).await?;
    outcome.total = subscribers.len();

    for subscriber in subscribers {
        match isolate(state, &subscriber).await {
            Ok(true) => outcome.isolated += 1,
            Ok(false) => {}
            Err(error) => {
                tracing::error!(%error, username = %subscriber.username, "customer not isolated");
                outcome
                    .errors
                    .push(format!("{}: {error}", subscriber.username));
            }
        }
    }
    Ok(outcome)
}

/// `false` when someone else isolated the customer first.
async fn isolate(state: &AppState, who: &Subscriber) -> Result<bool, sqlx::Error> {
    let taken = sqlx::query(
        "UPDATE pppoe_users SET status = 'isolated', updatedAt = ? WHERE id = ? AND status = 'active'",
    )
    .bind(now_ms())
    .bind(&who.id)
    .execute(&state.pool)
    .await?;
    if taken.rows_affected() == 0 {
        return Ok(false);
    }
    move_to_isolir(&state.pool, who).await?;
    if let Err(error) = block_address(&state.pool, &who.username).await {
        tracing::warn!(%error, username = %who.username, "session address not blocked");
    }
    if let Some(router) = who.router.as_deref().filter(|_| who.local) {
        match router_access::endpoint(&state.pool, router).await {
            Ok(Some(endpoint)) => on_router(&endpoint, who).await,
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "router of the customer not read"),
        }
    }
    router_access::disconnect(state, &who.username).await;
    if let Err(error) = notify(state, &who.id).await {
        tracing::warn!(%error, username = %who.username, "isolation notice not sent");
    }
    Ok(true)
}

/// The password stays: the customer still signs in, but into the `isolir` group and without their fixed address.
async fn move_to_isolir(pool: &MySqlPool, who: &Subscriber) -> Result<(), sqlx::Error> {
    let nas = who.router.as_deref();
    let mut transaction = pool.begin().await?;
    sqlx::query(
        "DELETE FROM radcheck WHERE username = ? AND attribute = 'Auth-Type' AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&who.username)
    .bind(nas)
    .bind(nas)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
         VALUES (?, 'Cleartext-Password', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
    )
    .bind(&who.username)
    .bind(&who.password)
    .bind(nas)
    .bind(&who.password)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&who.username)
    .bind(nas)
    .bind(nas)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, 'isolir', 1, ?)",
    )
    .bind(&who.username)
    .bind(nas)
    .execute(&mut *transaction)
    .await?;
    sqlx::query(
        "DELETE FROM radreply WHERE username = ? AND attribute = 'Framed-IP-Address' AND (? IS NULL OR nas_identifier = ?)",
    )
    .bind(&who.username)
    .bind(nas)
    .bind(nas)
    .execute(&mut *transaction)
    .await?;
    transaction.commit().await
}

/// `addToMikrotikAddressList`: the address of the running session goes on the firewall list `isolir`, which cuts
/// the internet before the customer reconnects.
async fn block_address(pool: &MySqlPool, username: &str) -> Result<(), sqlx::Error> {
    let session = sqlx::query(
        "SELECT framedipaddress, nasipaddress FROM radacct WHERE username = ? AND acctstoptime IS NULL LIMIT 1",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    let Some(session) = session else {
        return Ok(());
    };
    let address: String = session.try_get("framedipaddress")?;
    if address.is_empty() || address == "0.0.0.0" {
        return Ok(());
    }
    let reported: String = session.try_get("nasipaddress")?;
    let mut id: Option<String> = sqlx::query_scalar("SELECT id FROM nas WHERE nasname = ? LIMIT 1")
        .bind(reported)
        .fetch_optional(pool)
        .await?;
    if id.is_none() {
        id = sqlx::query_scalar(
            "SELECT id FROM nas WHERE isActive = 1 ORDER BY createdAt DESC LIMIT 1",
        )
        .fetch_optional(pool)
        .await?;
    }
    if let Some(id) = id
        && let Some(endpoint) = router_access::endpoint(pool, &id).await?
        && let Err(error) = access::add_to_address_list(&endpoint, "isolir", &address).await
    {
        tracing::warn!(%error, username, "session address not blocked");
    }
    Ok(())
}

/// A router in local mode: a PPPoE secret moves to the `isolir` profile, a hotspot user is disabled, and the
/// sessions go. A static address customer is handled by the RADIUS group alone.
async fn on_router(endpoint: &Endpoint, who: &Subscriber) {
    let username = who.username.as_str();
    let (changed, kicked) = match who.connection.as_str() {
        "PPPOE" => {
            let comment = format!("Salfanet-{}", who.id.chars().take(8).collect::<String>());
            let changed = access::enable_ppp_secret(
                endpoint,
                username,
                &who.password,
                "isolir",
                Some(&comment),
            )
            .await;
            (changed, access::kick_ppp(endpoint, username).await)
        }
        "HOTSPOT" => {
            let changed = access::set_hotspot_user(
                endpoint,
                username,
                &who.password,
                true,
                Some("Auto-isolir"),
            )
            .await;
            (changed, access::kick_hotspot(endpoint, username).await)
        }
        _ => return,
    };
    if let Err(error) = changed {
        tracing::warn!(%error, username, "router account not isolated");
    }
    if let Err(error) = kicked {
        tracing::warn!(%error, username, "router session not dropped");
    }
}

/// `sendIsolationNotice`: the push, and WhatsApp when the isolation settings ask for it.
pub(crate) async fn notify(state: &AppState, user_id: &str) -> Result<(), sqlx::Error> {
    let pool = &state.pool;
    let user = sqlx::query(
        "SELECT u.username, u.name, u.phone, u.address, u.customer_id, u.expiredAt, p.name AS plan, a.name AS area
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE u.id = ?",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let Some(user) = user else {
        return Ok(());
    };
    let company = sqlx::query(
        "SELECT name, phone, email, baseUrl, isolationRateLimit, isolationNotifyWhatsapp,
                isolationWhatsappTemplateId
           FROM companies LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    let of_company = |column: &str| {
        company
            .as_ref()
            .and_then(|row| text(row, column))
            .unwrap_or_default()
    };
    push::isolation_notice(state, user_id, &of_company("name"), &of_company("phone")).await;

    let of_user = |column: &str| text(&user, column).filter(|v| !v.is_empty());
    let wanted = company.as_ref().is_some_and(|row| {
        row.try_get::<Option<bool>, _>("isolationNotifyWhatsapp")
            .ok()
            .flatten()
            == Some(true)
    });
    let (Some(client), Some(phone), true) = (state.whatsapp.as_ref(), of_user("phone"), wanted)
    else {
        return Ok(());
    };
    let Some(template) = template(pool, &of_company("isolationWhatsappTemplateId")).await? else {
        tracing::warn!("no active WhatsApp isolation template; notice not sent");
        return Ok(());
    };

    let unpaid = sqlx::query(
        "SELECT paymentLink, amount FROM invoices WHERE userId = ? AND status IN ('PENDING', 'OVERDUE')
          ORDER BY dueDate DESC",
    )
    .bind(user_id)
    .fetch_all(pool)
    .await?;
    let base = of_company("baseUrl").trim_end_matches('/').to_owned();
    let link = unpaid
        .first()
        .and_then(|row| text(row, "paymentLink"))
        .filter(|l| !l.is_empty())
        .unwrap_or_else(|| format!("{base}/customer"));
    let mut total = 0_i64;
    for row in &unpaid {
        total += i64::from(row.try_get::<Option<i32>, _>("amount")?.unwrap_or(0));
    }

    let username = of_user("username").unwrap_or_default();
    let or_dash = |value: Option<String>| value.unwrap_or_else(|| "-".to_owned());
    let expires: Option<NaiveDateTime> = user.try_get("expiredAt")?;
    let company_phone = of_company("phone");
    let values = [
        (
            "customerName",
            of_user("name").unwrap_or_else(|| username.clone()),
        ),
        ("customerId", or_dash(of_user("customer_id"))),
        ("username", username),
        ("phoneNumber", phone.clone()),
        ("profileName", or_dash(of_user("plan"))),
        ("area", or_dash(of_user("area"))),
        ("address", or_dash(of_user("address"))),
        ("expiredDate", or_dash(expires.map(long_date))),
        ("gracePeriodEnd", "-".to_owned()),
        (
            "totalUnpaid",
            if total > 0 {
                format!("Rp\u{a0}{}", thousands(total))
            } else {
                "-".to_owned()
            },
        ),
        (
            "rateLimit",
            or_dash(Some(of_company("isolationRateLimit")).filter(|v| !v.is_empty())),
        ),
        ("paymentLink", link.clone()),
        ("qrCode", link.clone()),
        (
            "qrCodeImage",
            format!(
                "https://api.qrserver.com/v1/create-qr-code/?size=200x200&data={}",
                encode(&link)
            ),
        ),
        ("companyName", of_company("name")),
        ("companyPhone", company_phone.clone()),
        ("companyWhatsapp", company_phone.clone()),
        ("companyPhoneClean", wa_link_number(&company_phone)),
        ("companyEmail", of_company("email")),
        ("companyWebsite", base),
    ];
    if let Err(error) =
        whatsapp::send_message(pool, client, &phone, &fill(&template, &values)).await
    {
        tracing::warn!(%error, "isolation WhatsApp failed");
    }
    Ok(())
}

/// `pickIsolationTemplate`: the selected one while it is active, else the oldest active one.
async fn template(pool: &MySqlPool, selected: &str) -> Result<Option<String>, sqlx::Error> {
    if !selected.is_empty() {
        let found: Option<String> = sqlx::query_scalar(
            "SELECT message FROM isolation_templates WHERE id = ? AND type = 'whatsapp' AND isActive = 1",
        )
        .bind(selected)
        .fetch_optional(pool)
        .await?;
        if found.is_some() {
            return Ok(found);
        }
    }
    sqlx::query_scalar(
        "SELECT message FROM isolation_templates WHERE type = 'whatsapp' AND isActive = 1
          ORDER BY createdAt ASC LIMIT 1",
    )
    .fetch_optional(pool)
    .await
}

/// `renderIsolationTemplate` without escaping: `{{ name }}` becomes its value, an unknown name nothing.
pub(crate) fn fill(template: &str, values: &[(&str, String)]) -> String {
    let mut out = String::new();
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        let (before, from) = rest.split_at(start);
        out.push_str(before);
        let inner = from.get(2..).unwrap_or_default();
        let name = inner.find("}}").and_then(|end| {
            let name = inner.get(..end)?.trim();
            let word =
                !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
            word.then_some((name, end))
        });
        match name {
            Some((name, end)) => {
                if let Some((_, value)) = values.iter().find(|(key, _)| *key == name) {
                    out.push_str(value);
                }
                rest = inner.get(end + 2..).unwrap_or_default();
            }
            None => {
                out.push('{');
                rest = from.get(1..).unwrap_or_default();
            }
        }
    }
    out.push_str(rest);
    out
}

/// `05 Januari 2026`, on Jakarta time whatever the company's zone, as the legacy function writes it.
pub(crate) fn long_date(at: NaiveDateTime) -> String {
    const MONTHS: [&str; 12] = [
        "Januari",
        "Februari",
        "Maret",
        "April",
        "Mei",
        "Juni",
        "Juli",
        "Agustus",
        "September",
        "Oktober",
        "November",
        "Desember",
    ];
    let day = DateTime::<Utc>::from_naive_utc_and_offset(at, Utc)
        .with_timezone(&chrono_tz::Asia::Jakarta)
        .date_naive();
    let month = MONTHS.get(day.month0() as usize).copied().unwrap_or("");
    format!("{:02} {month} {}", day.day(), day.year())
}

/// `encodeURIComponent`.
pub(crate) fn encode(text: &str) -> String {
    text.bytes()
        .map(|b| match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' => char::from(b).to_string(),
            b'-' | b'_' | b'.' | b'!' | b'~' | b'*' | b'\'' | b'(' | b')' => {
                char::from(b).to_string()
            }
            _ => format!("%{b:02X}"),
        })
        .collect()
}

/// `phoneForWaLink`.
pub(crate) fn wa_link_number(phone: &str) -> String {
    let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
    match digits.strip_prefix('0') {
        Some(rest) => format!("62{rest}"),
        None => digits,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(day: u32) -> NaiveDateTime {
        chrono::NaiveDate::from_ymd_opt(2026, 1, day)
            .unwrap_or_default()
            .and_hms_opt(20, 0, 0)
            .unwrap_or_default()
    }

    #[test]
    fn a_payment_date_protects_one_bill_only() {
        assert!(!postpaid_is_due("PAYMENT_DATE", Some(at(20)), 1, at(10)));
        assert!(postpaid_is_due("PAYMENT_DATE", Some(at(20)), 2, at(10)));
        assert!(postpaid_is_due("PAYMENT_DATE", Some(at(5)), 1, at(10)));
        assert!(postpaid_is_due("PAYMENT_DATE", None, 1, at(10)));
        assert!(postpaid_is_due("DUE_DATE", Some(at(20)), 1, at(10)));
        assert!(!postpaid_is_due("DUE_DATE", None, 0, at(10)));
    }

    #[test]
    fn templates_dates_and_links() {
        let values = [("a", "1".to_owned())];
        assert_eq!(
            fill("{{a}} {{ a }} {{b}}| {a} {{ x y }} {{", &values),
            "1 1 | {a} {{ x y }} {{"
        );
        assert_eq!(long_date(at(4)), "05 Januari 2026");
        assert_eq!(
            encode("https://a/b?c=1 2"),
            "https%3A%2F%2Fa%2Fb%3Fc%3D1%202"
        );
        assert_eq!(wa_link_number("0812-34"), "6281234");
    }
}

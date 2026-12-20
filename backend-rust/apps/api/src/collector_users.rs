//! `GET /api/collector/users`: the customers in a collector's area and routers, each with their bills, payment
//! history and the WhatsApp reminder the admin's template would produce for the oldest open bill.

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector::{INTERNAL, cookie_of, iso},
    error::ApiError,
    portal::router_ids,
};

type Pairs = Vec<(String, String)>;

/// `searchParams.get`: the first value of the name.
fn first<'a>(query: &'a Pairs, name: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

fn role_name(role: &str) -> &str {
    match role {
        "SUPER_ADMIN" => "Super Admin",
        "FINANCE" => "Keuangan",
        "CUSTOMER_SERVICE" => "Customer Service",
        "TECHNICIAN" => "Teknisi",
        "MARKETING" => "Marketing",
        "VIEWER" => "Viewer",
        "COLLECTOR" => "Kolektor",
        other => other,
    }
}

struct Bill {
    id: String,
    user_id: String,
    number: String,
    amount: i64,
    status: String,
    due: NaiveDateTime,
    paid_at: Option<NaiveDateTime>,
    paid_by: Option<String>,
    method: Option<String>,
    token: Option<String>,
}

impl Bill {
    fn is_open(&self) -> bool {
        self.status == "PENDING" || self.status == "OVERDUE"
    }
}

#[derive(Default)]
struct InvoiceFilter {
    status: Option<String>,
    from: Option<NaiveDateTime>,
    to: Option<NaiveDateTime>,
}

impl InvoiceFilter {
    fn active(&self) -> bool {
        self.status.is_some() || self.from.is_some() || self.to.is_some()
    }

    /// `parseInvoiceFilter`: unknown statuses and unreadable days are ignored, a reversed range is swapped by day.
    fn parse(query: &Pairs, clock: &CompanyClock) -> Self {
        let status = first(query, "paymentStatus")
            .filter(|s| ["paid", "unpaid", "overdue", "none"].contains(s))
            .map(str::to_owned);
        let start =
            |text: Option<&str>| text.and_then(|t| clock.days_lenient(t, t)).map(|(s, _)| s);
        let end = |text: Option<&str>| text.and_then(|t| clock.days_lenient(t, t)).map(|(_, e)| e);
        let (a, b) = (first(query, "dueFrom"), first(query, "dueTo"));
        let (mut from, mut to) = (start(a), end(b));
        if let (Some(f), Some(t)) = (from, to)
            && f > t
        {
            from = start(b);
            to = end(a);
        }
        Self { status, from, to }
    }

    /// `matchesInvoiceFilter`, on a customer's bills without cancelled ones and top-ups.
    fn matches(&self, bills: &[&Bill], now: NaiveDateTime) -> bool {
        if !self.active() {
            return true;
        }
        let in_range: Vec<&&Bill> = bills
            .iter()
            .filter(|b| self.from.is_none_or(|f| b.due >= f) && self.to.is_none_or(|t| b.due <= t))
            .collect();
        let dated = self.from.is_some() || self.to.is_some();
        match self.status.as_deref() {
            Some("unpaid") => in_range.iter().any(|b| b.is_open()),
            Some("overdue") => in_range
                .iter()
                .any(|b| b.status == "OVERDUE" || (b.status == "PENDING" && b.due < now)),
            Some("paid") => {
                !in_range.iter().any(|b| b.is_open()) && (!dated || !in_range.is_empty())
            }
            Some("none") => in_range.is_empty(),
            _ => !in_range.is_empty(),
        }
    }
}

/// JavaScript's `String.replace(/{{key}}/g, value)`, replacement patterns included (`$$`, `$&`, `` $` ``, `$'`).
fn js_replace_all(text: &str, token: &str, value: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = text[at..].find(token) {
        let start = at + found;
        let end = start + token.len();
        out.push_str(&text[at..start]);
        let mut chars = value.chars().peekable();
        while let Some(c) = chars.next() {
            if c != '$' {
                out.push(c);
                continue;
            }
            match chars.peek() {
                Some('$') => {
                    chars.next();
                    out.push('$');
                }
                Some('&') => {
                    chars.next();
                    out.push_str(token);
                }
                Some('`') => {
                    chars.next();
                    out.push_str(&text[..start]);
                }
                Some('\'') => {
                    chars.next();
                    out.push_str(&text[end..]);
                }
                _ => out.push('$'),
            }
        }
        at = end;
    }
    out.push_str(&text[at..]);
    out
}

fn render(template: &str, variables: &[(&str, String)]) -> String {
    let mut rendered = template.to_owned();
    for (key, value) in variables {
        rendered = js_replace_all(&rendered, &format!("{{{{{key}}}}}"), value);
    }
    rendered
}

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

/// `toLocaleDateString('id-ID', { day: 'numeric', month: 'long', year: 'numeric', timeZone })`.
fn long_date(clock: &CompanyClock, instant: NaiveDateTime) -> String {
    let day = clock.today(DateTime::from_naive_utc_and_offset(instant, Utc));
    let month = MONTHS.get(day.month0() as usize).copied().unwrap_or("");
    format!("{} {} {}", day.day(), month, day.year())
}

/// `Number.toLocaleString('id-ID')` for a whole number: dots between thousands.
fn thousands(value: i64) -> String {
    let digits = value.unsigned_abs().to_string();
    let mut out = String::new();
    for (i, c) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push('.');
        }
        out.push(c);
    }
    if value < 0 { format!("-{out}") } else { out }
}

/// `formatBankAccountsForWA`. `None` is what a thrown error becomes: the caller then has no reminder context.
fn bank_accounts_text(raw: Option<String>) -> Option<String> {
    let Some(raw) = raw else {
        return Some(String::new());
    };
    let mut value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
    // A JSON string holding the array: `JSON.parse(String(x))`.
    if let Value::String(inner) = &value {
        match serde_json::from_str::<Value>(inner) {
            Ok(parsed) => value = parsed,
            Err(_) => return Some(String::new()),
        }
    }
    let Value::Array(accounts) = value else {
        return Some(String::new());
    };
    if accounts.is_empty() {
        return Some(String::new());
    }
    let text = |account: &Value, key: &str| match account.get(key) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        Some(Value::Number(n)) => Some(n.to_string()),
        _ => None,
    };
    let mut lines = Vec::new();
    for account in &accounts {
        if !account.is_object() {
            return None;
        }
        let bank = text(account, "bankName")
            .or_else(|| text(account, "bank"))
            .unwrap_or_else(|| "-".into());
        let number = text(account, "accountNumber").unwrap_or_else(|| "-".into());
        let holder = text(account, "accountName").unwrap_or_else(|| "-".into());
        lines.push(format!(
            "🏦 {bank}\n   📋 No. Rek: {number}\n   👤 A/N: {holder}"
        ));
    }
    Some(format!(
        "━━━━━━━━━━━━━━━━━━━━━━\n🏦 *Transfer Manual ke Rekening:*\n{}",
        lines.join("\n\n")
    ))
}

fn text(row: &MySqlRow, name: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(name).ok().flatten()
}

fn when(row: &MySqlRow, name: &str) -> Option<NaiveDateTime> {
    row.try_get::<Option<NaiveDateTime>, _>(name).ok().flatten()
}

pub async fn users(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Pairs>,
) -> Result<Json<Value>, ApiError> {
    let Ok(collector) = state.auth.collector(cookie_of(&headers)).await else {
        return Err(ApiError::Rejected(
            StatusCode::UNAUTHORIZED,
            "Unauthorized".to_owned(),
        ));
    };
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);

    let filter = match first(&query, "filter").filter(|f| !f.is_empty()) {
        Some(f @ ("all" | "paid")) => f.to_owned(),
        _ => "unpaid".to_owned(),
    };
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let invoice_filter = InvoiceFilter::parse(&query, &clock);

    // The collector's scope: an area, some routers, or both. Neither means no customers.
    let account: Option<(Option<String>, Option<String>)> = sqlx::query_as(
        "SELECT area_id, CAST(collector_router_ids AS CHAR) FROM admin_users WHERE id = ?",
    )
    .bind(&collector.id)
    .fetch_optional(&state.pool)
    .await
    .map_err(fail)?;
    let Some((area_id, routers)) = account else {
        return Ok(Json(json!({ "users": [] })));
    };
    let area_id = area_id.filter(|a| !a.is_empty());
    let routers = router_ids(routers);
    if area_id.is_none() && routers.is_empty() {
        return Ok(Json(json!({ "users": [] })));
    }

    let mut sql = QueryBuilder::new(
        "SELECT u.id, u.username, u.name, u.customer_id, u.phone, u.address, u.status, u.expiredAt,
                u.subscriptionType, u.connectionType, u.latitude, u.longitude, u.email, u.installDate,
                p.id AS profile_id, p.name AS profile_name, p.price AS profile_price,
                a.id AS area_id, a.name AS area_name, r.id AS router_id, r.name AS router_name
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
           LEFT JOIN nas r ON r.id = u.routerId
          WHERE 1 = 1",
    );
    if let Some(area) = &area_id {
        sql.push(" AND u.areaId = ").push_bind(area);
    }
    if !routers.is_empty() {
        sql.push(" AND u.routerId IN (");
        let mut list = sql.separated(", ");
        for id in &routers {
            list.push_bind(id);
        }
        sql.push(")");
    }
    // The portal's own Area / Router filter can only narrow the scope.
    if let Some(area) = first(&query, "areaId").filter(|v| !v.is_empty()) {
        sql.push(" AND u.areaId = ").push_bind(area.to_owned());
    }
    if let Some(router) = first(&query, "routerId").filter(|v| !v.is_empty()) {
        sql.push(" AND u.routerId = ").push_bind(router.to_owned());
    }
    sql.push(" ORDER BY u.name ASC");
    let customers = sql.build().fetch_all(&state.pool).await.map_err(fail)?;

    // Every bill of these customers (not only the filtered ones) so the paid state is right.
    let mut bills: Vec<Bill> = Vec::new();
    if !customers.is_empty() {
        let mut sql = QueryBuilder::new(
            "SELECT id, userId, invoiceNumber, amount, status, dueDate, paidAt, paid_by_id, paymentMethod, paymentToken
               FROM invoices WHERE status <> 'CANCELLED' AND invoiceType <> 'TOPUP' AND userId IN (",
        );
        let mut list = sql.separated(", ");
        for row in &customers {
            list.push_bind(text(row, "id").unwrap_or_default());
        }
        sql.push(") ORDER BY dueDate DESC");
        for row in sql.build().fetch_all(&state.pool).await.map_err(fail)? {
            let (Some(id), Some(user_id), Some(due)) = (
                text(&row, "id"),
                text(&row, "userId"),
                when(&row, "dueDate"),
            ) else {
                continue;
            };
            bills.push(Bill {
                id,
                user_id,
                number: text(&row, "invoiceNumber").unwrap_or_default(),
                amount: row.try_get::<i64, _>("amount").unwrap_or(0),
                status: text(&row, "status").unwrap_or_default(),
                due,
                paid_at: when(&row, "paidAt"),
                paid_by: text(&row, "paid_by_id"),
                method: text(&row, "paymentMethod"),
                token: text(&row, "paymentToken"),
            });
        }
    }

    // Who settled each paid bill: this collector, another collector, an admin, or the system.
    let mut payer_ids: Vec<String> = bills
        .iter()
        .filter_map(|b| b.paid_by.clone())
        .filter(|id| !id.is_empty() && *id != collector.id)
        .collect();
    payer_ids.sort();
    payer_ids.dedup();
    let mut payers: HashMap<String, (String, String)> = HashMap::new();
    if !payer_ids.is_empty() {
        let mut sql = QueryBuilder::new("SELECT id, name, role FROM admin_users WHERE id IN (");
        let mut list = sql.separated(", ");
        for id in &payer_ids {
            list.push_bind(id);
        }
        sql.push(")");
        for row in sql.build().fetch_all(&state.pool).await.map_err(fail)? {
            if let Some(id) = text(&row, "id") {
                payers.insert(
                    id,
                    (
                        text(&row, "name").unwrap_or_default(),
                        text(&row, "role").unwrap_or_default(),
                    ),
                );
            }
        }
    }
    let paid_by_label = |bill: &Bill| -> Value {
        if bill.status != "PAID" {
            return Value::Null;
        }
        if bill.paid_by.as_deref() == Some(collector.id.as_str()) {
            return json!("Anda");
        }
        if let Some((name, role)) = bill.paid_by.as_ref().and_then(|id| payers.get(id)) {
            return json!(format!("{} {}", role_name(role), name));
        }
        match bill.method.as_deref() {
            Some("balance") => json!("Saldo pelanggan"),
            Some(m) if !m.is_empty() && m != "cash" && m != "transfer" => {
                json!("Pembayaran online")
            }
            _ => json!("Admin (tidak tercatat)"),
        }
    };

    // The admin's reminder templates, so the collector's WhatsApp opens with the bill written.
    let company = sqlx::query(
        "SELECT name, phone, baseUrl, CAST(bankAccounts AS CHAR) AS bank_accounts FROM companies LIMIT 1",
    )
    .fetch_optional(&state.pool)
    .await
    .map_err(fail)?;
    let template = |kind: &'static str| {
        let pool = state.pool.clone();
        async move {
            sqlx::query_as::<_, (String,)>(
                "SELECT message FROM whatsapp_templates WHERE type = ? AND isActive = 1 LIMIT 1",
            )
            .bind(kind)
            .fetch_optional(&pool)
            .await
            .ok()
            .flatten()
            .map(|(m,)| m)
        }
    };
    let reminder = template("invoice-reminder").await;
    let overdue_template = template("invoice-overdue")
        .await
        .or_else(|| reminder.clone());
    let bank_text = bank_accounts_text(company.as_ref().and_then(|c| text(c, "bank_accounts")));
    let (company_name, company_phone, base_url) = company.as_ref().map_or_else(
        || (String::new(), String::new(), None),
        |c| {
            (
                text(c, "name")
                    .filter(|v| !v.is_empty())
                    .unwrap_or_default(),
                text(c, "phone")
                    .filter(|v| !v.is_empty())
                    .unwrap_or_default(),
                text(c, "baseUrl").filter(|v| !v.is_empty()),
            )
        },
    );

    let now = Utc::now();
    let now_naive = now.naive_utc();
    let mut by_user: HashMap<&str, Vec<&Bill>> = HashMap::new();
    for bill in &bills {
        by_user.entry(bill.user_id.as_str()).or_default().push(bill);
    }
    let by_paid_at = |a: &&Bill, b: &&Bill| b.paid_at.cmp(&a.paid_at);

    let mut users = Vec::new();
    for row in &customers {
        let id = text(row, "id").unwrap_or_default();
        let all = by_user.get(id.as_str()).cloned().unwrap_or_default();
        let unpaid: Vec<&Bill> = all.iter().copied().filter(|b| b.is_open()).collect();
        let mut paid: Vec<&Bill> = all.iter().copied().filter(|b| b.status == "PAID").collect();
        let unpaid_count = unpaid.len();
        let is_paid = !all.is_empty() && unpaid.is_empty();

        if filter == "unpaid" && unpaid_count == 0 {
            continue;
        }
        if filter == "paid" && !is_paid {
            continue;
        }
        if !invoice_filter.matches(&all, now_naive) {
            continue;
        }

        let mut oldest_first = unpaid.clone();
        oldest_first.sort_by_key(|b| b.due);
        let wa_message = oldest_first.first().and_then(|oldest| {
            let bank = bank_text.as_ref()?;
            let is_overdue = oldest.status == "OVERDUE" || oldest.due < now_naive;
            let chosen = if is_overdue {
                &overdue_template
            } else {
                &reminder
            };
            let template = chosen.as_ref()?;
            let diff_ms = (oldest.due - now_naive).num_milliseconds();
            let days_diff = (diff_ms as f64 / 86_400_000.0).ceil() as i64;
            let name = text(row, "name")
                .filter(|v| !v.is_empty())
                .or_else(|| text(row, "username"));
            let dash =
                |v: Option<String>| v.filter(|s| !s.is_empty()).unwrap_or_else(|| "-".into());
            Some(render(
                template,
                &[
                    ("customerName", name.unwrap_or_default()),
                    ("customerId", dash(text(row, "customer_id"))),
                    ("username", dash(text(row, "username"))),
                    ("profileName", dash(text(row, "profile_name"))),
                    ("area", dash(text(row, "area_name"))),
                    ("address", dash(text(row, "address"))),
                    ("invoiceNumber", oldest.number.clone()),
                    ("amount", format!("Rp {}", thousands(oldest.amount))),
                    ("dueDate", long_date(&clock, oldest.due)),
                    ("daysRemaining", days_diff.max(0).to_string()),
                    ("daysOverdue", days_diff.abs().to_string()),
                    (
                        "paymentLink",
                        match (&base_url, &oldest.token) {
                            (Some(base), Some(token)) if !token.is_empty() => {
                                format!("{base}/pay/{token}")
                            }
                            _ => "-".into(),
                        },
                    ),
                    ("bankAccounts", bank.clone()),
                    ("companyName", company_name.clone()),
                    ("companyPhone", company_phone.clone()),
                ],
            ))
        });

        let shown: Vec<Value> = all
            .iter()
            .filter(|b| filter != "unpaid" || b.is_open())
            .map(|b| {
                json!({
                    "id": b.id, "userId": b.user_id, "invoiceNumber": b.number, "amount": b.amount,
                    "status": b.status, "dueDate": iso(Some(b.due)), "paidAt": iso(b.paid_at),
                    "paidById": b.paid_by, "paymentMethod": b.method, "paymentToken": b.token,
                    "collected_by_me": b.paid_by.as_deref() == Some(collector.id.as_str()),
                    "paid_by_label": paid_by_label(b),
                })
            })
            .collect();
        // Payment history, newest first.
        paid.sort_by(by_paid_at);
        let payments: Vec<Value> = paid
            .iter()
            .take(12)
            .map(|b| {
                json!({
                    "id": b.id, "invoiceNumber": b.number, "amount": b.amount, "paidAt": iso(b.paid_at),
                    "paymentMethod": b.method, "paid_by_label": paid_by_label(b),
                    "collected_by_me": b.paid_by.as_deref() == Some(collector.id.as_str()),
                })
            })
            .collect();
        let has_overdue = unpaid.iter().any(|b| b.status == "OVERDUE");
        let last_paid_at = paid.iter().filter_map(|b| b.paid_at).max();
        let has_paid_by_collector = paid
            .iter()
            .any(|b| b.paid_by.as_deref() == Some(collector.id.as_str()));
        let latest = paid.first();
        let nested = |id: &str, name: &str, extra: Option<Value>| -> Value {
            match text(row, id) {
                None => Value::Null,
                Some(i) => {
                    let mut v = json!({ "id": i, "name": text(row, name) });
                    if let (Some(extra), Some(o)) = (extra, v.as_object_mut()) {
                        o.insert("price".into(), extra);
                    }
                    v
                }
            }
        };
        let price = row
            .try_get::<Option<i64>, _>("profile_price")
            .ok()
            .flatten();
        users.push(json!({
            "id": id,
            "username": text(row, "username"),
            "name": text(row, "name"),
            "customerId": text(row, "customer_id"),
            "phone": text(row, "phone"),
            "address": text(row, "address"),
            "status": text(row, "status"),
            "expiredAt": iso(when(row, "expiredAt")),
            "subscriptionType": text(row, "subscriptionType"),
            "connectionType": text(row, "connectionType"),
            "latitude": row.try_get::<Option<f64>, _>("latitude").ok().flatten(),
            "longitude": row.try_get::<Option<f64>, _>("longitude").ok().flatten(),
            "email": text(row, "email"),
            "installDate": iso(when(row, "installDate")),
            "profile": nested("profile_id", "profile_name", Some(json!(price))),
            "area": nested("area_id", "area_name", None),
            "router": nested("router_id", "router_name", None),
            "wa_message": wa_message,
            "invoices": shown,
            "payments": payments,
            "unpaid_count": unpaid_count,
            "unpaid_amount": unpaid.iter().map(|b| b.amount).sum::<i64>(),
            "is_paid": is_paid,
            "pay_status": if unpaid_count > 0 { "unpaid" } else if !paid.is_empty() { "paid" } else { "none" },
            "has_overdue": has_overdue,
            "last_paid_at": iso(last_paid_at),
            "has_paid_by_collector": has_paid_by_collector,
            "last_paid_via_balance": latest.is_some_and(|b| b.method.as_deref() == Some("balance")),
            "last_paid_by_label": latest.map_or(Value::Null, |b| paid_by_label(b)),
            "paid_by_others": !paid.is_empty() && paid.iter().all(|b| b.paid_by.as_deref() != Some(collector.id.as_str())),
        }));
    }
    Ok(Json(json!({ "users": users })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replacement_patterns_follow_javascript() {
        assert_eq!(
            js_replace_all("a {{x}} b {{x}}", "{{x}}", "1$$2"),
            "a 1$2 b 1$2"
        );
        assert_eq!(js_replace_all("a {{x}} b", "{{x}}", "[$&]"), "a [{{x}}] b");
        assert_eq!(js_replace_all("a {{x}} b", "{{x}}", "$`|$'"), "a a | b b");
        assert_eq!(js_replace_all("{{x}}", "{{x}}", "$1 $"), "$1 $");
    }

    #[test]
    fn rupiah_and_dates_read_like_indonesian_locale() {
        assert_eq!(thousands(150_000), "150.000");
        assert_eq!(thousands(999), "999");
        assert_eq!(thousands(1_234_567), "1.234.567");
        assert_eq!(thousands(0), "0");
    }
}

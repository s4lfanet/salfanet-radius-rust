//! WhatsApp messages about bills, from the admin's templates. Nothing is sent without `RUST_WHATSAPP_ENABLED=true`.

use chrono::NaiveDateTime;
use salfanet_domain::period::CompanyClock;
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector_pay::{text, when},
    collector_send::{days_up, padded_date},
    collector_setoran::now_ms,
    collector_users::{bank_accounts_text, long_date, render, thousands},
    whatsapp::{send_message, template},
};

const DAY_MS: i64 = 86_400_000;

fn or_dash(value: Option<String>) -> String {
    value
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "-".to_owned())
}

/// The company's name and phone, empty when not set.
pub(crate) async fn company(pool: &MySqlPool) -> (String, String) {
    let row = sqlx::query("SELECT name, phone FROM companies LIMIT 1")
        .fetch_optional(pool)
        .await
        .ok()
        .flatten();
    row.map(|r| {
        (
            text(&r, "name").unwrap_or_default(),
            text(&r, "phone").unwrap_or_default(),
        )
    })
    .unwrap_or_default()
}

/// The name customer messages are signed with.
fn signed(name: String) -> String {
    if name.is_empty() {
        "SALFANET RADIUS".to_owned()
    } else {
        name
    }
}

pub(crate) struct Reminder {
    pub customer: String,
    pub customer_id: Option<String>,
    pub username: Option<String>,
    pub plan: Option<String>,
    pub area: Option<String>,
    pub address: Option<String>,
    pub invoice: String,
    pub amount: i64,
    pub due: NaiveDateTime,
    pub link: String,
    /// `None` when the due date alone decides.
    pub overdue: Option<bool>,
}

/// `renderInvoiceReminderMessage`: the "invoice-reminder" or "invoice-overdue" template; `None` when neither is active.
pub(crate) async fn reminder(
    pool: &MySqlPool,
    clock: &CompanyClock,
    bill: Reminder,
) -> Result<Option<String>, sqlx::Error> {
    let left = (bill.due - now_ms()).num_milliseconds();
    let overdue = bill.overdue.unwrap_or(days_up(left) < 0);
    let late = if overdue {
        template(pool, "invoice-overdue").await
    } else {
        None
    };
    let chosen = match late {
        Some(chosen) => Some(chosen),
        None => template(pool, "invoice-reminder").await,
    };
    let Some(chosen) = chosen else {
        return Ok(None);
    };
    let accounts: Option<Option<String>> =
        sqlx::query_scalar("SELECT CAST(bankAccounts AS CHAR) FROM companies LIMIT 1")
            .fetch_optional(pool)
            .await?;
    let accounts = bank_accounts_text(accounts.flatten())
        .ok_or_else(|| sqlx::Error::Protocol("bankAccounts holds a null account".into()))?;
    let (company_name, company_phone) = company(pool).await;
    let late_days = match bill.overdue {
        Some(false) => 0,
        // `Math.ceil` of the time since the due date.
        Some(true) => days_up(-left),
        None => days_up(left).abs(),
    };
    Ok(Some(render(
        &chosen,
        &[
            ("customerName", bill.customer),
            ("customerId", or_dash(bill.customer_id)),
            ("username", or_dash(bill.username)),
            ("profileName", or_dash(bill.plan)),
            ("area", or_dash(bill.area)),
            ("address", or_dash(bill.address)),
            ("invoiceNumber", bill.invoice),
            ("amount", format!("Rp {}", thousands(bill.amount))),
            ("dueDate", long_date(clock, bill.due)),
            ("daysRemaining", days_up(left).max(0).to_string()),
            ("daysOverdue", late_days.to_string()),
            ("paymentLink", bill.link),
            ("bankAccounts", accounts),
            ("companyName", company_name),
            ("companyPhone", company_phone),
        ],
    )))
}

const CUSTOMER: &str =
    "SELECT u.name, u.phone, u.customer_id, u.username, u.password, u.address, u.expiredAt,
        p.name AS plan, a.name AS area
   FROM pppoe_users u
   LEFT JOIN pppoe_profiles p ON p.id = u.profileId
   LEFT JOIN pppoe_areas a ON a.id = u.areaId
  WHERE u.id = ?";

/// What a payment settled: usually one bill, or all open bills of a customer at once.
pub(crate) struct Paid {
    pub ids: Vec<String>,
    /// The bill's number, or all of them joined.
    pub number: String,
    pub amount: i64,
    pub expires: Option<NaiveDateTime>,
    /// Whether the message names the area and address, as only some legacy callers do.
    pub with_place: bool,
}

/// `sendPaymentSuccess` and, after a customer's first bill, `notifyFirstActivation`. Runs on its own: the payment
/// never waits for a gateway and never fails because of one.
pub(crate) fn after_payment(state: &AppState, user_id: String, paid: Paid, clock: CompanyClock) {
    let Some(client) = state.whatsapp.clone() else {
        return;
    };
    let pool = state.pool.clone();
    tokio::spawn(async move {
        let sent: Result<(), sqlx::Error> = async {
            let Some(customer) = sqlx::query(CUSTOMER)
                .bind(&user_id)
                .fetch_optional(&pool)
                .await?
            else {
                return Ok(());
            };
            let phone = text(&customer, "phone").unwrap_or_default();
            if phone.is_empty() {
                return Ok(());
            }
            let mut messages = vec![paid_message(&pool, &clock, &customer, &paid).await];
            for id in paid.ids.iter().filter(|_| phone != "-") {
                if is_first_bill(&pool, &user_id, id).await? {
                    messages.push(account_message(&pool, &clock, &customer).await);
                }
            }
            for message in messages.into_iter().flatten() {
                if let Err(error) = send_message(&pool, &client, &phone, &message).await {
                    tracing::warn!(%error, "WhatsApp after a payment not sent");
                }
            }
            Ok(())
        }
        .await;
        if let Err(error) = sent {
            tracing::warn!(%error, "WhatsApp after a payment not written");
        }
    });
}

/// `sendPaymentSuccess` for a balance top-up. No package is named and no first activation follows.
pub(crate) fn after_top_up(state: &AppState, user_id: String, number: String, amount: i64) {
    let Some(client) = state.whatsapp.clone() else {
        return;
    };
    let pool = state.pool.clone();
    tokio::spawn(async move {
        let sent: Result<(), sqlx::Error> = async {
            let Some(customer) = sqlx::query(CUSTOMER)
                .bind(&user_id)
                .fetch_optional(&pool)
                .await?
            else {
                return Ok(());
            };
            let phone = text(&customer, "phone").unwrap_or_default();
            let Some(chosen) = template(&pool, "payment-success").await else {
                return Ok(());
            };
            if phone.is_empty() {
                return Ok(());
            }
            let (name, company_phone) = company(&pool).await;
            let own = |column: &str| text(&customer, column).unwrap_or_default();
            let message = render(
                &chosen,
                &[
                    ("customerName", own("name")),
                    ("customerId", or_dash(text(&customer, "customer_id"))),
                    ("username", own("username")),
                    ("password", own("password")),
                    ("profileName", "Top-Up Saldo".to_owned()),
                    ("area", or_dash(text(&customer, "area"))),
                    ("address", or_dash(text(&customer, "address"))),
                    ("invoiceNumber", number),
                    ("amount", format!("Rp {}", thousands(amount))),
                    ("expiredDate", "-".to_owned()),
                    ("companyName", signed(name)),
                    ("companyPhone", company_phone),
                ],
            );
            if let Err(error) = send_message(&pool, &client, &phone, &message).await {
                tracing::warn!(%error, "WhatsApp after a top-up not sent");
            }
            Ok(())
        }
        .await;
        if let Err(error) = sent {
            tracing::warn!(%error, "WhatsApp after a top-up not written");
        }
    });
}

async fn paid_message(
    pool: &MySqlPool,
    clock: &CompanyClock,
    customer: &MySqlRow,
    paid: &Paid,
) -> Option<String> {
    let chosen = template(pool, "payment-success").await?;
    let (name, phone) = company(pool).await;
    let own = |column: &str| text(customer, column).unwrap_or_default();
    Some(render(
        &chosen,
        &[
            ("customerName", own("name")),
            ("customerId", or_dash(text(customer, "customer_id"))),
            ("username", own("username")),
            ("password", own("password")),
            ("profileName", own("plan")),
            // Only some legacy callers pass these two.
            (
                "area",
                or_dash(text(customer, "area").filter(|_| paid.with_place)),
            ),
            (
                "address",
                or_dash(text(customer, "address").filter(|_| paid.with_place)),
            ),
            ("invoiceNumber", paid.number.clone()),
            ("amount", format!("Rp {}", thousands(paid.amount))),
            (
                "expiredDate",
                paid.expires
                    .map_or_else(|| "-".to_owned(), |at| padded_date(clock, at)),
            ),
            ("companyName", signed(name)),
            ("companyPhone", phone),
        ],
    ))
}

/// What an admin decided about a customer's transfer.
pub(crate) enum Decision {
    /// Approved, with the customer's date.
    Approved(Option<NaiveDateTime>),
    Rejected(String),
}

pub(crate) struct Transfer {
    pub user_id: String,
    pub invoice_id: String,
    pub number: String,
    pub amount: i64,
    pub decision: Decision,
}

/// The "manual-payment-approval" or "manual-payment-rejection" message, after the account details when this was a new
/// customer's first bill.
pub(crate) fn transfer_decided(state: &AppState, transfer: Transfer, clock: CompanyClock) {
    let Some(client) = state.whatsapp.clone() else {
        return;
    };
    let pool = state.pool.clone();
    tokio::spawn(async move {
        let written = transfer_messages(&pool, &transfer, &clock).await;
        let (phone, messages) = match written {
            Ok(written) => written,
            Err(error) => {
                tracing::warn!(%error, "WhatsApp about a transfer not written");
                return;
            }
        };
        for message in messages {
            if let Err(error) = send_message(&pool, &client, &phone, &message).await {
                tracing::warn!(%error, "WhatsApp about a transfer not sent");
            }
        }
    });
}

async fn transfer_messages(
    pool: &MySqlPool,
    transfer: &Transfer,
    clock: &CompanyClock,
) -> Result<(String, Vec<String>), sqlx::Error> {
    let customer = sqlx::query(CUSTOMER)
        .bind(&transfer.user_id)
        .fetch_one(pool)
        .await?;
    let own = |column: &str| text(&customer, column).unwrap_or_default();
    let phone = own("phone");
    let mut messages = Vec::new();
    if phone.is_empty() {
        return Ok((phone, messages));
    }
    let bill = sqlx::query(
        "SELECT c.name, c.phone, c.baseUrl, CAST(c.bankAccounts AS CHAR) AS accounts, i.paymentToken
           FROM invoices i LEFT JOIN (SELECT * FROM companies LIMIT 1) c ON 1 = 1 WHERE i.id = ?",
    )
    .bind(&transfer.invoice_id)
    .fetch_one(pool)
    .await?;
    let set = |column: &str| text(&bill, column).unwrap_or_default();
    let kind = match transfer.decision {
        Decision::Approved(_) => "manual-payment-approval",
        Decision::Rejected(_) => "manual-payment-rejection",
    };
    if matches!(transfer.decision, Decision::Approved(_))
        && phone != "-"
        && is_first_bill(pool, &transfer.user_id, &transfer.invoice_id).await?
    {
        messages.extend(account_message(pool, clock, &customer).await);
    }
    if let Some(chosen) = template(pool, kind).await {
        let mut values = vec![
            ("customerName", own("name")),
            ("customerUsername", own("username")),
            ("customerId", or_dash(text(&customer, "customer_id"))),
            ("invoiceNumber", transfer.number.clone()),
            // `Intl` puts a no-break space after the currency.
            ("amount", format!("Rp\u{a0}{}", thousands(transfer.amount))),
        ];
        match &transfer.decision {
            Decision::Approved(expires) => values.push((
                "expiredDate",
                expires.map_or_else(|| "-".to_owned(), |at| short_numbers(clock, at)),
            )),
            Decision::Rejected(reason) => {
                values.push(("rejectionReason", reason.clone()));
                values.push((
                    "paymentLink",
                    format!(
                        "{}/pay-manual?token={}",
                        set("baseUrl"),
                        set("paymentToken")
                    ),
                ));
            }
        }
        values.extend([
            ("profileName", or_dash(text(&customer, "plan"))),
            ("area", or_dash(text(&customer, "area"))),
        ]);
        if matches!(transfer.decision, Decision::Approved(_)) {
            values.push(("address", or_dash(text(&customer, "address"))));
        }
        values.extend([
            ("companyName", set("name")),
            ("companyPhone", set("phone")),
            (
                "bankAccounts",
                bank_accounts_text(text(&bill, "accounts")).unwrap_or_default(),
            ),
        ]);
        messages.push(render(&chosen, &values));
    }
    Ok((phone, messages))
}

/// `toLocaleDateString('id-ID')`: day/month/year without leading zeros.
fn short_numbers(clock: &CompanyClock, at: NaiveDateTime) -> String {
    clock.today(at.and_utc()).format("%-d/%-m/%Y").to_string()
}

/// `notifyAdminsViaWhatsApp`: the company's admin phone and every active super admin with one.
pub(crate) fn tell_admins(state: &AppState, message: String) {
    let Some(client) = state.whatsapp.clone() else {
        return;
    };
    let pool = state.pool.clone();
    tokio::spawn(async move {
        let main: Result<Option<Option<String>>, _> =
            sqlx::query_scalar("SELECT adminPhone FROM companies LIMIT 1")
                .fetch_optional(&pool)
                .await;
        let others: Result<Vec<String>, _> = sqlx::query_scalar(
            "SELECT phone FROM admin_users WHERE role = 'SUPER_ADMIN' AND isActive = 1 AND phone IS NOT NULL",
        )
        .fetch_all(&pool)
        .await;
        let mut phones: Vec<String> = Vec::new();
        let main = main.ok().flatten().flatten().unwrap_or_default();
        let others = others.unwrap_or_default();
        let others = others
            .iter()
            .filter(|p| p.chars().filter(char::is_ascii_digit).count() >= 10);
        for phone in std::iter::once(&main).chain(others) {
            let phone = phone.trim();
            if !phone.is_empty() && !phones.iter().any(|p| p == phone) {
                phones.push(phone.to_owned());
            }
        }
        for phone in phones {
            if let Err(error) = send_message(&pool, &client, &phone, &message).await {
                tracing::warn!(%error, "WhatsApp to an admin not sent");
            }
        }
    });
}

pub(crate) struct Extension {
    pub user_id: String,
    pub phone: String,
    pub plan: String,
    pub amount: i64,
    pub expires: NaiveDateTime,
    pub number: String,
    pub changed: bool,
}

/// The "manual-extension" message, on its own like [`after_payment`].
pub(crate) fn extended(state: &AppState, sold: Extension, clock: CompanyClock) {
    let Some(client) = state.whatsapp.clone() else {
        return;
    };
    let pool = state.pool.clone();
    tokio::spawn(async move {
        let Some(chosen) = template(&pool, "manual-extension").await else {
            return;
        };
        let customer = match sqlx::query(CUSTOMER)
            .bind(&sold.user_id)
            .fetch_one(&pool)
            .await
        {
            Ok(customer) => customer,
            Err(error) => {
                tracing::warn!(%error, "WhatsApp after an extension not written");
                return;
            }
        };
        let (name, phone) = company(&pool).await;
        let own = |column: &str| text(&customer, column).unwrap_or_default();
        let message = render(
            &chosen,
            &[
                ("customerName", own("name")),
                ("customerId", or_dash(text(&customer, "customer_id"))),
                ("customerUsername", own("username")),
                ("profileName", sold.plan),
                ("area", or_dash(text(&customer, "area"))),
                ("address", or_dash(text(&customer, "address"))),
                ("amount", thousands(sold.amount)),
                ("newExpiredAt", long_date(&clock, sold.expires)),
                ("invoiceNumber", sold.number),
                (
                    "companyName",
                    Some(name)
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| "Billing System".to_owned()),
                ),
                ("companyPhone", phone),
            ],
        );
        let message = section(&message, "profileChanged", sold.changed);
        if let Err(error) = send_message(&pool, &client, &sold.phone, &message).await {
            tracing::warn!(%error, "WhatsApp after an extension not sent");
        }
    });
}

/// `{{#name}}...{{/name}}`: the text between stays or goes, the marks always go.
fn section(text: &str, name: &str, keep: bool) -> String {
    let (open, close) = (format!("{{{{#{name}}}}}"), format!("{{{{/{name}}}}}"));
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some((before, after)) = rest.split_once(&open) {
        let Some((inner, tail)) = after.split_once(&close) else {
            break;
        };
        out.push_str(before);
        if keep {
            out.push_str(inner);
        }
        rest = tail;
    }
    out.push_str(rest);
    out
}

/// `sendAdminCreateUser`: the account a new customer signs in with.
async fn account_message(
    pool: &MySqlPool,
    clock: &CompanyClock,
    customer: &MySqlRow,
) -> Option<String> {
    let chosen = template(pool, "admin-create-user").await?;
    let (name, phone) = company(pool).await;
    let own = |column: &str| text(customer, column).unwrap_or_default();
    Some(render(
        &chosen,
        &[
            ("customerName", own("name")),
            ("customerId", or_dash(text(customer, "customer_id"))),
            ("username", own("username")),
            ("password", own("password")),
            ("profileName", or_dash(text(customer, "plan"))),
            ("area", or_dash(text(customer, "area"))),
            ("address", or_dash(text(customer, "address"))),
            (
                "expiredDate",
                when(customer, "expiredAt")
                    .map_or_else(|| "-".to_owned(), |at| long_date(clock, at)),
            ),
            ("companyName", signed(name)),
            ("companyPhone", phone),
        ],
    ))
}

/// A bill raised with the account, and the only one paid.
async fn is_first_bill(
    pool: &MySqlPool,
    user_id: &str,
    invoice_id: &str,
) -> Result<bool, sqlx::Error> {
    let row = sqlx::query(
        "SELECT i.invoiceType, i.createdAt, u.createdAt AS joined,
                (SELECT COUNT(*) FROM invoices o WHERE o.userId = i.userId AND o.status = 'PAID' AND o.id <> i.id) AS others
           FROM invoices i JOIN pppoe_users u ON u.id = i.userId
          WHERE i.id = ? AND i.userId = ? AND i.status = 'PAID'",
    )
    .bind(invoice_id)
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let near = match (when(&row, "createdAt"), when(&row, "joined")) {
        (Some(a), Some(b)) => (a - b).num_milliseconds().abs() <= DAY_MS,
        _ => false,
    };
    let first = text(&row, "invoiceType").as_deref() == Some("INSTALLATION") || near;
    Ok(first && row.try_get::<i64, _>("others")? == 0)
}

#[cfg(test)]
mod tests {
    use super::section;

    #[test]
    fn a_section_stays_or_goes() {
        let text = "a{{#x}} b{{/x}} c{{#x}} d{{/x}}{{#x}} e";
        assert_eq!(section(text, "x", true), "a b c d{{#x}} e");
        assert_eq!(section(text, "x", false), "a c{{#x}} e");
        assert_eq!(section("a", "x", false), "a");
    }
}

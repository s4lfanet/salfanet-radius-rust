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

/// `sendPaymentSuccess` and, after a customer's first bill, `notifyFirstActivation`. Runs on its own: the payment
/// never waits for a gateway and never fails because of one.
pub(crate) fn after_payment(
    state: &AppState,
    user_id: String,
    invoice_id: String,
    expires: Option<NaiveDateTime>,
    clock: CompanyClock,
) {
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
            let invoice =
                sqlx::query("SELECT invoiceNumber, amount, status, invoiceType, createdAt FROM invoices WHERE id = ?")
                    .bind(&invoice_id)
                    .fetch_one(&pool)
                    .await?;
            let mut messages = vec![paid_message(&pool, &clock, &customer, &invoice, expires).await];
            if phone != "-" && is_first_bill(&pool, &user_id, &invoice_id).await? {
                messages.push(account_message(&pool, &clock, &customer).await);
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

async fn paid_message(
    pool: &MySqlPool,
    clock: &CompanyClock,
    customer: &MySqlRow,
    invoice: &MySqlRow,
    expires: Option<NaiveDateTime>,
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
            // The legacy caller does not pass these two.
            ("area", "-".to_owned()),
            ("address", "-".to_owned()),
            (
                "invoiceNumber",
                text(invoice, "invoiceNumber").unwrap_or_default(),
            ),
            (
                "amount",
                format!("Rp {}", thousands(invoice.try_get("amount").unwrap_or(0))),
            ),
            (
                "expiredDate",
                expires.map_or_else(|| "-".to_owned(), |at| padded_date(clock, at)),
            ),
            ("companyName", signed(name)),
            ("companyPhone", phone),
        ],
    ))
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

//! `runInvoiceGenerate`: the renewal bill of a prepaid customer whose expiry is near, and the monthly bill of a
//! postpaid customer on the 1st (or whenever an admin starts the job by hand). At most one bill per customer per
//! due-date month.
//!
//! The legacy code uses two zones, and this keeps both: the calendar day of an instant is read in
//! `NEXT_PUBLIC_TIMEZONE`, while "the end of that day" is taken with the offset of the company's zone.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Datelike, Duration, NaiveDate, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{Row, mysql::MySqlRow};

use crate::{AppState, collector_pay::text, collector_setoran::now_ms, push};

pub(crate) struct Outcome {
    pub generated: usize,
    pub skipped: usize,
    pub total: usize,
    pub errors: Vec<String>,
}

impl Outcome {
    pub(crate) fn json(&self) -> Value {
        json!({
            "generated": self.generated, "skipped": self.skipped,
            "total": self.total, "errors": self.errors,
        })
    }
}

pub(crate) struct Calendar {
    /// Reads the day of an instant.
    pub days: CompanyClock,
    /// Gives the offset of the end of a day.
    pub company: CompanyClock,
}

impl Calendar {
    pub(crate) fn day(&self, instant: NaiveDateTime) -> NaiveDate {
        self.days
            .today(DateTime::from_naive_utc_and_offset(instant, Utc))
    }

    fn start_of(&self, day: NaiveDate) -> NaiveDateTime {
        day.and_hms_opt(0, 0, 0).unwrap_or_default() - self.company.offset()
    }

    pub(crate) fn end_of(&self, day: NaiveDate) -> NaiveDateTime {
        day.and_hms_milli_opt(23, 59, 59, 999).unwrap_or_default() - self.company.offset()
    }
}

pub(crate) fn first_of(day: NaiveDate) -> NaiveDate {
    day.with_day(1).unwrap_or(day)
}

pub(crate) fn last_of(day: NaiveDate) -> NaiveDate {
    first_of(first_of(day) + Duration::days(31)) - Duration::days(1)
}

/// The billing day of the month of `day`, clamped to the month.
pub(crate) fn billing_date(day: NaiveDate, billing: Option<i32>) -> NaiveDate {
    let wanted = u32::try_from(billing.unwrap_or(1).max(1)).unwrap_or(1);
    day.with_day(wanted.min(last_of(day).day())).unwrap_or(day)
}

/// `amount + PPN`, rounded as `Math.round` does for a positive number.
pub(crate) fn with_tax(base: i64, rate: i32) -> i64 {
    let base = base as f64;
    (base + base * f64::from(rate) / 100.0).round() as i64
}

pub(crate) fn random<const N: usize>() -> Result<[u8; N], sqlx::Error> {
    let mut bytes = [0_u8; N];
    getrandom::fill(&mut bytes)
        .map_err(|error| sqlx::Error::Io(std::io::Error::other(error.to_string())))?;
    Ok(bytes)
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// A 21 character URL-safe id, like the legacy `nanoid()`.
pub(crate) fn row_id() -> Result<String, sqlx::Error> {
    const ALPHABET: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789_-";
    Ok(random::<21>()?
        .iter()
        .filter_map(|b| ALPHABET.get(usize::from(b & 63)).map(|c| char::from(*c)))
        .collect())
}

struct Addon {
    kind: String,
    name: String,
    amount: i64,
}

struct Run<'a> {
    state: &'a AppState,
    calendar: Calendar,
    now: NaiveDateTime,
    base_url: String,
    lead_days: i64,
    manual: bool,
    /// Customer id and due-date month of the bills that already exist.
    billed: HashSet<(String, i32, u32)>,
    addons: HashMap<String, Vec<Addon>>,
}

pub(crate) async fn run(state: &AppState, manual: bool) -> Result<Outcome, sqlx::Error> {
    let pool = &state.pool;
    let now = now_ms();
    let company = sqlx::query("SELECT invoiceGenerateDays, baseUrl FROM companies LIMIT 1")
        .fetch_optional(pool)
        .await?;
    let lead_days = match &company {
        Some(row) => row
            .try_get::<Option<i32>, _>("invoiceGenerateDays")?
            .unwrap_or(7),
        None => 7,
    };
    let calendar = Calendar {
        days: CompanyClock::new(state.fallback_timezone),
        company: CompanyClock::load(pool, state.fallback_timezone).await?,
    };

    let users = sqlx::query(
        "SELECT u.id, u.username, u.name, u.phone, u.email, u.subscriptionType, u.expiredAt, u.billingDay,
                u.discount, u.createdAt, p.id AS plan_id, p.name AS plan, p.price, p.ppnActive, p.ppnRate
           FROM pppoe_users u LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE u.status IN ('active', 'isolated')
          ORDER BY u.id",
    )
    .fetch_all(pool)
    .await?;

    let mut billed = HashSet::new();
    for row in sqlx::query(
        "SELECT userId, dueDate FROM invoices
          WHERE invoiceType IN ('MONTHLY', 'RENEWAL') AND dueDate >= ? AND status <> 'CANCELLED'",
    )
    .bind(now - Duration::days(366))
    .fetch_all(pool)
    .await?
    {
        let due = calendar.day(row.try_get("dueDate")?);
        if let Some(user) = text(&row, "userId") {
            billed.insert((user, due.year(), due.month()));
        }
    }

    let mut addons: HashMap<String, Vec<Addon>> = HashMap::new();
    for row in sqlx::query(
        "SELECT c.pppoe_user_id, c.addon_type_id, c.priceOverride, t.name, t.price
           FROM customer_addons c JOIN addon_types t ON t.id = c.addon_type_id
          WHERE c.endDate IS NULL AND t.isRecurring = 1 AND t.isActive = 1",
    )
    .fetch_all(pool)
    .await?
    {
        let amount = match row.try_get::<Option<i32>, _>("priceOverride")? {
            Some(amount) => amount,
            None => row.try_get::<i32, _>("price")?,
        };
        addons
            .entry(row.try_get("pppoe_user_id")?)
            .or_default()
            .push(Addon {
                kind: row.try_get("addon_type_id")?,
                name: row.try_get("name")?,
                amount: amount.into(),
            });
    }

    let run = Run {
        state,
        calendar,
        now,
        base_url: company
            .as_ref()
            .and_then(|row| text(row, "baseUrl"))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "http://localhost:3000".to_owned()),
        lead_days: lead_days.into(),
        manual,
        billed,
        addons,
    };
    let mut outcome = Outcome {
        generated: 0,
        skipped: 0,
        total: users.len(),
        errors: Vec::new(),
    };
    for user in &users {
        let username = text(user, "username").unwrap_or_default();
        if text(user, "plan_id").is_none() {
            outcome
                .errors
                .push(format!("{username}: profile not found"));
            continue;
        }
        match run.bill(user).await {
            Ok(true) => outcome.generated += 1,
            Ok(false) => outcome.skipped += 1,
            Err(error) => {
                tracing::error!(%error, %username, "invoice not generated");
                outcome.errors.push(format!("{username}: {error}"));
            }
        }
    }
    if outcome.generated > 0 {
        push::notify_admins(
            state,
            "invoice_generated",
            "Invoice Bulanan Dibuat",
            &format!(
                "{} invoice baru telah dibuat secara otomatis",
                outcome.generated
            ),
            "/admin/invoices",
        )
        .await;
    }
    Ok(outcome)
}

impl Run<'_> {
    /// `false` when there is nothing to bill.
    async fn bill(&self, user: &MySqlRow) -> Result<bool, sqlx::Error> {
        let pool = &self.state.pool;
        let id = text(user, "id").unwrap_or_default();
        let today = self.calendar.day(self.now);
        let prepaid = text(user, "subscriptionType").as_deref() == Some("PREPAID");
        let (due, kind) = if prepaid {
            let expires: Option<NaiveDateTime> = user.try_get("expiredAt")?;
            let Some(expires) = expires.map(|at| self.calendar.day(at)) else {
                return Ok(false);
            };
            if (expires - today).num_days() > self.lead_days {
                return Ok(false);
            }
            (self.calendar.end_of(expires), "RENEWAL")
        } else {
            if !self.manual && today.day() != 1 {
                return Ok(false);
            }
            let billing = billing_date(today, user.try_get("billingDay")?);
            (self.calendar.end_of(billing), "MONTHLY")
        };

        let due_day = self.calendar.day(due);
        if !prepaid {
            // A bill due before the sign-up day is for a cycle the customer was not part of, when they were
            // given a first bill then.
            let signed_up: NaiveDateTime = user.try_get("createdAt")?;
            if self.calendar.day(signed_up) > due_day {
                let first: i64 = sqlx::query_scalar(
                    "SELECT COUNT(*) FROM invoices
                      WHERE userId = ? AND status <> 'CANCELLED' AND createdAt >= ? AND createdAt <= ?",
                )
                .bind(&id)
                .bind(signed_up - Duration::days(1))
                .bind(signed_up + Duration::days(1))
                .fetch_one(pool)
                .await?;
                if first > 0 {
                    return Ok(false);
                }
            }
        }
        if self
            .billed
            .contains(&(id.clone(), due_day.year(), due_day.month()))
        {
            return Ok(false);
        }

        let price = i64::from(user.try_get::<i32, _>("price")?);
        let discount = i64::from(user.try_get::<Option<i32>, _>("discount")?.unwrap_or(0));
        let base = (price - discount).max(0);
        let rate = user.try_get::<i32, _>("ppnRate")?;
        let taxed = user.try_get::<bool, _>("ppnActive")? && rate > 0;
        let addons = self.addons.get(&id).map(Vec::as_slice).unwrap_or_default();
        let extra: i64 = addons.iter().map(|a| a.amount).sum();
        let amount = if taxed { with_tax(base, rate) } else { base } + extra;

        let invoice = row_id()?;
        let number = format!(
            "INV-{}-{}",
            today.format("%Y%m%d"),
            hex(&random::<3>()?).to_uppercase()
        );
        let token = hex(&random::<32>()?);
        let link = format!("{}/pay/{token}", self.base_url);

        let mut transaction = pool.begin().await?;
        let existing: Option<String> = sqlx::query_scalar(
            "SELECT id FROM invoices WHERE userId = ? AND invoiceType IN ('MONTHLY', 'RENEWAL')
                AND dueDate >= ? AND dueDate <= ? AND status <> 'CANCELLED' LIMIT 1",
        )
        .bind(&id)
        .bind(self.calendar.start_of(first_of(due_day)))
        .bind(self.calendar.end_of(last_of(due_day)))
        .fetch_optional(&mut *transaction)
        .await?;
        if existing.is_some() {
            return Ok(false);
        }
        let inserted = sqlx::query(
            "INSERT INTO invoices (id, invoiceNumber, userId, amount, baseAmount, addonAmount, taxRate, dueDate,
                status, invoiceType, customerName, customerPhone, customerEmail, customerUsername,
                paymentToken, paymentLink, createdAt, updatedAt)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, 'PENDING', ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&invoice)
        .bind(&number)
        .bind(&id)
        .bind(amount)
        .bind(base)
        .bind(extra)
        .bind(taxed.then_some(rate))
        .bind(due)
        .bind(kind)
        .bind(text(user, "name"))
        .bind(text(user, "phone"))
        .bind(text(user, "email").filter(|v| !v.is_empty()))
        .bind(text(user, "username"))
        .bind(&token)
        .bind(&link)
        .bind(self.now)
        .bind(self.now)
        .execute(&mut *transaction)
        .await;
        match inserted {
            Ok(_) => {}
            // Someone else raised it, or the random number is taken: the next run tries again.
            Err(sqlx::Error::Database(error)) if error.is_unique_violation() => return Ok(false),
            Err(error) => return Err(error),
        }
        for addon in addons {
            sqlx::query(
                "INSERT INTO invoice_addons (id, invoice_id, addon_type_id, addonName, amount) VALUES (?, ?, ?, ?, ?)",
            )
            .bind(row_id()?)
            .bind(&invoice)
            .bind(&addon.kind)
            .bind(&addon.name)
            .bind(addon.amount)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;

        let bill = push::Billed {
            invoice: &number,
            amount,
            plan: text(user, "plan"),
            due,
        };
        push::invoice_created(self.state, &id, bill, &self.calendar.company).await;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn billing_days_are_clamped_and_tax_rounds_half_up() {
        let day = |y, m, d| NaiveDate::from_ymd_opt(y, m, d).unwrap_or_default();
        assert_eq!(billing_date(day(2027, 2, 10), Some(31)), day(2027, 2, 28));
        assert_eq!(billing_date(day(2026, 12, 10), None), day(2026, 12, 1));
        assert_eq!(billing_date(day(2026, 12, 10), Some(0)), day(2026, 12, 1));
        assert_eq!(last_of(day(2026, 12, 5)), day(2026, 12, 31));
        assert_eq!(with_tax(100_005, 11), 111_006);
        assert_eq!(with_tax(50, 11), 56);
    }
}

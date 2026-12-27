//! `runInvoiceReminder`: WhatsApp and push for unpaid invoices, on the days and from the hour set in the reminder
//! settings. Each channel is attempted once per invoice and scheduled day, claimed in `invoices.sentReminders`
//! (`w:<day>`, `e:<day>`, `p:<day>`) with the same keys the legacy backend uses, so the two never repeat each other.
//!
//! E-mail is not sent by this backend yet: its `e:` claims are left alone and the result says so.

use std::time::{Duration, Instant};

use chrono::{DateTime, NaiveDateTime, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector_pay::text,
    collector_setoran::now_ms,
    collector_users::{bank_accounts_text, long_date, render, thousands},
    push, whatsapp,
};

/// Room to finish cleanly inside the runner's own limit; the rest goes out with the next run.
const RUN_BUDGET: Duration = Duration::from_secs(50 * 60);
const DAY_MS: i64 = 86_400_000;

struct Schedule {
    enabled: bool,
    days: Vec<i64>,
    time: String,
    batch_size: i64,
    batch_delay: u64,
    randomize: bool,
}

/// `JSON.parse(x).map(Number)`, keeping whole days from -30 to 30; anything that is not a list keeps the defaults.
fn days_of(raw: Option<&str>) -> Vec<i64> {
    let Some(Value::Array(list)) = raw.and_then(|r| serde_json::from_str(r).ok()) else {
        return vec![-7, -5, -3, 0];
    };
    list.iter()
        .filter_map(|v| match v {
            Value::Number(n) => n.as_f64(),
            Value::String(s) if s.trim().is_empty() => Some(0.0),
            Value::String(s) => s.trim().parse::<f64>().ok(),
            Value::Bool(b) => Some(f64::from(u8::from(*b))),
            Value::Null => Some(0.0),
            _ => None,
        })
        .filter(|n| n.fract() == 0.0 && (-30.0..=30.0).contains(n))
        .map(|n| n as i64)
        .collect()
}

fn hour_minute(raw: Option<String>) -> String {
    raw.filter(|t| {
        let b = t.as_bytes();
        b.len() == 5
            && b.iter().enumerate().all(|(i, c)| {
                if i == 2 {
                    *c == b':'
                } else {
                    c.is_ascii_digit()
                }
            })
    })
    .unwrap_or_else(|| "09:00".to_owned())
}

async fn schedule(pool: &MySqlPool) -> Result<Schedule, sqlx::Error> {
    let row = sqlx::query(
        "SELECT enabled, reminderDays, reminderTime, batchSize, batchDelay, randomize
           FROM whatsapp_reminder_settings LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(Schedule {
            enabled: true,
            days: days_of(None),
            time: hour_minute(None),
            batch_size: 10,
            batch_delay: 60,
            randomize: true,
        });
    };
    Ok(Schedule {
        enabled: row.try_get("enabled")?,
        days: days_of(text(&row, "reminderDays").as_deref()),
        time: hour_minute(text(&row, "reminderTime")),
        batch_size: i64::from(row.try_get::<i32, _>("batchSize")?).max(1),
        batch_delay: u64::try_from(row.try_get::<i32, _>("batchDelay")?).unwrap_or(0),
        randomize: row.try_get("randomize")?,
    })
}

/// Whole calendar days from today to the due date (positive = before due).
fn days_until(clock: &CompanyClock, due: NaiveDateTime, now: NaiveDateTime) -> i64 {
    (clock.today(due.and_utc()) - clock.today(now.and_utc())).num_days()
}

fn day_label(day: i64) -> String {
    match day {
        0 => "hari H".to_owned(),
        d if d < 0 => format!("H{d}"),
        d => format!("H+{d}"),
    }
}

/// The claims already on an invoice; anything unreadable counts as none.
fn claims(raw: Option<String>) -> Vec<Value> {
    match raw.and_then(|r| serde_json::from_str(&r).ok()) {
        Some(Value::Array(list)) => list,
        _ => Vec::new(),
    }
}

/// Marks `key` as sent. False when it already was, the old format (the bare day number) included.
async fn claim(pool: &MySqlPool, invoice: &str, key: &str, day: i64) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    let raw: Option<Option<String>> =
        sqlx::query_scalar("SELECT sentReminders FROM invoices WHERE id = ? FOR UPDATE")
            .bind(invoice)
            .fetch_optional(&mut *tx)
            .await?;
    let mut sent = claims(raw.flatten());
    if sent
        .iter()
        .any(|v| v.as_str() == Some(key) || v.as_i64() == Some(day))
    {
        return Ok(false);
    }
    sent.push(Value::String(key.to_owned()));
    store(&mut tx, invoice, sent).await?;
    tx.commit().await?;
    Ok(true)
}

/// Undoes a claim when nothing was sent for lack of a template. A failure here only keeps it blocked today.
async fn release(pool: &MySqlPool, invoice: &str, key: &str) {
    let undo = async {
        let mut tx = pool.begin().await?;
        let raw: Option<Option<String>> =
            sqlx::query_scalar("SELECT sentReminders FROM invoices WHERE id = ? FOR UPDATE")
                .bind(invoice)
                .fetch_optional(&mut *tx)
                .await?;
        let mut sent = claims(raw.flatten());
        sent.retain(|v| v.as_str() != Some(key));
        store(&mut tx, invoice, sent).await?;
        tx.commit().await
    };
    let undone: Result<(), sqlx::Error> = undo.await;
    if let Err(error) = undone {
        tracing::warn!(%error, "reminder claim not released");
    }
}

async fn store(
    tx: &mut sqlx::Transaction<'_, sqlx::MySql>,
    invoice: &str,
    sent: Vec<Value>,
) -> Result<(), sqlx::Error> {
    sqlx::query("UPDATE invoices SET sentReminders = ?, updatedAt = ? WHERE id = ?")
        .bind(Value::Array(sent).to_string())
        .bind(now_ms())
        .bind(invoice)
        .execute(&mut **tx)
        .await?;
    Ok(())
}

#[derive(Default)]
struct Reasons {
    already_sent: usize,
    no_phone: usize,
    no_template: usize,
    wa_failed: usize,
}

pub(crate) struct Outcome {
    sent: usize,
    skipped: usize,
    total: usize,
    errors: Vec<String>,
    note: Option<String>,
    reasons: Option<Reasons>,
}

impl Outcome {
    fn nothing(note: String) -> Self {
        Self {
            sent: 0,
            skipped: 0,
            total: 0,
            errors: Vec::new(),
            note: Some(note),
            reasons: None,
        }
    }

    pub(crate) fn json(&self) -> Value {
        let mut out = json!({
            "sent": self.sent, "skipped": self.skipped, "total": self.total, "errors": self.errors,
        });
        if let Some(map) = out.as_object_mut() {
            if let Some(note) = &self.note {
                map.insert("note".to_owned(), json!(note));
            }
            if let Some(r) = &self.reasons {
                map.insert(
                    "reasons".to_owned(),
                    json!({
                        "alreadySent": r.already_sent, "noPhone": r.no_phone,
                        "noTemplate": r.no_template, "waFailed": r.wa_failed,
                    }),
                );
            }
        }
        out
    }
}

/// `isInitialInvoice`: a new customer's first bill is for the admin only.
fn first_bill(row: &MySqlRow) -> Result<bool, sqlx::Error> {
    if text(row, "invoiceType").as_deref() == Some("INSTALLATION") {
        return Ok(true);
    }
    let joined: Option<NaiveDateTime> = row.try_get("joined")?;
    let created: NaiveDateTime = row.try_get("createdAt")?;
    Ok(joined.is_some_and(|j| (created - j).num_milliseconds().abs() <= DAY_MS))
}

/// Where the unpaid invoices stand, when a run has nobody to remind.
async fn outlook(
    pool: &MySqlPool,
    clock: &CompanyClock,
    now: NaiveDateTime,
    days: &[i64],
) -> Result<String, sqlx::Error> {
    let dues: Vec<NaiveDateTime> =
        sqlx::query_scalar("SELECT dueDate FROM invoices WHERE status IN ('PENDING', 'OVERDUE')")
            .fetch_all(pool)
            .await?;
    if dues.is_empty() {
        return Ok(". Tidak ada invoice belum lunas".to_owned());
    }
    // Same sign as the settings: -3 = three days before the due date.
    let offsets: Vec<i64> = dues.iter().map(|d| -days_until(clock, *d, now)).collect();
    let overdue = offsets.iter().filter(|o| **o > 0).count();
    let mut parts = vec![format!(". Invoice belum lunas: {}", offsets.len())];
    if overdue > 0 {
        parts.push(if days.iter().any(|d| *d > 0) {
            format!("{overdue} sudah lewat jatuh tempo")
        } else {
            format!(
                "{overdue} sudah lewat jatuh tempo dan tidak akan diingatkan karena tidak ada hari H+ di pengaturan reminder"
            )
        });
    }
    let next = offsets
        .iter()
        .flat_map(|o| days.iter().filter(move |d| **d > *o).map(move |d| d - o))
        .min();
    if let Some(next) = next {
        let at = now + chrono::Duration::days(next);
        parts.push(format!(
            "reminder berikutnya {}",
            clock.today(at.and_utc()).format("%d/%m/%Y")
        ));
    }
    Ok(parts.join(", "))
}

fn shuffle<T>(items: &mut [T]) {
    for i in (1..items.len()).rev() {
        let mut bytes = [0u8; 8];
        if getrandom::fill(&mut bytes).is_err() {
            return;
        }
        let j = u64::from_le_bytes(bytes) % (i as u64 + 1);
        items.swap(i, usize::try_from(j).unwrap_or(0));
    }
}

/// The admin's "invoice-reminder" / "invoice-overdue" message. `Ok(None)` when no template is active.
async fn message(
    pool: &MySqlPool,
    clock: &CompanyClock,
    row: &MySqlRow,
    day: i64,
    company: &(String, String),
) -> Result<Option<String>, String> {
    let reminder = whatsapp::template(pool, "invoice-reminder").await;
    let overdue = whatsapp::template(pool, "invoice-overdue").await;
    let accounts: Option<Option<String>> =
        sqlx::query_scalar("SELECT CAST(bankAccounts AS CHAR) FROM companies LIMIT 1")
            .fetch_optional(pool)
            .await
            .map_err(|error| error.to_string())?;
    let accounts = bank_accounts_text(accounts.flatten())
        .ok_or_else(|| "daftar rekening tidak terbaca".to_owned())?;
    let Some(template) = (if day < 0 {
        overdue.or(reminder)
    } else {
        reminder
    }) else {
        return Ok(None);
    };
    let due: NaiveDateTime = row.try_get("dueDate").map_err(|error| error.to_string())?;
    let amount: i32 = row.try_get("amount").map_err(|error| error.to_string())?;
    let or_dash = |name: &str| {
        text(row, name)
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| "-".to_owned())
    };
    let left_ms =
        (due - DateTime::<Utc>::from(std::time::SystemTime::now()).naive_utc()).num_milliseconds();
    let remaining = (left_ms as f64 / DAY_MS as f64).ceil().max(0.0) as i64;
    Ok(Some(render(
        &template,
        &[
            ("customerName", name_of(row)),
            ("customerId", or_dash("customer_id")),
            ("username", or_dash("customerUsername")),
            ("profileName", or_dash("plan")),
            ("area", or_dash("area")),
            ("address", or_dash("address")),
            (
                "invoiceNumber",
                text(row, "invoiceNumber").unwrap_or_default(),
            ),
            ("amount", format!("Rp {}", thousands(i64::from(amount)))),
            ("dueDate", long_date(clock, due)),
            ("daysRemaining", remaining.to_string()),
            ("daysOverdue", (-day).max(0).to_string()),
            ("paymentLink", text(row, "paymentLink").unwrap_or_default()),
            ("bankAccounts", accounts),
            ("companyName", company.0.clone()),
            ("companyPhone", company.1.clone()),
        ],
    )))
}

fn name_of(row: &MySqlRow) -> String {
    text(row, "customerName")
        .filter(|v| !v.is_empty())
        .or_else(|| text(row, "customerUsername").filter(|v| !v.is_empty()))
        .unwrap_or_else(|| "Pelanggan".to_owned())
}

/// `manual`: started by an admin, so the send hour is not waited for.
pub(crate) async fn run(state: &AppState, manual: bool) -> Result<Outcome, sqlx::Error> {
    let started = Instant::now();
    let pool = &state.pool;
    let now = now_ms();
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    let schedule = schedule(pool).await?;

    if !schedule.enabled {
        return Ok(Outcome::nothing(
            "Reminder invoice dinonaktifkan di pengaturan".to_owned(),
        ));
    }
    if !manual && (now + clock.offset()).format("%H:%M").to_string() < schedule.time {
        return Ok(Outcome::nothing(format!(
            "Belum jam kirim ({})",
            schedule.time
        )));
    }
    let (Some(first), Some(last)) = (
        schedule.days.iter().min().copied(),
        schedule.days.iter().max().copied(),
    ) else {
        return Ok(Outcome::nothing(
            "Tidak ada hari reminder yang dipilih".to_owned(),
        ));
    };

    // Only invoices whose due date can be one of the scheduled offsets from today.
    let rows = sqlx::query(
        "SELECT i.id, i.invoiceNumber, i.amount, i.dueDate, i.customerName, i.customerPhone, i.customerUsername,
                i.customerEmail, i.paymentLink, i.userId, i.invoiceType, i.createdAt, u.createdAt AS joined,
                u.address, u.customer_id, u.email AS userEmail, p.name AS plan, a.name AS area
           FROM invoices i
           LEFT JOIN pppoe_users u ON u.id = i.userId
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE i.status IN ('PENDING', 'OVERDUE') AND i.dueDate >= ? AND i.dueDate <= ?
          ORDER BY i.id",
    )
    .bind(now - chrono::Duration::days(last + 1))
    .bind(now + chrono::Duration::days(1 - first))
    .fetch_all(pool)
    .await?;

    let providers: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM whatsapp_providers WHERE isActive = 1")
            .fetch_one(pool)
            .await?;
    let company = sqlx::query("SELECT name, phone FROM companies LIMIT 1")
        .fetch_optional(pool)
        .await?
        .map(|row| {
            (
                text(&row, "name").unwrap_or_default(),
                text(&row, "phone").unwrap_or_default(),
            )
        })
        .unwrap_or_default();
    let email_wanted: bool = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM (SELECT enabled, notifyInvoice FROM email_settings LIMIT 1) s
          WHERE s.enabled = 1 AND s.notifyInvoice = 1",
    )
    .fetch_one(pool)
    .await?
        > 0;
    let gateway = state.whatsapp.as_ref().filter(|_| providers > 0);

    let mut due: Vec<(&MySqlRow, i64)> = Vec::new();
    for row in &rows {
        let day = days_until(&clock, row.try_get("dueDate")?, now);
        if !first_bill(row)? && schedule.days.contains(&-day) {
            due.push((row, day));
        }
    }
    if schedule.randomize {
        shuffle(&mut due);
    }

    let mut errors = Vec::new();
    let (mut sent, mut skipped, mut in_batch) = (0, 0, 0);
    let mut stopped_early = false;
    let mut reasons = Reasons::default();

    for &(row, day) in &due {
        if started.elapsed() > RUN_BUDGET {
            stopped_early = true;
            break;
        }
        let id: String = row.try_get("id")?;
        let number = text(row, "invoiceNumber").unwrap_or_default();
        let mut any = false;
        // One invoice that fails is noted; the others still get their reminder.
        let one: Result<(), sqlx::Error> = async {
            let phone = text(row, "customerPhone").filter(|v| !v.is_empty());
            match (gateway, phone) {
                (Some(_), None) => reasons.no_phone += 1,
                (Some(client), Some(phone)) => {
                    let key = format!("w:{day}");
                    if !claim(pool, &id, &key, day).await? {
                        reasons.already_sent += 1;
                    } else {
                        // Paced by the batch settings, to stay clear of provider bans.
                        if in_batch >= schedule.batch_size {
                            tokio::time::sleep(Duration::from_secs(schedule.batch_delay)).await;
                            in_batch = 0;
                        }
                        let outcome = match message(pool, &clock, row, day, &company).await {
                            Ok(Some(body)) => whatsapp::send_message(pool, client, &phone, &body)
                                .await
                                .map(|()| true),
                            Ok(None) => Ok(false),
                            Err(error) => Err(error),
                        };
                        // A failed attempt counts in the batch too.
                        in_batch += 1;
                        match outcome {
                            Ok(true) => {
                                any = true;
                            }
                            Ok(false) => {
                                reasons.no_template += 1;
                                release(pool, &id, &key).await;
                            }
                            Err(error) => {
                                // The claim stays: a failed reminder is not sent again by itself.
                                reasons.wa_failed += 1;
                                errors.push(format!("{number} WA: {error}"));
                            }
                        }
                    }
                }
                (None, _) => {}
            }
            let user = text(row, "userId").filter(|v| !v.is_empty());
            if let Some(user) = user
                && claim(pool, &id, &format!("p:{day}"), day).await?
            {
                let amount: i32 = row.try_get("amount")?;
                let notice = push::Reminder {
                    name: name_of(row),
                    invoice: &number,
                    amount: i64::from(amount),
                    plan: text(row, "plan"),
                    due: row.try_get("dueDate")?,
                    days_overdue: (-day).max(0),
                    company: &company.0,
                    company_phone: &company.1,
                };
                push::invoice_reminder(state, &user, notice, &clock).await;
            }
            Ok(())
        }
        .await;
        if let Err(error) = one {
            tracing::error!(%error, invoice = %number, "invoice reminder failed");
            errors.push(format!("{number}: Internal server error"));
        }
        if any {
            sent += 1;
        } else {
            skipped += 1;
        }
    }

    let mut notes = Vec::new();
    if due.is_empty() {
        let mut days = schedule.days.clone();
        days.sort_unstable();
        let days = days
            .into_iter()
            .map(day_label)
            .collect::<Vec<_>>()
            .join(", ");
        notes.push(format!(
            "tidak ada invoice belum lunas yang jatuh tempo pada hari reminder ({days}) hari ini{}",
            outlook(pool, &clock, now, &schedule.days).await?
        ));
    }
    if providers == 0 {
        notes.push("tidak ada provider WhatsApp aktif".to_owned());
    } else if state.whatsapp.is_none() {
        notes.push("WhatsApp belum diaktifkan di backend Rust".to_owned());
    }
    for (count, what) in [
        (reasons.already_sent, "sudah dikirim hari ini"),
        (reasons.no_phone, "tanpa nomor HP"),
        (
            reasons.no_template,
            "gagal: template invoice-reminder/overdue tidak aktif",
        ),
        (
            reasons.wa_failed,
            "gagal dikirim WhatsApp dan tidak diulang otomatis; kirim manual dari Riwayat WhatsApp",
        ),
    ] {
        if count > 0 {
            notes.push(format!("{count} {what}"));
        }
    }
    notes.push(
        if email_wanted {
            "e-mail belum dikirim oleh backend Rust"
        } else {
            "email reminder nonaktif"
        }
        .to_owned(),
    );
    if stopped_early {
        notes.push("batas waktu tercapai, sisa dikirim di jalan berikutnya".to_owned());
    }
    Ok(Outcome {
        sent,
        skipped,
        total: due.len(),
        errors,
        note: Some(notes.join("; ")),
        reasons: Some(reasons),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn settings_that_cannot_be_read_keep_the_defaults() {
        assert_eq!(days_of(None), vec![-7, -5, -3, 0]);
        assert_eq!(days_of(Some("{}")), vec![-7, -5, -3, 0]);
        assert_eq!(days_of(Some(r#"[-3,"1",40,1.5,"x",null]"#)), vec![-3, 1, 0]);
        assert_eq!(hour_minute(Some("7:00".to_owned())), "09:00");
        assert_eq!(hour_minute(Some("07:30".to_owned())), "07:30");
        assert_eq!(day_label(0), "hari H");
        assert_eq!(day_label(-3), "H-3");
        assert_eq!(day_label(2), "H+2");
    }
}

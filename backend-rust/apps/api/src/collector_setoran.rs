//! Admin side of collector settlements: `GET /api/collector/setoran` (what each collector took in, per day or range,
//! with confirmations) and `GET /api/collector/setoran/unassigned` (paid bills no collector's settlement counts).

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{Query, State},
    http::{HeaderMap, StatusCode},
};
use chrono::{DateTime, NaiveDateTime, Timelike, Utc};
use salfanet_domain::period::{CompanyClock, lenient_day};
use serde_json::{Value, json};
use sqlx::{QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::{require, require_admin},
    body::{Body, text as body_text},
    collector::{INTERNAL, iso},
    collector_users::{Pairs, thousands},
    error::ApiError,
};

const MAX_RANGE_DAYS: i64 = 93;

fn first<'a>(query: &'a Pairs, name: &str) -> Option<&'a str> {
    query
        .iter()
        .find(|(k, _)| k == name)
        .map(|(_, v)| v.as_str())
}

/// `searchParams.get(name) || undefined`: an empty value counts as absent.
fn given<'a>(query: &'a Pairs, name: &str) -> Option<&'a str> {
    first(query, name).filter(|v| !v.is_empty())
}

/// `/^\d{4}-\d{2}-\d{2}$/`.
fn shaped(text: &str) -> bool {
    let b = text.as_bytes();
    b.len() == 10
        && b.iter().enumerate().all(|(i, c)| {
            if i == 4 || i == 7 {
                *c == b'-'
            } else {
                c.is_ascii_digit()
            }
        })
}

fn bad_request(message: &str) -> ApiError {
    ApiError::Rejected(StatusCode::BAD_REQUEST, message.to_owned())
}

fn text(row: &MySqlRow, name: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(name).ok().flatten()
}

fn when(row: &MySqlRow, name: &str) -> Option<NaiveDateTime> {
    row.try_get::<Option<NaiveDateTime>, _>(name).ok().flatten()
}

fn is_cash(method: &Option<String>) -> bool {
    method
        .as_deref()
        .is_none_or(|m| m.is_empty() || m == "cash")
}

struct Paid {
    id: String,
    number: Option<String>,
    amount: i64,
    method: Option<String>,
    paid_at: Option<NaiveDateTime>,
    paid_by: Option<String>,
    customer_name: Option<String>,
    customer_username: Option<String>,
    customer_phone: Option<String>,
    has_proof: bool,
    confirmed_by: Option<String>,
    confirmed_at: Option<NaiveDateTime>,
    customer_id: Option<String>,
    phone: Option<String>,
    address: Option<String>,
    area: Option<String>,
    profile: Option<String>,
}

type Confirmation = Option<(String, NaiveDateTime)>;

fn totals(rows: &[&Paid]) -> Value {
    let sum = |keep: &dyn Fn(&Paid) -> bool| {
        rows.iter()
            .filter(|r| keep(r))
            .map(|r| r.amount)
            .sum::<i64>()
    };
    json!({
        "invoice_count": rows.len(),
        "total_amount": sum(&|_| true),
        "cash_amount": sum(&|r| is_cash(&r.method)),
        "transfer_amount": sum(&|r| !is_cash(&r.method)),
    })
}

/// `GET /api/collector/setoran`
pub async fn setoran(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Pairs>,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["keuangan.view"]).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);

    let (from, to) = (given(&query, "from"), given(&query, "to"));
    let range = from.zip(to);
    if let Some((f, t)) = range
        && (!shaped(f) || !shaped(t) || f > t)
    {
        return Err(bad_request("Rentang tanggal tidak valid"));
    }
    let date = given(&query, "date");
    if let Some(d) = date
        && !shaped(d)
    {
        return Err(bad_request("Format tanggal harus YYYY-MM-DD"));
    }

    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let today = clock.today(Utc::now()).format("%Y-%m-%d").to_string();
    let first_day = range.map_or_else(
        || date.map_or(today.clone(), str::to_owned),
        |(f, _)| f.to_owned(),
    );
    let last_day = range.map_or_else(|| first_day.clone(), |(_, t)| t.to_owned());
    if let (Some(a), Some(b)) = (lenient_day(&first_day), lenient_day(&last_day))
        && (b - a).num_days() + 1 > MAX_RANGE_DAYS
    {
        return Err(bad_request(&format!(
            "Rentang paling lama {MAX_RANGE_DAYS} hari"
        )));
    }
    let Some((start, end)) = clock.days_lenient(&first_day, &last_day) else {
        return Err(ApiError::Failed(INTERNAL));
    };

    let rows = sqlx::query(
        "SELECT i.id, i.invoiceNumber, i.amount, i.paymentMethod, i.paidAt, i.paid_by_id, i.customerName,
                i.customerUsername, i.customerPhone, i.collectorProof, i.settlement_confirmed_by,
                i.settlement_confirmed_at, u.customer_id, u.phone AS user_phone, u.address,
                a.name AS area_name, p.name AS profile_name
           FROM invoices i
           LEFT JOIN pppoe_users u ON u.id = i.userId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
          WHERE i.status = 'PAID' AND i.paid_by_id IS NOT NULL AND i.paymentMethod <> 'discount'
            AND i.paidAt >= ? AND i.paidAt <= ?
          ORDER BY i.paidAt DESC",
    )
    .bind(start)
    .bind(end)
    .fetch_all(&state.pool)
    .await
    .map_err(fail)?;
    let paid: Vec<Paid> = rows
        .iter()
        .map(|r| {
            let nonempty = |name: &str| text(r, name).filter(|v| !v.is_empty());
            Paid {
                id: text(r, "id").unwrap_or_default(),
                number: text(r, "invoiceNumber"),
                amount: r.try_get::<i64, _>("amount").unwrap_or(0),
                method: text(r, "paymentMethod"),
                paid_at: when(r, "paidAt"),
                paid_by: text(r, "paid_by_id"),
                customer_name: text(r, "customerName"),
                customer_username: text(r, "customerUsername"),
                customer_phone: nonempty("customerPhone"),
                has_proof: nonempty("collectorProof").is_some(),
                confirmed_by: text(r, "settlement_confirmed_by"),
                confirmed_at: when(r, "settlement_confirmed_at"),
                customer_id: nonempty("customer_id"),
                phone: nonempty("user_phone"),
                address: nonempty("address"),
                area: nonempty("area_name"),
                profile: nonempty("profile_name"),
            }
        })
        .collect();

    // Active collectors, plus any deactivated one who still has payments in the period.
    let mut paid_ids: Vec<String> = paid.iter().filter_map(|p| p.paid_by.clone()).collect();
    paid_ids.sort();
    paid_ids.dedup();
    let mut sql = QueryBuilder::new(
        "SELECT id, name, username, isActive FROM admin_users WHERE role = 'COLLECTOR' AND (isActive = 1",
    );
    if !paid_ids.is_empty() {
        sql.push(" OR id IN (");
        let mut list = sql.separated(", ");
        for id in &paid_ids {
            list.push_bind(id.clone());
        }
        sql.push(")");
    }
    sql.push(") ORDER BY name ASC");
    let collectors = sql.build().fetch_all(&state.pool).await.map_err(fail)?;

    let records = sqlx::query(
        "SELECT collector_id, date, confirmed_by, confirmedAt FROM collector_settlement_confirmations
          WHERE date >= ? AND date <= ?",
    )
    .bind(&first_day)
    .bind(&last_day)
    .fetch_all(&state.pool)
    .await
    .map_err(fail)?;
    let mut record_of: HashMap<String, (String, NaiveDateTime)> = HashMap::new();
    let mut confirmer_ids: Vec<String> = Vec::new();
    for r in &records {
        if let (Some(c), Some(d), Some(by), Some(at)) = (
            text(r, "collector_id"),
            text(r, "date"),
            text(r, "confirmed_by"),
            when(r, "confirmedAt"),
        ) {
            confirmer_ids.push(by.clone());
            record_of.insert(format!("{c}|{d}"), (by, at));
        }
    }
    confirmer_ids.extend(paid.iter().filter_map(|p| p.confirmed_by.clone()));
    confirmer_ids.sort();
    confirmer_ids.dedup();
    let mut admin_name: HashMap<String, String> = HashMap::new();
    if !confirmer_ids.is_empty() {
        let mut sql = QueryBuilder::new("SELECT id, name FROM admin_users WHERE id IN (");
        let mut list = sql.separated(", ");
        for id in &confirmer_ids {
            list.push_bind(id.clone());
        }
        sql.push(")");
        for r in sql.build().fetch_all(&state.pool).await.map_err(fail)? {
            if let Some(id) = text(&r, "id") {
                admin_name.insert(
                    id,
                    text(&r, "name")
                        .filter(|n| !n.is_empty())
                        .unwrap_or_else(|| "Admin".into()),
                );
            }
        }
    }
    let name_of = |id: &str| {
        admin_name
            .get(id)
            .cloned()
            .unwrap_or_else(|| "Admin".into())
    };
    let day_of = |at: NaiveDateTime| {
        clock
            .today(DateTime::from_naive_utc_and_offset(at, Utc))
            .format("%Y-%m-%d")
            .to_string()
    };

    // A payment is confirmed on its own, or because its collector's day was.
    let confirmation_of = |p: &Paid| -> Confirmation {
        if let (Some(by), Some(at)) = (&p.confirmed_by, p.confirmed_at) {
            return Some((name_of(by), at));
        }
        let (Some(at), Some(collector)) = (p.paid_at, &p.paid_by) else {
            return None;
        };
        record_of
            .get(&format!("{collector}|{}", day_of(at)))
            .map(|(by, at)| (name_of(by), *at))
    };
    // A group counts as confirmed when every payment is; the latest confirmation stands for it.
    let group_confirmation = |rows: &[&Paid]| -> Confirmation {
        if rows.is_empty() {
            return None;
        }
        let all: Vec<Confirmation> = rows.iter().map(|p| confirmation_of(p)).collect();
        if all.iter().any(Option::is_none) {
            return None;
        }
        let mut latest = all[0].clone();
        for c in all.into_iter().skip(1) {
            if let (Some(current), Some(candidate)) = (&latest, &c)
                && candidate.1 > current.1
            {
                latest = c;
            }
        }
        latest
    };
    let confirmed = |c: &Confirmation| -> (Value, Value) {
        c.as_ref().map_or((Value::Null, Value::Null), |(by, at)| {
            (json!(by), json!(iso(Some(*at))))
        })
    };

    let is_range = range.is_some();
    let result: Vec<Value> = collectors
        .iter()
        .map(|c| {
            let id = text(c, "id").unwrap_or_default();
            let own: Vec<&Paid> = paid.iter().filter(|p| p.paid_by.as_deref() == Some(id.as_str())).collect();
            let (by, at) = if is_range { (Value::Null, Value::Null) } else { confirmed(&group_confirmation(&own)) };
            let mut item = json!({
                "collector_id": id,
                "collector_name": text(c, "name"),
                "collector_username": text(c, "username"),
                "is_active": c.try_get::<bool, _>("isActive").unwrap_or(false),
                "confirmed_by": by,
                "confirmed_at": at,
                "invoices": own.iter().map(|p| {
                    let (by, at) = confirmed(&confirmation_of(p));
                    json!({
                        "id": p.id, "invoiceNumber": p.number, "amount": p.amount, "paymentMethod": p.method,
                        "paidAt": iso(p.paid_at), "customerName": p.customer_name,
                        "customerUsername": p.customer_username, "customerId": p.customer_id,
                        "phone": p.phone.clone().or_else(|| p.customer_phone.clone()),
                        "address": p.address, "areaName": p.area, "profileName": p.profile,
                        "has_proof": p.has_proof, "confirmed_by": by, "confirmed_at": at,
                    })
                }).collect::<Vec<_>>(),
            });
            if let Some(o) = item.as_object_mut() {
                if let Some(t) = totals(&own).as_object() {
                    o.extend(t.clone());
                }
                if is_range {
                    let mut days: Vec<String> = own.iter().filter_map(|p| p.paid_at.map(day_of)).collect();
                    days.sort();
                    days.dedup();
                    days.reverse();
                    let list: Vec<Value> = days
                        .iter()
                        .map(|day| {
                            let rows: Vec<&Paid> = own
                                .iter()
                                .copied()
                                .filter(|p| p.paid_at.map(day_of).as_deref() == Some(day.as_str()))
                                .collect();
                            let (by, at) = confirmed(&group_confirmation(&rows));
                            let mut entry = totals(&rows);
                            if let Some(e) = entry.as_object_mut() {
                                e.insert("date".into(), json!(day));
                                e.insert("confirmed_by".into(), by);
                                e.insert("confirmed_at".into(), at);
                            }
                            entry
                        })
                        .collect();
                    o.insert("days".into(), Value::Array(list));
                }
            }
            item
        })
        .collect();
    Ok(Json(Value::Array(result)))
}

/// The legacy `new Date()`: millisecond precision, which is what the DATETIME(3) columns hold.
pub(crate) fn now_ms() -> NaiveDateTime {
    let now = Utc::now().naive_utc();
    now.with_nanosecond(now.nanosecond() / 1_000_000 * 1_000_000)
        .unwrap_or(now)
}

fn rupiah(value: i64) -> String {
    format!("Rp {}", thousands(value))
}

fn clip(text: &str, chars: usize) -> String {
    text.chars().take(chars).collect()
}

/// `notifyCollector`: the row for the collector's bell. The legacy side also sends a web push and an FCM message;
/// those two are not in Rust yet, so a collector gets the row but no phone banner. Best effort, like the legacy one.
/// `notifyAdmins` without the pushes: the row for the admin bell. Best effort, like the legacy call.
pub(crate) async fn notify_admins(
    pool: &sqlx::MySqlPool,
    kind: &str,
    title: &str,
    message: &str,
    link: &str,
) {
    let stored = sqlx::query(
        "INSERT INTO notifications (id, type, title, message, link, isRead, createdAt) VALUES (?, ?, ?, ?, ?, 0, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(kind)
    .bind(title)
    .bind(message)
    .bind(link)
    .bind(now_ms())
    .execute(pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the admin notification");
    }
}

pub(crate) async fn notify(
    pool: &sqlx::MySqlPool,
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
    .bind(now_ms())
    .execute(pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the collector notification");
    }
}

#[derive(Clone, Copy)]
enum Notice {
    Confirmed,
    Unconfirmed,
}

/// `notifyCollectorsOfPayments`: one notification per collector for a batch of payments.
async fn notify_payments(pool: &sqlx::MySqlPool, rows: &[(String, i64)], notice: Notice) {
    let mut by_collector: std::collections::BTreeMap<&str, (i64, i64)> =
        std::collections::BTreeMap::new();
    for (collector, amount) in rows {
        let entry = by_collector.entry(collector.as_str()).or_default();
        entry.0 += 1;
        entry.1 += amount;
    }
    for (collector, (count, amount)) in by_collector {
        let (kind, title, message) = match notice {
            Notice::Confirmed => (
                "settlement_confirmed",
                "Setoran dikonfirmasi",
                format!(
                    "{count} pembayaran, {}, sudah dicocokkan dan dikonfirmasi admin.",
                    rupiah(amount)
                ),
            ),
            Notice::Unconfirmed => (
                "settlement_unconfirmed",
                "Konfirmasi setoran dibatalkan",
                format!(
                    "Konfirmasi {count} pembayaran ({}) dibatalkan admin. Hubungi admin jika ada yang perlu dicocokkan ulang.",
                    rupiah(amount)
                ),
            ),
        };
        notify(
            pool,
            collector,
            kind,
            title,
            &message,
            "/collector/settlements",
        )
        .await;
    }
}

/// `POST /api/collector/setoran/confirm`: confirm, or take back the confirmation of, several payments at once.
pub async fn confirm_invoices(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["keuangan.edit"]).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(INTERNAL))?;
    let ids: Vec<String> = match body.get("invoiceIds") {
        Some(Value::Array(list)) if !list.is_empty() && list.iter().all(Value::is_string) => list
            .iter()
            .filter_map(|v| v.as_str().map(str::to_owned))
            .collect(),
        _ => return Err(bad_request("invoiceIds harus berisi minimal satu invoice")),
    };
    if ids.len() > 500 {
        return Err(bad_request("Paling banyak 500 pembayaran sekali proses"));
    }
    let Some(Value::Bool(confirm)) = body.get("confirm") else {
        return Err(bad_request("confirm harus true atau false"));
    };
    let confirm = *confirm;

    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let mut sql = QueryBuilder::new(
        "SELECT id, paid_by_id, paidAt, amount, settlement_confirmed_at FROM invoices
          WHERE status = 'PAID' AND paid_by_id IS NOT NULL AND paymentMethod <> 'discount' AND id IN (",
    );
    let mut list = sql.separated(", ");
    for id in &ids {
        list.push_bind(id.clone());
    }
    sql.push(")");
    let rows = sql.build().fetch_all(&state.pool).await.map_err(fail)?;
    if rows.is_empty() {
        return Ok(Json(json!({ "success": true, "updated": 0 })));
    }
    let found: Vec<String> = rows.iter().filter_map(|r| text(r, "id")).collect();
    // Whom to tell: only payments whose state actually changes.
    let changing: Vec<(String, i64)> = rows
        .iter()
        .filter(|r| !confirm || when(r, "settlement_confirmed_at").is_none())
        .filter_map(|r| {
            Some((
                text(r, "paid_by_id")?,
                r.try_get::<i64, _>("amount").unwrap_or(0),
            ))
        })
        .collect();

    let now = now_ms();
    let mut tx = state.pool.begin().await.map_err(fail)?;
    if !confirm {
        // Taking one payment out of a confirmed day first spreads the day's confirmation onto its payments.
        let mut days: Vec<(String, String)> = rows
            .iter()
            .filter_map(|r| {
                let at = when(r, "paidAt")?;
                Some((text(r, "paid_by_id")?, day_string(&clock, at)))
            })
            .collect();
        days.sort();
        days.dedup();
        if !days.is_empty() {
            let mut sql = QueryBuilder::new(
                "SELECT collector_id, date, confirmed_by, confirmedAt FROM collector_settlement_confirmations WHERE ",
            );
            for (i, (collector, date)) in days.iter().enumerate() {
                if i > 0 {
                    sql.push(" OR ");
                }
                sql.push("(collector_id = ").push_bind(collector.clone());
                sql.push(" AND date = ").push_bind(date.clone()).push(")");
            }
            let records = sql.build().fetch_all(&mut *tx).await.map_err(fail)?;
            for record in &records {
                let (Some(collector), Some(date)) =
                    (text(record, "collector_id"), text(record, "date"))
                else {
                    continue;
                };
                let Some((start, end)) = clock.days_lenient(&date, &date) else {
                    return Err(ApiError::Failed(INTERNAL));
                };
                sqlx::query(
                    "UPDATE invoices SET settlement_confirmed_by = ?, settlement_confirmed_at = ?, updatedAt = ?
                      WHERE paid_by_id = ? AND status = 'PAID' AND settlement_confirmed_at IS NULL
                        AND paidAt >= ? AND paidAt <= ?",
                )
                .bind(text(record, "confirmed_by"))
                .bind(when(record, "confirmedAt"))
                .bind(now)
                .bind(&collector)
                .bind(start)
                .bind(end)
                .execute(&mut *tx)
                .await
                .map_err(fail)?;
                sqlx::query("DELETE FROM collector_settlement_confirmations WHERE collector_id = ? AND date = ?")
                    .bind(&collector)
                    .bind(&date)
                    .execute(&mut *tx)
                    .await
                    .map_err(fail)?;
            }
        }
        let mut sql = QueryBuilder::new(
            "UPDATE invoices SET settlement_confirmed_by = NULL, settlement_confirmed_at = NULL, updatedAt = ",
        );
        sql.push_bind(now).push(" WHERE id IN (");
        let mut list = sql.separated(", ");
        for id in &found {
            list.push_bind(id.clone());
        }
        sql.push(")");
        sql.build().execute(&mut *tx).await.map_err(fail)?;
    } else {
        let mut sql = QueryBuilder::new("UPDATE invoices SET settlement_confirmed_by = ");
        sql.push_bind(admin.id.clone())
            .push(", settlement_confirmed_at = ")
            .push_bind(now)
            .push(", updatedAt = ")
            .push_bind(now)
            .push(" WHERE settlement_confirmed_at IS NULL AND id IN (");
        let mut list = sql.separated(", ");
        for id in &found {
            list.push_bind(id.clone());
        }
        sql.push(")");
        sql.build().execute(&mut *tx).await.map_err(fail)?;
    }
    tx.commit().await.map_err(fail)?;

    notify_payments(
        &state.pool,
        &changing,
        if confirm {
            Notice::Confirmed
        } else {
            Notice::Unconfirmed
        },
    )
    .await;
    Ok(Json(json!({ "success": true, "updated": found.len() })))
}

fn day_string(clock: &CompanyClock, at: NaiveDateTime) -> String {
    clock
        .today(DateTime::from_naive_utc_and_offset(at, Utc))
        .format("%Y-%m-%d")
        .to_string()
}

/// `setDayConfirmation`: the day's confirmation written onto that collector's payments of the day.
async fn set_day_confirmation(
    state: &AppState,
    collector: &str,
    date: &str,
    confirm: bool,
    admin_id: &str,
) -> Result<(), ApiError> {
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let Some((start, end)) = clock.days_lenient(date, date) else {
        return Err(ApiError::Failed(INTERNAL));
    };
    let mut sql = QueryBuilder::new(
        "SELECT paid_by_id, amount FROM invoices WHERE status = 'PAID' AND paid_by_id = ",
    );
    sql.push_bind(collector.to_owned())
        .push(" AND paidAt >= ")
        .push_bind(start)
        .push(" AND paidAt <= ")
        .push_bind(end);
    if confirm {
        sql.push(" AND settlement_confirmed_at IS NULL");
    }
    let affected: Vec<(String, i64)> = sql
        .build()
        .fetch_all(&state.pool)
        .await
        .map_err(fail)?
        .iter()
        .filter_map(|r| {
            Some((
                text(r, "paid_by_id")?,
                r.try_get::<i64, _>("amount").unwrap_or(0),
            ))
        })
        .collect();
    let now = now_ms();
    if confirm {
        sqlx::query(
            "UPDATE invoices SET settlement_confirmed_by = ?, settlement_confirmed_at = ?, updatedAt = ?
              WHERE paid_by_id = ? AND status = 'PAID' AND paidAt >= ? AND paidAt <= ?
                AND settlement_confirmed_at IS NULL",
        )
        .bind(admin_id)
        .bind(now)
        .bind(now)
        .bind(collector)
        .bind(start)
        .bind(end)
        .execute(&state.pool)
        .await
        .map_err(fail)?;
    } else {
        sqlx::query(
            "UPDATE invoices SET settlement_confirmed_by = NULL, settlement_confirmed_at = NULL, updatedAt = ?
              WHERE paid_by_id = ? AND status = 'PAID' AND paidAt >= ? AND paidAt <= ?",
        )
        .bind(now)
        .bind(collector)
        .bind(start)
        .bind(end)
        .execute(&state.pool)
        .await
        .map_err(fail)?;
    }
    notify_payments(
        &state.pool,
        &affected,
        if confirm {
            Notice::Confirmed
        } else {
            Notice::Unconfirmed
        },
    )
    .await;
    Ok(())
}

/// `POST /api/collector/confirm-settlement`: confirm a collector's day.
pub async fn confirm_day(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["keuangan.edit"]).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(INTERNAL))?;
    if !body.has("collectorId") || !body.has("date") {
        return Err(bad_request("collectorId and date are required"));
    }
    let (Ok(Some(collector)), Ok(Some(date))) =
        (body_text(&body, "collectorId"), body_text(&body, "date"))
    else {
        return Err(ApiError::Failed(INTERNAL));
    };

    let now = now_ms();
    let existing: Option<(String,)> = sqlx::query_as(
        "SELECT id FROM collector_settlement_confirmations WHERE collector_id = ? AND date = ?",
    )
    .bind(&collector)
    .bind(&date)
    .fetch_optional(&state.pool)
    .await
    .map_err(fail)?;
    let id = if let Some((id,)) = existing {
        sqlx::query("UPDATE collector_settlement_confirmations SET confirmed_by = ?, confirmedAt = ? WHERE id = ?")
            .bind(&admin.id)
            .bind(now)
            .bind(&id)
            .execute(&state.pool)
            .await
            .map_err(fail)?;
        id
    } else {
        let id = uuid::Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO collector_settlement_confirmations (id, collector_id, date, confirmed_by, confirmedAt, createdAt)
             VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&id)
        .bind(&collector)
        .bind(&date)
        .bind(&admin.id)
        .bind(now)
        .bind(now)
        .execute(&state.pool)
        .await
        .map_err(fail)?;
        id
    };
    set_day_confirmation(&state, &collector, &date, true, &admin.id).await?;
    Ok(Json(json!({ "success": true, "id": id })))
}

/// `DELETE /api/collector/confirm-settlement?collectorId=&date=`: take a day's confirmation back.
pub async fn unconfirm_day(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Pairs>,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["keuangan.edit"]).await?;
    let (Some(collector), Some(date)) = (given(&query, "collectorId"), given(&query, "date"))
    else {
        return Err(bad_request("collectorId and date are required"));
    };
    sqlx::query(
        "DELETE FROM collector_settlement_confirmations WHERE collector_id = ? AND date = ?",
    )
    .bind(collector)
    .bind(date)
    .execute(&state.pool)
    .await
    .map_err(|_| ApiError::Failed(INTERNAL))?;
    set_day_confirmation(&state, collector, date, false, &admin.id).await?;
    Ok(Json(json!({ "success": true })))
}

/// JavaScript's `String(value)` for what a JSON body can hold.
fn js_string(value: &Value) -> String {
    match value {
        Value::String(s) => s.clone(),
        Value::Null => "null".into(),
        Value::Array(items) => items.iter().map(js_string).collect::<Vec<_>>().join(","),
        Value::Object(_) => "[object Object]".into(),
        other => other.to_string(),
    }
}

/// `POST /api/collector/setoran/unassigned`: attribute a paid bill nobody had claimed to a collector.
pub async fn assign(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["keuangan.edit"]).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(INTERNAL))?;
    if !body.has("invoiceId") || !body.has("collectorId") {
        return Err(bad_request("invoiceId dan collectorId wajib diisi"));
    }
    let collector_id = body.get("collectorId").map(js_string).unwrap_or_default();
    let invoice_id = body.get("invoiceId").map(js_string).unwrap_or_default();
    let collector: Option<(String,)> = sqlx::query_as(
        "SELECT id FROM admin_users WHERE id = ? AND role = 'COLLECTOR' AND isActive = 1 LIMIT 1",
    )
    .bind(&collector_id)
    .fetch_optional(&state.pool)
    .await
    .map_err(fail)?;
    let Some((collector,)) = collector else {
        return Err(bad_request("Kolektor tidak ditemukan atau tidak aktif"));
    };
    let claimed = sqlx::query(
        "UPDATE invoices SET paid_by_id = ?, paymentMethod = 'cash', updatedAt = ?
          WHERE id = ? AND status = 'PAID' AND paid_by_id IS NULL",
    )
    .bind(&collector)
    .bind(now_ms())
    .bind(&invoice_id)
    .execute(&state.pool)
    .await
    .map_err(fail)?;
    if claimed.rows_affected() == 0 {
        return Err(ApiError::Rejected(
            StatusCode::CONFLICT,
            "Invoice tidak ditemukan, belum lunas, atau sudah punya kolektor".to_owned(),
        ));
    }
    let invoice =
        sqlx::query("SELECT invoiceNumber, customerName, amount FROM invoices WHERE id = ?")
            .bind(&invoice_id)
            .fetch_optional(&state.pool)
            .await
            .map_err(fail)?;
    let pick = |name: &str, fallback: &str| {
        invoice
            .as_ref()
            .and_then(|r| text(r, name))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| fallback.to_owned())
    };
    let amount = invoice
        .as_ref()
        .and_then(|r| r.try_get::<i64, _>("amount").ok())
        .unwrap_or(0);
    let message = format!(
        "{} ({}, {}) dicatat admin sebagai setoran Anda.",
        pick("customerName", "Pelanggan"),
        pick("invoiceNumber", "invoice"),
        rupiah(amount)
    );
    notify(
        &state.pool,
        &collector,
        "payment_assigned",
        "Pembayaran dicatat ke Anda",
        &message,
        "/collector/settlements",
    )
    .await;
    Ok(Json(json!({ "success": true })))
}

/// `GET /api/collector/setoran/unassigned`: paid bills nobody's settlement counts.
pub async fn unassigned(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Pairs>,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["keuangan.view"]).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let today = clock.today(Utc::now()).format("%Y-%m-%d").to_string();
    let date = given(&query, "date");
    let from = given(&query, "from").or(date).map_or(today, str::to_owned);
    let to = given(&query, "to")
        .or(date)
        .map_or_else(|| from.clone(), str::to_owned);
    if !shaped(&from) || !shaped(&to) || from > to {
        return Err(bad_request("Rentang tanggal tidak valid"));
    }
    let Some((start, end)) = clock.days_lenient(&from, &to) else {
        return Err(ApiError::Failed(INTERNAL));
    };
    let rows = sqlx::query(
        "SELECT id, invoiceNumber, amount, paymentMethod, paidAt, customerName, customerUsername FROM invoices i
          WHERE status = 'PAID' AND paid_by_id IS NULL AND invoiceType <> 'TOPUP'
            AND (paymentMethod IS NULL OR paymentMethod IN ('cash', 'transfer'))
            AND paidAt >= ? AND paidAt <= ?
            AND NOT EXISTS (SELECT 1 FROM manual_payments m WHERE m.invoiceId = i.id)
          ORDER BY paidAt DESC LIMIT 500",
    )
    .bind(start)
    .bind(end)
    .fetch_all(&state.pool)
    .await
    .map_err(fail)?;
    let total: i64 = rows
        .iter()
        .map(|r| r.try_get::<i64, _>("amount").unwrap_or(0))
        .sum();
    let invoices: Vec<Value> = rows
        .iter()
        .map(|r| {
            json!({
                "id": text(r, "id"), "invoiceNumber": text(r, "invoiceNumber"),
                "amount": r.try_get::<i64, _>("amount").unwrap_or(0), "paymentMethod": text(r, "paymentMethod"),
                "paidAt": iso(when(r, "paidAt")), "customerName": text(r, "customerName"),
                "customerUsername": text(r, "customerUsername"),
            })
        })
        .collect();
    Ok(Json(
        json!({ "count": invoices.len(), "total_amount": total, "invoices": invoices }),
    ))
}

//! Lists the admin panel shows for things people ask for: payment proofs from
//! collectors, suspension requests, and the collector choices of the customer
//! filter. All reads.

use std::collections::HashMap;

use chrono::NaiveDateTime;
use serde::Serialize;
use sqlx::{FromRow, MySqlPool, QueryBuilder};

use crate::json;

// ── payment proofs ──────────────────────────────────────────────────────────

#[derive(FromRow)]
#[sqlx(rename_all = "camelCase")]
struct ProofRow {
    id: String,
    invoice_id: String,
    username: String,
    amount: i32,
    proof_image: Option<String>,
    status: String,
    reject_reason: Option<String>,
    reviewed_at: Option<NaiveDateTime>,
    collector_id: Option<String>,
    created_at: NaiveDateTime,
}

#[derive(FromRow)]
#[sqlx(rename_all = "camelCase")]
struct InvoiceRow {
    id: String,
    invoice_number: String,
    customer_name: Option<String>,
    user_id: Option<String>,
}

#[derive(FromRow)]
struct NamePhone {
    id: String,
    name: String,
    phone: String,
}

#[derive(FromRow)]
struct Collector {
    id: String,
    name: String,
    username: String,
}

/// One proof as the review screen lists it. The keys are the legacy ones, in
/// the legacy order.
#[derive(Serialize)]
pub struct Proof {
    id: String,
    invoice_id: String,
    invoice_number: String,
    amount: i32,
    status: String,
    reject_reason: Option<String>,
    #[serde(serialize_with = "json::utc_option")]
    reviewed_at: Option<NaiveDateTime>,
    proof_image: Option<String>,
    #[serde(serialize_with = "json::utc")]
    submitted_at: NaiveDateTime,
    fullname: String,
    username: String,
    phone: String,
    collector_name: String,
    collector_username: String,
}

/// `a || b` for strings: an empty string counts as missing.
fn first_non_empty(candidates: &[Option<&str>]) -> String {
    candidates
        .iter()
        .flatten()
        .find(|text| !text.is_empty())
        .map(|text| (*text).to_owned())
        .unwrap_or_default()
}

fn in_list(query: &mut QueryBuilder<sqlx::MySql>, ids: &[String]) {
    let mut separated = query.separated(", ");
    for id in ids {
        separated.push_bind(id.clone());
    }
    query.push(")");
}

pub async fn payment_proofs(pool: &MySqlPool, status: &str) -> Result<Vec<Proof>, sqlx::Error> {
    let proofs: Vec<ProofRow> = sqlx::query_as(
        "SELECT id, invoice_id AS invoiceId, username, amount, proofImage, status, rejectReason,
                reviewedAt, collector_id AS collectorId, createdAt
         FROM payment_proofs WHERE status = ? ORDER BY createdAt DESC",
    )
    .bind(status)
    .fetch_all(pool)
    .await?;

    let invoice_ids: Vec<String> = proofs.iter().map(|p| p.invoice_id.clone()).collect();
    let invoices: Vec<InvoiceRow> = if invoice_ids.is_empty() {
        Vec::new()
    } else {
        let mut query = QueryBuilder::new(
            "SELECT id, invoiceNumber, customerName, userId FROM invoices WHERE id IN (",
        );
        in_list(&mut query, &invoice_ids);
        query.build_query_as().fetch_all(pool).await?
    };
    let invoices: HashMap<&str, &InvoiceRow> =
        invoices.iter().map(|i| (i.id.as_str(), i)).collect();

    let user_ids: Vec<String> = invoices
        .values()
        .filter_map(|i| i.user_id.clone())
        .collect();
    let users: Vec<NamePhone> = if user_ids.is_empty() {
        Vec::new()
    } else {
        let mut query = QueryBuilder::new("SELECT id, name, phone FROM pppoe_users WHERE id IN (");
        in_list(&mut query, &user_ids);
        query.build_query_as().fetch_all(pool).await?
    };
    let users: HashMap<&str, &NamePhone> = users.iter().map(|u| (u.id.as_str(), u)).collect();

    let collector_ids: Vec<String> = proofs
        .iter()
        .filter_map(|p| p.collector_id.clone())
        .collect();
    let collectors: Vec<Collector> = if collector_ids.is_empty() {
        Vec::new()
    } else {
        let mut query =
            QueryBuilder::new("SELECT id, name, username FROM admin_users WHERE id IN (");
        in_list(&mut query, &collector_ids);
        query.build_query_as().fetch_all(pool).await?
    };
    let collectors: HashMap<&str, &Collector> =
        collectors.iter().map(|c| (c.id.as_str(), c)).collect();

    Ok(proofs
        .into_iter()
        .map(|p| {
            let invoice = invoices.get(p.invoice_id.as_str()).copied();
            let user = invoice
                .and_then(|i| i.user_id.as_deref())
                .and_then(|id| users.get(id))
                .copied();
            let collector = p
                .collector_id
                .as_deref()
                .and_then(|id| collectors.get(id))
                .copied();
            Proof {
                id: p.id,
                invoice_number: invoice
                    .map(|i| i.invoice_number.clone())
                    .unwrap_or_default(),
                fullname: first_non_empty(&[
                    invoice.and_then(|i| i.customer_name.as_deref()),
                    user.map(|u| u.name.as_str()),
                    Some(p.username.as_str()),
                ]),
                phone: user.map(|u| u.phone.clone()).unwrap_or_default(),
                collector_name: collector.map(|c| c.name.clone()).unwrap_or_default(),
                collector_username: collector.map(|c| c.username.clone()).unwrap_or_default(),
                invoice_id: p.invoice_id,
                amount: p.amount,
                status: p.status,
                reject_reason: p.reject_reason,
                reviewed_at: p.reviewed_at,
                proof_image: p.proof_image,
                submitted_at: p.created_at,
                username: p.username,
            }
        })
        .collect())
}

// ── suspension requests ─────────────────────────────────────────────────────

#[derive(Serialize, FromRow)]
#[sqlx(rename_all = "camelCase")]
#[serde(rename_all = "camelCase")]
struct SuspendUser {
    id: String,
    name: String,
    username: String,
    customer_id: Option<String>,
    phone: String,
    status: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct SuspendRequest {
    id: String,
    user_id: String,
    status: String,
    reason: Option<String>,
    #[serde(serialize_with = "json::utc")]
    start_date: NaiveDateTime,
    #[serde(serialize_with = "json::utc")]
    end_date: NaiveDateTime,
    admin_notes: Option<String>,
    #[serde(serialize_with = "json::utc")]
    requested_at: NaiveDateTime,
    #[serde(serialize_with = "json::utc_option")]
    approved_at: Option<NaiveDateTime>,
    approved_by: Option<String>,
    #[serde(serialize_with = "json::utc")]
    updated_at: NaiveDateTime,
    user: SuspendUser,
}

#[derive(FromRow)]
#[sqlx(rename_all = "camelCase")]
struct SuspendRow {
    id: String,
    user_id: String,
    status: String,
    reason: Option<String>,
    start_date: NaiveDateTime,
    end_date: NaiveDateTime,
    admin_notes: Option<String>,
    requested_at: NaiveDateTime,
    approved_at: Option<NaiveDateTime>,
    approved_by: Option<String>,
    updated_at: NaiveDateTime,
    u_id: String,
    u_name: String,
    u_username: String,
    u_customer_id: Option<String>,
    u_phone: String,
    u_status: String,
}

/// `status` of `None` means every status (`all`). `limit` is how many rows to
/// return; the total is the count without it. A negative limit is Prisma's
/// negative `take`: the last rows of the ordering, still shown in that order.
pub async fn suspend_requests(
    pool: &MySqlPool,
    status: Option<&str>,
    limit: i64,
) -> Result<(Vec<SuspendRequest>, i64), sqlx::Error> {
    let mut query = QueryBuilder::new(
        "SELECT r.id, r.userId, r.status, r.reason, r.startDate, r.endDate, r.adminNotes,
                r.requestedAt, r.approvedAt, r.approvedBy, r.updatedAt,
                u.id AS uId, u.name AS uName, u.username AS uUsername,
                u.customer_id AS uCustomerId, u.phone AS uPhone, u.status AS uStatus
         FROM suspend_requests r JOIN pppoe_users u ON u.id = r.userId",
    );
    if let Some(status) = status {
        query
            .push(" WHERE r.status = ")
            .push_bind(status.to_owned());
    }
    let backwards = limit < 0;
    // The limit is an integer written into the statement, not bound: a bound
    // value outside the signed range makes MySQL refuse the query.
    query.push(if backwards {
        " ORDER BY r.requestedAt ASC LIMIT "
    } else {
        " ORDER BY r.requestedAt DESC LIMIT "
    });
    query.push(limit.unsigned_abs().to_string());
    let mut rows: Vec<SuspendRow> = query.build_query_as().fetch_all(pool).await?;
    if backwards {
        rows.reverse();
    }

    let total: i64 = match status {
        Some(status) => {
            sqlx::query_scalar("SELECT COUNT(*) FROM suspend_requests WHERE status = ?")
                .bind(status)
                .fetch_one(pool)
                .await?
        }
        None => {
            sqlx::query_scalar("SELECT COUNT(*) FROM suspend_requests")
                .fetch_one(pool)
                .await?
        }
    };
    let rows = rows
        .into_iter()
        .map(|r| SuspendRequest {
            id: r.id,
            user_id: r.user_id,
            status: r.status,
            reason: r.reason,
            start_date: r.start_date,
            end_date: r.end_date,
            admin_notes: r.admin_notes,
            requested_at: r.requested_at,
            approved_at: r.approved_at,
            approved_by: r.approved_by,
            updated_at: r.updated_at,
            user: SuspendUser {
                id: r.u_id,
                name: r.u_name,
                username: r.u_username,
                customer_id: r.u_customer_id,
                phone: r.u_phone,
                status: r.u_status,
            },
        })
        .collect();
    Ok((rows, total))
}

// ── collector choices for the customer filter ───────────────────────────────

#[derive(FromRow)]
#[sqlx(rename_all = "camelCase")]
struct CollectorRow {
    id: String,
    name: String,
    username: String,
    area_id: Option<String>,
    router_ids: Option<String>,
}

#[derive(Serialize)]
pub struct CollectorChoice {
    id: String,
    name: String,
    scope: String,
}

/// Legacy `parseRouterIds(...).length`: a JSON array's non-empty strings.
fn router_count(json_text: Option<&str>) -> usize {
    match json_text.and_then(|t| serde_json::from_str::<serde_json::Value>(t).ok()) {
        Some(serde_json::Value::Array(items)) => items
            .iter()
            .filter(|v| v.as_str().is_some_and(|s| !s.is_empty()))
            .count(),
        _ => 0,
    }
}

pub async fn collector_choices(pool: &MySqlPool) -> Result<Vec<CollectorChoice>, sqlx::Error> {
    let rows: Vec<CollectorRow> = sqlx::query_as(
        "SELECT id, name, username, area_id AS areaId,
                CAST(collector_router_ids AS CHAR) AS routerIds
         FROM admin_users WHERE role = 'COLLECTOR' AND isActive = 1 ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await?;
    let area_ids: Vec<String> = rows
        .iter()
        .filter_map(|r| r.area_id.clone().filter(|id| !id.is_empty()))
        .collect();
    let areas: HashMap<String, String> = if area_ids.is_empty() {
        HashMap::new()
    } else {
        let mut query = QueryBuilder::new("SELECT id, name FROM pppoe_areas WHERE id IN (");
        in_list(&mut query, &area_ids);
        let found: Vec<(String, String)> = query.build_query_as().fetch_all(pool).await?;
        found.into_iter().collect()
    };
    Ok(rows
        .into_iter()
        .map(|r| {
            let routers = router_count(r.router_ids.as_deref());
            let mut parts = Vec::new();
            if let Some(name) = r.area_id.as_ref().and_then(|id| areas.get(id)) {
                // `filter(Boolean)`: an empty area name drops out too.
                if !name.is_empty() {
                    parts.push(name.clone());
                }
            }
            if routers > 0 {
                parts.push(format!("{routers} router"));
            }
            let scope = if parts.is_empty() {
                "Belum ada wilayah tugas".to_owned()
            } else {
                parts.join(" · ")
            };
            CollectorChoice {
                name: if r.name.is_empty() {
                    r.username
                } else {
                    r.name
                },
                id: r.id,
                scope,
            }
        })
        .collect())
}

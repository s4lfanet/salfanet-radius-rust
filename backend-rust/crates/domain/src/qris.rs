//! QRIS notifications that settled nothing, with the QR orders each one could
//! belong to (`payment-gateway/qris-mandiri/unmatched`).

use std::collections::{HashMap, HashSet};

use chrono::{Duration, NaiveDateTime};
use serde_json::{Map, Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row};

use salfanet_platform::time::now_utc_ms;

const LOOKBACK_DAYS: i64 = 30;
const LIMIT: i64 = 100;

fn utc(value: NaiveDateTime) -> String {
    value.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string()
}

struct Log {
    id: String,
    status: String,
    amount: Option<i32>,
    order_id: String,
    payload: Option<String>,
    error: Option<String>,
    created: NaiveDateTime,
}

struct Pending {
    id: String,
    order_id: String,
    invoice_id: Option<String>,
    base: i32,
    unique: i32,
    status: String,
    expires: NaiveDateTime,
}

struct Invoice {
    number: String,
    status: String,
    name: Option<String>,
    username: Option<String>,
}

/// A stored payload is JSON; one that is not parses to no detail. A payload of
/// `null` makes the legacy handler throw, which ends in its 500.
fn detail(payload: Option<&str>) -> Result<Value, ()> {
    match payload.filter(|p| !p.is_empty()) {
        None => Ok(json!({})),
        Some(text) => match serde_json::from_str::<Value>(text) {
            Ok(Value::Null) => Err(()),
            Ok(value) => Ok(value),
            Err(_) => Ok(json!({})),
        },
    }
}

/// `Ok(None)` is not used: the route always answers with `items`.
/// `Err(())` is the legacy 500.
pub async fn unmatched(pool: &MySqlPool) -> Result<Result<Value, ()>, sqlx::Error> {
    let since = now_utc_ms() - Duration::days(LOOKBACK_DAYS);
    let rows = sqlx::query(
        "SELECT id, status, amount, orderId, payload, errorMessage, createdAt FROM webhook_logs
          WHERE gateway = 'qris_own' AND status IN ('unmatched', 'ambiguous', 'error') AND createdAt >= ?
          ORDER BY createdAt DESC LIMIT ?",
    )
    .bind(since)
    .bind(LIMIT)
    .fetch_all(pool)
    .await?;
    let logs: Vec<Log> = rows
        .iter()
        .map(|r| {
            Ok(Log {
                id: r.try_get("id")?,
                status: r.try_get("status")?,
                amount: r.try_get("amount")?,
                order_id: r.try_get("orderId")?,
                payload: r.try_get("payload")?,
                error: r.try_get("errorMessage")?,
                created: r.try_get("createdAt")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()?;

    let amounts: Vec<i32> = logs
        .iter()
        .filter_map(|l| l.amount)
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let order_ids: Vec<&str> = logs
        .iter()
        .filter(|l| l.status == "error")
        .map(|l| l.order_id.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();

    let mut pendings: Vec<Pending> = Vec::new();
    if !amounts.is_empty() || !order_ids.is_empty() {
        let mut q = QueryBuilder::new(
            "SELECT id, orderId, invoiceId, baseAmount, uniqueAmount, status, expiresAt
               FROM qris_pending WHERE createdAt >= ",
        );
        q.push_bind(since).push(" AND (");
        if !amounts.is_empty() {
            q.push("(uniqueAmount IN (");
            let mut list = q.separated(", ");
            for a in &amounts {
                list.push_bind(*a);
            }
            q.push(") AND status = 'pending')");
        }
        if !order_ids.is_empty() {
            if !amounts.is_empty() {
                q.push(" OR ");
            }
            q.push("orderId IN (");
            let mut list = q.separated(", ");
            for o in &order_ids {
                list.push_bind(*o);
            }
            q.push(")");
        }
        q.push(") ORDER BY id");
        for r in q.build().fetch_all(pool).await? {
            pendings.push(Pending {
                id: r.try_get("id")?,
                order_id: r.try_get("orderId")?,
                invoice_id: r.try_get("invoiceId")?,
                base: r.try_get("baseAmount")?,
                unique: r.try_get("uniqueAmount")?,
                status: r.try_get("status")?,
                expires: r.try_get("expiresAt")?,
            });
        }
    }

    let invoice_ids: Vec<&str> = pendings
        .iter()
        .filter_map(|p| p.invoice_id.as_deref())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let mut invoices: HashMap<String, Invoice> = HashMap::new();
    if !invoice_ids.is_empty() {
        let mut q = QueryBuilder::new(
            "SELECT id, invoiceNumber, CAST(status AS CHAR) AS status, customerName, customerUsername
               FROM invoices WHERE id IN (",
        );
        let mut list = q.separated(", ");
        for id in &invoice_ids {
            list.push_bind(*id);
        }
        q.push(")");
        for r in q.build().fetch_all(pool).await? {
            invoices.insert(
                r.try_get("id")?,
                Invoice {
                    number: r.try_get("invoiceNumber")?,
                    status: r.try_get("status")?,
                    name: r.try_get("customerName")?,
                    username: r.try_get("customerUsername")?,
                },
            );
        }
    }

    let now = now_utc_ms();
    let mut items = Vec::new();
    for log in &logs {
        let Ok(detail) = detail(log.payload.as_deref()) else {
            return Ok(Err(()));
        };
        let text = |key: &str| match detail.get(key) {
            Some(Value::Null) | None => Value::Null,
            Some(v) => v.clone(),
        };
        let candidates: Vec<Value> = pendings
            .iter()
            .filter(|p| {
                if log.status == "error" {
                    p.order_id == log.order_id
                } else {
                    log.amount == Some(p.unique) && p.status == "pending"
                }
            })
            .map(|p| {
                let inv = p.invoice_id.as_ref().and_then(|id| invoices.get(id));
                let mut c = Map::new();
                c.insert("pendingId".into(), json!(p.id));
                c.insert("orderId".into(), json!(p.order_id));
                c.insert("baseAmount".into(), json!(p.base));
                c.insert("uniqueAmount".into(), json!(p.unique));
                c.insert("status".into(), json!(p.status));
                c.insert("expiresAt".into(), json!(utc(p.expires)));
                c.insert("expired".into(), json!(p.expires < now));
                c.insert("invoiceNumber".into(), json!(inv.map(|i| i.number.clone())));
                c.insert("invoiceStatus".into(), json!(inv.map(|i| i.status.clone())));
                c.insert(
                    "customerName".into(),
                    json!(inv.and_then(|i| i.name.clone())),
                );
                c.insert(
                    "customerUsername".into(),
                    json!(inv.and_then(|i| i.username.clone())),
                );
                Value::Object(c)
            })
            .collect();
        items.push(json!({
            "id": log.id,
            "kind": log.status,
            "amount": log.amount,
            "sourceApp": text("sourceApp"),
            "rawText": text("rawText"),
            "reason": log.error,
            "createdAt": utc(log.created),
            "candidates": candidates,
        }));
    }
    Ok(Ok(json!({ "items": items })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn payload_detail_follows_the_legacy_parse() {
        assert!(detail(None).is_ok_and(|v| v == json!({})));
        assert!(detail(Some("")).is_ok_and(|v| v == json!({})));
        assert!(detail(Some("not json")).is_ok_and(|v| v == json!({})));
        assert!(detail(Some("null")).is_err());
        assert!(detail(Some(r#"{"sourceApp":"dana"}"#)).is_ok_and(|v| v["sourceApp"] == "dana"));
    }
}

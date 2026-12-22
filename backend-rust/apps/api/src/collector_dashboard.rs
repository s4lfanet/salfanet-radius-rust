//! `GET /api/collector/dashboard`: one month of a collector's collections and their customers' bills.
//!
//! Days and months are the company's (`companies.timezone`, Jakarta by default). The legacy route uses the zone of
//! its server process; both agree when the two are the same, as in the shipped deployment (`TZ=Asia/Jakarta`).

use std::sync::Arc;

use axum::{
    Json,
    extract::{Query, State},
    http::HeaderMap,
};
use chrono::{Datelike, NaiveDate, Utc};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySql, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    collector::{INTERNAL, signed_in},
    collector_users::{Pairs, push_scope, scope_of},
    error::ApiError,
};

/// `^(\d{4})-(0[1-9]|1[0-2])$`
fn asked_month(text: &str) -> Option<(i32, u32)> {
    let (year, month) = text.split_once('-')?;
    let digits = |s: &str, n: usize| s.len() == n && s.bytes().all(|b| b.is_ascii_digit());
    if !digits(year, 4) || !digits(month, 2) {
        return None;
    }
    let month: u32 = month.parse().ok()?;
    (1..=12)
        .contains(&month)
        .then_some((year.parse().ok()?, month))
}

/// First and last day of the month, as `new Date(year, month, …)` counts it: years 0-99 mean 1900-1999.
fn month_days(year: i32, month: u32) -> Option<(String, String)> {
    let year = if (0..100).contains(&year) {
        year + 1900
    } else {
        year
    };
    let first = NaiveDate::from_ymd_opt(year, month, 1)?;
    let next = if month == 12 {
        NaiveDate::from_ymd_opt(year + 1, 1, 1)?
    } else {
        NaiveDate::from_ymd_opt(year, month + 1, 1)?
    };
    let day = |d: NaiveDate| d.format("%Y-%m-%d").to_string();
    Some((day(first), day(next.pred_opt()?)))
}

/// Count and total of a set of invoices.
#[derive(Default, Clone, Copy)]
struct Sum {
    count: i64,
    amount: i64,
}

impl Sum {
    fn add(&mut self, amount: i64) {
        self.count += 1;
        self.amount += amount;
    }
}

fn amount_of(row: &MySqlRow) -> i64 {
    i64::from(row.try_get::<i32, _>("amount").unwrap_or(0))
}

fn text(row: &MySqlRow, name: &str) -> Option<String> {
    row.try_get::<Option<String>, _>(name).ok().flatten()
}

/// `GET /api/collector/dashboard?period=&areaId=&routerId=`
pub async fn dashboard(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Query(query): Query<Pairs>,
) -> Result<Json<Value>, ApiError> {
    let collector = signed_in(&state, &headers).await?;
    let fail = |_: sqlx::Error| ApiError::Failed(INTERNAL);
    let param = |name: &str| {
        query
            .iter()
            .find(|(n, _)| n == name)
            .map(|(_, v)| v.as_str())
    };

    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(fail)?;
    let today = clock.today(Utc::now());
    let (year, month) = param("period")
        .and_then(asked_month)
        .unwrap_or((today.year(), today.month()));
    let period = format!("{year}-{month:02}");
    let (first, last) = month_days(year, month).ok_or(ApiError::Failed(INTERNAL))?;
    let (start, end) = clock
        .days(&first, &last)
        .ok_or(ApiError::Failed(INTERNAL))?;
    let today = today.format("%Y-%m-%d").to_string();
    let (today_start, today_end) = clock
        .days(&today, &today)
        .ok_or(ApiError::Failed(INTERNAL))?;

    let scope = scope_of(&state.pool, &collector.id).await?;
    let narrowed = ["areaId", "routerId"]
        .iter()
        .any(|name| param(name).is_some_and(|v| !v.is_empty()));

    // What this collector marked paid; the area / router filter applies through the customer.
    let collected = async |from, to| {
        let mut sql =
            QueryBuilder::<MySql>::new("SELECT i.amount, i.paymentMethod FROM invoices i");
        if narrowed && scope.is_some() {
            sql.push(" JOIN pppoe_users u ON u.id = i.userId");
        }
        sql.push(" WHERE i.status = 'PAID' AND i.paid_by_id = ")
            .push_bind(collector.id.clone())
            .push(" AND i.paidAt >= ")
            .push_bind(from)
            .push(" AND i.paidAt <= ")
            .push_bind(to);
        if let Some(scope) = scope.as_ref().filter(|_| narrowed) {
            push_scope(&mut sql, scope, &query);
        }
        sql.build().fetch_all(&state.pool).await
    };
    let period_paid = collected(start, end).await.map_err(fail)?;
    let today_paid = collected(today_start, today_end).await.map_err(fail)?;

    let (mut total, mut cash, mut transfer, mut discount, mut today_sum) =
        (Sum::default(), 0, 0, 0, Sum::default());
    for row in &period_paid {
        let amount = amount_of(row);
        total.add(amount);
        match text(row, "paymentMethod").as_deref() {
            None | Some("" | "cash") => cash += amount,
            Some("discount") => discount += amount,
            Some(_) => transfer += amount,
        }
    }
    for row in &today_paid {
        today_sum.add(amount_of(row));
    }

    // Bills due in the period: everything still open, plus what this collector's own collections settled.
    let (mut bills, mut paid, mut unpaid) = (Sum::default(), Sum::default(), Sum::default());
    let mut isolir: i64 = 0;
    if let Some(scope) = &scope {
        let mut sql = QueryBuilder::<MySql>::new(
            "SELECT i.amount, CAST(i.status AS CHAR) AS status FROM invoices i
               JOIN pppoe_users u ON u.id = i.userId
              WHERE i.status <> 'CANCELLED' AND i.invoiceType <> 'TOPUP'",
        );
        sql.push(" AND i.dueDate >= ")
            .push_bind(start)
            .push(" AND i.dueDate <= ")
            .push_bind(end)
            .push(" AND (i.status <> 'PAID' OR i.paid_by_id = ")
            .push_bind(collector.id.clone())
            .push(")");
        push_scope(&mut sql, scope, &query);
        for row in sql.build().fetch_all(&state.pool).await.map_err(fail)? {
            let amount = amount_of(&row);
            bills.add(amount);
            match text(&row, "status").as_deref() {
                Some("PAID") => paid.add(amount),
                Some("PENDING" | "OVERDUE") => unpaid.add(amount),
                _ => {}
            }
        }

        let mut sql = QueryBuilder::<MySql>::new(
            "SELECT COUNT(*) FROM pppoe_users u WHERE u.status IN ('suspended', 'isolated')",
        );
        push_scope(&mut sql, scope, &query);
        isolir = sql
            .build_query_scalar()
            .fetch_one(&state.pool)
            .await
            .map_err(fail)?;
    }

    Ok(Json(json!({
        "summary": {
            "period": period,
            "invoice_count": total.count,
            "total_amount": total.amount,
            "cash_amount": cash,
            "transfer_amount": transfer,
            "discount_amount": discount,
            "today_count": today_sum.count,
            "today_amount": today_sum.amount,
            "isolir_count": isolir,
            "bill_count": bills.count,
            "bill_amount": bills.amount,
            "bill_paid_count": paid.count,
            "bill_paid_amount": paid.amount,
            "unpaid_count": unpaid.count,
            "unpaid_amount": unpaid.amount,
        },
    })))
}

#[cfg(test)]
mod tests {
    use super::{asked_month, month_days};

    #[test]
    fn reads_the_period_like_the_legacy_pattern() {
        assert_eq!(asked_month("2026-12"), Some((2026, 12)));
        for bad in [
            "2026-13",
            "2026-00",
            "2026-1",
            "26-01",
            "2026-01-01",
            " 2026-01",
            "",
        ] {
            assert_eq!(asked_month(bad), None, "{bad}");
        }
    }

    #[test]
    fn month_bounds() {
        let days = |y, m| month_days(y, m).map(|(a, b)| format!("{a} {b}"));
        assert_eq!(days(2028, 2).as_deref(), Some("2028-02-01 2028-02-29"));
        assert_eq!(days(2026, 12).as_deref(), Some("2026-12-01 2026-12-31"));
        assert_eq!(days(26, 1).as_deref(), Some("1926-01-01 1926-01-31"));
    }
}

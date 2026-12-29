//! `PUT /api/pppoe/users/bulk-update`: the router, billing day, automatic isolation and isolation
//! date rule of many customers at once. A change of router moves the RADIUS rows and, for routers
//! in local mode, the accounts; the sessions of everyone selected are then dropped.

use std::{collections::BTreeSet, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
};
use chrono::Utc;
use salfanet_domain::period::CompanyClock;
use salfanet_integrations::mikrotik::access;
use serde_json::{Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row};
use tokio::task::JoinSet;

use crate::{
    AppState,
    admin::require_admin,
    body::{Body, truthy},
    collector_pay::isolir_date_after_payment,
    collector_setoran::now_ms,
    error::ApiError,
    pppoe_update::{leading, shown},
    router_access,
};

const FAILED: ApiError = ApiError::Failed("Failed to update users");
/// Sessions dropped at the same time.
const DROPS_AT_ONCE: usize = 10;

fn failed(error: impl std::fmt::Display) -> ApiError {
    tracing::error!(%error, "bulk customer update failed");
    FAILED
}

fn refused(status: StatusCode, message: &str) -> ApiError {
    ApiError::Rejected(status, message.to_owned())
}

/// What the request asks to change.
struct Wanted {
    ids: Vec<String>,
    /// `Some(None)` takes the router away.
    router: Option<Option<String>>,
    billing_day: Option<i64>,
    auto_isolation: Option<bool>,
    isolir_mode: Option<&'static str>,
}

impl Wanted {
    fn parse(body: &Body) -> Result<Self, ApiError> {
        let ids = body
            .get("userIds")
            .and_then(Value::as_array)
            .filter(|ids| !ids.is_empty())
            .ok_or_else(|| refused(StatusCode::BAD_REQUEST, "Missing or invalid userIds"))?;
        let router = body.get("routerId");
        let day = body.get("billingDay");
        let auto = body.get("autoIsolationEnabled").map(truthy);
        let isolir_mode = match body.get("postpaidIsolirMode").and_then(Value::as_str) {
            Some("DUE_DATE") => Some("DUE_DATE"),
            Some("PAYMENT_DATE") => Some("PAYMENT_DATE"),
            _ => None,
        };
        if router.is_none() && day.is_none() && auto.is_none() && isolir_mode.is_none() {
            return Err(refused(
                StatusCode::BAD_REQUEST,
                "No fields to update. Provide routerId, billingDay, or autoIsolationEnabled.",
            ));
        }
        let billing_day = day
            .map(|value| {
                leading(&shown(value), false)
                    .filter(|day| (1.0..=31.0).contains(day))
                    // Stored within 1..28 so every month has the day.
                    .map(|day| {
                        #[allow(clippy::cast_possible_truncation)]
                        let day = day.min(28.0) as i64;
                        day
                    })
                    .ok_or_else(|| {
                        refused(
                            StatusCode::BAD_REQUEST,
                            "billingDay must be between 1 and 31",
                        )
                    })
            })
            .transpose()?;
        let router = router
            .map(|value| match value {
                value if !truthy(value) => Ok(None),
                Value::String(id) => Ok(Some(id.clone())),
                _ => Err(FAILED),
            })
            .transpose()?;
        let ids: BTreeSet<&str> = ids
            .iter()
            .map(|id| id.as_str().ok_or(FAILED))
            .collect::<Result<_, _>>()?;
        Ok(Self {
            ids: ids.into_iter().map(str::to_owned).collect(),
            router,
            billing_day,
            auto_isolation: auto,
            isolir_mode,
        })
    }

    fn fields(&self) -> Vec<&'static str> {
        [
            self.router.is_some().then_some("routerId"),
            self.billing_day.is_some().then_some("billingDay"),
            self.isolir_mode.is_some().then_some("postpaidIsolirMode"),
            self.auto_isolation
                .is_some()
                .then_some("autoIsolationEnabled"),
        ]
        .into_iter()
        .flatten()
        .collect()
    }
}

/// A selected customer as they were before the change.
struct Customer {
    id: String,
    username: String,
    password: String,
    status: String,
    connection: String,
    address: Option<String>,
    group: Option<String>,
    router: Option<String>,
    router_local: bool,
}

impl Customer {
    fn comment(&self) -> String {
        format!("Salfanet-{}", self.id.chars().take(8).collect::<String>())
    }

    fn closed(&self) -> bool {
        matches!(self.status.as_str(), "blocked" | "stop")
    }
}

fn push_ids(sql: &mut QueryBuilder<MySql>, column: &str, ids: &[String]) {
    sql.push(column).push(" IN (");
    let mut list = sql.separated(", ");
    for id in ids {
        list.push_bind(id.clone());
    }
    sql.push(")");
}

async fn selected(pool: &MySqlPool, ids: &[String]) -> Result<Vec<Customer>, sqlx::Error> {
    let mut sql = QueryBuilder::<MySql>::new(
        "SELECT u.id, u.username, u.password, CAST(u.status AS CHAR) AS status,
                CAST(u.connectionType AS CHAR) AS connectionType, u.ipAddress, p.groupName,
                u.routerId, CAST(r.authMode AS CHAR) AS authMode
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN nas r ON r.id = u.routerId
          WHERE ",
    );
    push_ids(&mut sql, "u.id", ids);
    sql.build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            let text = |name: &str| {
                row.try_get::<Option<String>, _>(name)
                    .map(|v| v.filter(|v| !v.is_empty()))
            };
            Ok(Customer {
                id: row.try_get("id")?,
                username: row.try_get("username")?,
                password: row.try_get("password")?,
                status: row.try_get("status")?,
                connection: text("connectionType")?.unwrap_or_else(|| "PPPOE".to_owned()),
                address: text("ipAddress")?,
                group: text("groupName")?,
                router: text("routerId")?,
                router_local: text("authMode")?.as_deref() == Some("LOCAL"),
            })
        })
        .collect()
}

/// Puts the isolation date of the selected `DUE_DATE` customers on their next billing day.
async fn sync_due_dates(state: &AppState, ids: &[String]) -> Result<(), sqlx::Error> {
    let pool = &state.pool;
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    let days = CompanyClock::new(state.fallback_timezone);
    let now = Utc::now().naive_utc();
    let mut sql = QueryBuilder::<MySql>::new(
        "SELECT DISTINCT CAST(billingDay AS SIGNED) AS billingDay FROM pppoe_users
          WHERE subscriptionType = 'POSTPAID' AND postpaidIsolirMode = 'DUE_DATE' AND ",
    );
    push_ids(&mut sql, "id", ids);
    for row in sql.build().fetch_all(pool).await? {
        let day: Option<i64> = row.try_get("billingDay")?;
        let Some(expires) = isolir_date_after_payment(&days, &clock, day, None, now) else {
            continue;
        };
        let mut update = QueryBuilder::<MySql>::new("UPDATE pppoe_users SET expiredAt = ");
        update
            .push_bind(expires)
            .push(", updatedAt = ")
            .push_bind(now_ms());
        update.push(
            " WHERE subscriptionType = 'POSTPAID' AND postpaidIsolirMode = 'DUE_DATE' AND billingDay <=> ",
        );
        update.push_bind(day).push(" AND ");
        push_ids(&mut update, "id", ids);
        update.build().execute(pool).await?;
    }
    Ok(())
}

async fn store(state: &AppState, wanted: &Wanted) -> Result<(), sqlx::Error> {
    let pool = &state.pool;
    if wanted.router.is_some() || wanted.billing_day.is_some() || wanted.auto_isolation.is_some() {
        let mut sql = QueryBuilder::<MySql>::new("UPDATE pppoe_users SET updatedAt = ");
        sql.push_bind(now_ms());
        if let Some(router) = &wanted.router {
            sql.push(", routerId = ").push_bind(router.clone());
        }
        if let Some(day) = wanted.billing_day {
            sql.push(", billingDay = ").push_bind(day);
        }
        if let Some(on) = wanted.auto_isolation {
            sql.push(", autoIsolationEnabled = ").push_bind(on);
        }
        sql.push(" WHERE ");
        push_ids(&mut sql, "id", &wanted.ids);
        sql.build().execute(pool).await?;
    }
    if let Some(mode) = wanted.isolir_mode {
        let mut sql = QueryBuilder::<MySql>::new("UPDATE pppoe_users SET updatedAt = ");
        sql.push_bind(now_ms())
            .push(", postpaidIsolirMode = ")
            .push_bind(mode)
            .push(" WHERE subscriptionType = 'POSTPAID' AND ");
        push_ids(&mut sql, "id", &wanted.ids);
        sql.build().execute(pool).await?;
        if mode == "DUE_DATE" {
            sync_due_dates(state, &wanted.ids).await?;
        }
    }
    if wanted.billing_day.is_some() {
        sync_due_dates(state, &wanted.ids).await?;
    }
    Ok(())
}

/// Takes the RADIUS rows of the old router away (all of them when there was none) and writes the
/// ones for the new router.
async fn move_rows(
    pool: &MySqlPool,
    who: &Customer,
    router: Option<&str>,
) -> Result<(), sqlx::Error> {
    // One transaction, so a customer is never left without their sign-in rows.
    let mut tx = pool.begin().await?;
    for table in ["radcheck", "radusergroup", "radreply"] {
        let sql =
            format!("DELETE FROM {table} WHERE username = ? AND (? IS NULL OR nas_identifier = ?)");
        sqlx::query(sqlx::AssertSqlSafe(sql))
            .bind(&who.username)
            .bind(who.router.as_deref())
            .bind(who.router.as_deref())
            .execute(&mut *tx)
            .await?;
    }
    if matches!(who.status.as_str(), "active" | "isolated") {
        sqlx::query(
            "INSERT INTO radcheck (username, attribute, op, value, nas_identifier)
             VALUES (?, 'Cleartext-Password', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
        )
        .bind(&who.username)
        .bind(&who.password)
        .bind(router)
        .bind(&who.password)
        .execute(&mut *tx)
        .await?;
        let group = if who.status == "isolated" {
            Some("isolir")
        } else {
            who.group.as_deref()
        };
        if let Some(group) = group {
            sqlx::query(
                "INSERT INTO radusergroup (username, groupname, priority, nas_identifier) VALUES (?, ?, 1, ?)",
            )
            .bind(&who.username)
            .bind(group)
            .bind(router)
            .execute(&mut *tx)
            .await?;
        }
        if let Some(address) = &who.address {
            sqlx::query(
                "INSERT INTO radreply (username, attribute, op, value, nas_identifier)
                 VALUES (?, 'Framed-IP-Address', ':=', ?, ?) ON DUPLICATE KEY UPDATE value = ?",
            )
            .bind(&who.username)
            .bind(address)
            .bind(router)
            .bind(address)
            .execute(&mut *tx)
            .await?;
        }
    }
    tx.commit().await
}

/// Takes the account off the old router and puts it on the new one. A failure is logged and the
/// rest carries on, as in the legacy route.
async fn move_accounts(state: &AppState, who: &Customer, router: Option<&str>) {
    if !state.router_access {
        return;
    }
    let hotspot = who.connection == "HOTSPOT";
    let comment = who.comment();
    let comment = Some(comment.as_str());
    // A hotspot user is managed on any router; a PPP secret only where the router is in local mode.
    if let Some(old) = who
        .router
        .as_deref()
        .filter(|_| hotspot || who.router_local)
    {
        let changed = match router_access::endpoint(&state.pool, old).await {
            Ok(Some(endpoint)) if hotspot => {
                access::set_hotspot_user(&endpoint, &who.username, &who.password, true, comment)
                    .await
                    .map_err(|e| e.to_string())
            }
            Ok(Some(endpoint)) => {
                access::disable_ppp_secret(&endpoint, &who.username, &who.password, comment)
                    .await
                    .map_err(|e| e.to_string())
            }
            Ok(None) => Ok(()),
            Err(error) => Err(error.to_string()),
        };
        if let Err(error) = changed {
            tracing::warn!(%error, username = %who.username, "account on the old router not changed");
        }
    }
    let Some(new) = router else {
        return;
    };
    let changed = async {
        if !hotspot {
            let local: Option<String> =
                sqlx::query_scalar("SELECT CAST(authMode AS CHAR) FROM nas WHERE id = ?")
                    .bind(new)
                    .fetch_optional(&state.pool)
                    .await
                    .map_err(|e| e.to_string())?;
            if local.as_deref() != Some("LOCAL") {
                return Ok(());
            }
        }
        let Some(endpoint) = router_access::endpoint(&state.pool, new)
            .await
            .map_err(|e| e.to_string())?
        else {
            return Ok(());
        };
        if hotspot {
            access::set_hotspot_user(
                &endpoint,
                &who.username,
                &who.password,
                who.closed(),
                comment,
            )
            .await
            .map_err(|e| e.to_string())
        } else if who.closed() {
            access::disable_ppp_secret(&endpoint, &who.username, &who.password, comment)
                .await
                .map_err(|e| e.to_string())
        } else {
            let profile = if who.status == "isolated" {
                "isolir"
            } else {
                who.group.as_deref().unwrap_or_default()
            };
            access::enable_ppp_secret(&endpoint, &who.username, &who.password, profile, comment)
                .await
                .map_err(|e| e.to_string())
        }
        .map(|_| ())
    }
    .await;
    if let Err(error) = changed {
        tracing::warn!(%error, username = %who.username, "account on the new router not changed");
    }
}

pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require_admin(&state, &headers, &["customers.edit"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    let wanted = Wanted::parse(&body)?;
    let pool = &state.pool;
    if let Some(Some(router)) = &wanted.router {
        let found: Option<String> = sqlx::query_scalar("SELECT id FROM nas WHERE id = ?")
            .bind(router)
            .fetch_optional(pool)
            .await
            .map_err(failed)?;
        if found.is_none() {
            return Err(refused(StatusCode::NOT_FOUND, "Router not found"));
        }
    }
    let customers = selected(pool, &wanted.ids).await.map_err(failed)?;
    if customers.is_empty() {
        return Err(refused(StatusCode::NOT_FOUND, "No users found"));
    }
    store(&state, &wanted).await.map_err(failed)?;

    if let Some(router) = &wanted.router {
        let router = router.as_deref();
        for who in customers.iter().filter(|c| c.router.as_deref() != router) {
            move_rows(pool, who, router).await.map_err(failed)?;
            move_accounts(&state, who, router).await;
        }
        for group in customers.chunks(DROPS_AT_ONCE) {
            let mut drops = JoinSet::new();
            for customer in group {
                let (state, username) = (Arc::clone(&state), customer.username.clone());
                drops.spawn(async move { router_access::disconnect(&state, &username).await });
            }
            while drops.join_next().await.is_some() {}
        }
    }

    Ok(Json(json!({
        "success": true,
        "updated": customers.len(),
        "fields": wanted.fields(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wanted(json: &str) -> Result<Wanted, ApiError> {
        Wanted::parse(&Body::parse(json.as_bytes()).ok_or(FAILED)?)
    }

    #[test]
    fn reads_the_body_like_the_legacy_route() {
        let all =
            wanted(r#"{"userIds":["a"],"routerId":"","billingDay":"31","autoIsolationEnabled":0}"#);
        assert!(all.is_ok_and(|w| w.router == Some(None)
            && w.billing_day == Some(28)
            && w.auto_isolation == Some(false)));
        assert!(wanted(r#"{"userIds":["a"],"billingDay":32}"#).is_err());
        assert!(wanted(r#"{"userIds":["a"],"billingDay":null}"#).is_err());
        assert!(wanted(r#"{"userIds":["a"],"postpaidIsolirMode":"X"}"#).is_err());
        assert!(wanted(r#"{"userIds":[],"billingDay":1}"#).is_err());
    }
}

//! `runAutoStop`: a customer who has been isolated for more than 30 days and still owes money is stopped: out of
//! RADIUS, disabled on the router, and told so.
//!
//! Not in Rust yet: the "account stopped" e-mail.

use chrono::Duration;
use salfanet_integrations::mikrotik::{Endpoint, access};
use serde_json::{Value, json};
use sqlx::{MySqlPool, mysql::MySqlRow};

use crate::{AppState, collector_pay::text, collector_setoran::now_ms, router_access, whatsapp};

pub(crate) struct Outcome {
    pub stopped: usize,
    pub total: usize,
    pub errors: Vec<String>,
}

impl Outcome {
    pub(crate) fn json(&self) -> Value {
        json!({ "stopped": self.stopped, "total": self.total, "errors": self.errors })
    }
}

/// There is no "isolated since" column, so every condition must hold: isolated with auto isolation on, the row
/// untouched for 30 days, no approved leave (which also isolates), and money owed for more than 30 days.
async fn due(pool: &MySqlPool) -> Result<Vec<MySqlRow>, sqlx::Error> {
    let cutoff = now_ms() - Duration::days(30);
    sqlx::query(
        "SELECT u.id, u.username, u.password, u.connectionType, r.id AS router_id, r.authMode
           FROM pppoe_users u LEFT JOIN nas r ON r.id = u.routerId
          WHERE u.status = 'isolated' AND u.autoIsolationEnabled = 1 AND u.updatedAt < ?
            AND NOT EXISTS (SELECT 1 FROM suspend_requests s WHERE s.userId = u.id AND s.status = 'APPROVED')
            AND ((u.subscriptionType = 'PREPAID' AND u.expiredAt < ?)
              OR (u.subscriptionType = 'POSTPAID' AND EXISTS (SELECT 1 FROM invoices i
                    WHERE i.userId = u.id AND i.status = 'OVERDUE' AND i.dueDate < ?)))",
    )
    .bind(cutoff)
    .bind(cutoff)
    .bind(cutoff)
    .fetch_all(pool)
    .await
}

pub(crate) async fn run(state: &AppState) -> Result<Outcome, sqlx::Error> {
    let customers = due(&state.pool).await?;
    let mut outcome = Outcome {
        stopped: 0,
        total: customers.len(),
        errors: Vec::new(),
    };
    for customer in customers {
        match stop(state, &customer).await {
            Ok(true) => outcome.stopped += 1,
            Ok(false) => {}
            Err(error) => {
                let username = text(&customer, "username").unwrap_or_default();
                tracing::error!(%error, %username, "customer not stopped");
                outcome.errors.push(format!("{username}: {error}"));
            }
        }
    }
    Ok(outcome)
}

/// `false` when someone else changed the customer first.
async fn stop(state: &AppState, customer: &MySqlRow) -> Result<bool, sqlx::Error> {
    let pool = &state.pool;
    let id = text(customer, "id").unwrap_or_default();
    let username = text(customer, "username").unwrap_or_default();
    let taken = sqlx::query(
        "UPDATE pppoe_users SET status = 'stop', updatedAt = ? WHERE id = ? AND status = 'isolated'",
    )
    .bind(now_ms())
    .bind(&id)
    .execute(pool)
    .await?;
    if taken.rows_affected() == 0 {
        return Ok(false);
    }
    let router = text(customer, "router_id");
    for statement in [
        "DELETE FROM radcheck WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
        "DELETE FROM radusergroup WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
        "DELETE FROM radreply WHERE username = ? AND (? IS NULL OR nas_identifier = ?)",
    ] {
        sqlx::query(statement)
            .bind(&username)
            .bind(router.as_deref())
            .bind(router.as_deref())
            .execute(pool)
            .await?;
    }
    let mode = text(customer, "authMode").unwrap_or_default();
    if let Some(router) = router.as_deref()
        && (mode.is_empty() || mode == "local")
    {
        let connection = text(customer, "connectionType").unwrap_or_else(|| "PPPOE".to_owned());
        let password = text(customer, "password").unwrap_or_default();
        match router_access::endpoint(pool, router).await {
            Ok(Some(endpoint)) => on_router(&endpoint, &connection, &username, &password).await,
            Ok(None) => {}
            Err(error) => tracing::warn!(%error, "router of the customer not read"),
        }
    }
    router_access::disconnect(state, &username).await;
    if let Err(error) = notify(state, &id).await {
        tracing::warn!(%error, %username, "account stopped notice not sent");
    }
    if let Err(error) = record(pool, &id, &username).await {
        tracing::warn!(%error, %username, "auto stop not logged");
    }
    Ok(true)
}

/// A static address customer is handled by the RADIUS rows alone.
async fn on_router(endpoint: &Endpoint, connection: &str, username: &str, password: &str) {
    let (changed, kicked) = match connection {
        "PPPOE" => (
            access::disable_ppp_secret(endpoint, username, password, None).await,
            access::kick_ppp(endpoint, username).await,
        ),
        "HOTSPOT" => (
            access::set_hotspot_user(endpoint, username, password, true, None).await,
            access::kick_hotspot(endpoint, username).await,
        ),
        _ => return,
    };
    if let Err(error) = changed {
        tracing::warn!(%error, username, "router account not disabled");
    }
    if let Err(error) = kicked {
        tracing::warn!(%error, username, "router session not dropped");
    }
}

/// The `account-stopped` WhatsApp template, when it is active and the customer has a number.
async fn notify(state: &AppState, user_id: &str) -> Result<(), sqlx::Error> {
    let Some(client) = state.whatsapp.as_ref() else {
        return Ok(());
    };
    let pool = &state.pool;
    let template: Option<String> = sqlx::query_scalar(
        "SELECT message FROM whatsapp_templates WHERE type = 'account-stopped' AND isActive = 1 LIMIT 1",
    )
    .fetch_optional(pool)
    .await?;
    let Some(template) = template else {
        return Ok(());
    };
    let user = sqlx::query(
        "SELECT u.username, u.name, u.phone, u.address, u.customer_id, p.name AS plan, a.name AS area
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE u.id = ?",
    )
    .bind(user_id)
    .fetch_optional(pool)
    .await?;
    let Some(user) = user else {
        return Ok(());
    };
    let of_user = |column: &str| text(&user, column).filter(|v| !v.is_empty());
    let Some(phone) = of_user("phone") else {
        return Ok(());
    };
    let company = sqlx::query("SELECT name, phone FROM companies LIMIT 1")
        .fetch_optional(pool)
        .await?;
    let of_company = |column: &str| {
        company
            .as_ref()
            .and_then(|row| text(row, column))
            .unwrap_or_default()
    };
    let username = of_user("username").unwrap_or_default();
    let or_dash = |value: Option<String>| value.unwrap_or_else(|| "-".to_owned());
    let values = [
        (
            "customerName",
            of_user("name").unwrap_or_else(|| username.clone()),
        ),
        ("customerId", or_dash(of_user("customer_id"))),
        ("username", username),
        ("profileName", or_dash(of_user("plan"))),
        ("area", or_dash(of_user("area"))),
        ("address", or_dash(of_user("address"))),
        ("companyName", of_company("name")),
        ("companyPhone", of_company("phone")),
    ];
    // Unlike the isolation templates, only the exact `{{name}}` is replaced and anything else stays.
    let message = values.iter().fold(template, |message, (name, value)| {
        message.replace(&format!("{{{{{name}}}}}"), value)
    });
    if let Err(error) = whatsapp::send_message(pool, client, &phone, &message).await {
        tracing::warn!(%error, "account stopped WhatsApp failed");
    }
    Ok(())
}

/// Tells an automatic stop apart from a manual one.
async fn record(pool: &MySqlPool, user_id: &str, username: &str) -> Result<(), sqlx::Error> {
    sqlx::query(
        "INSERT INTO activity_logs (id, username, userRole, action, description, module, status, metadata, createdAt)
         VALUES (?, 'system', 'cron', 'auto_stop', ?, 'pppoe', 'success', ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(format!(
        "Auto-stop: user {username} status from isolated to stop"
    ))
    .bind(json!({ "userId": user_id }).to_string())
    .bind(now_ms())
    .execute(pool)
    .await?;
    Ok(())
}

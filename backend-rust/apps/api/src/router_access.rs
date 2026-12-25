//! Giving a customer who was cut off their network access back on the router, after the RADIUS rows are restored:
//! the PPP secret or hotspot user, the running session, and the CoA disconnect. Nothing here runs unless
//! `RUST_ROUTER_ACCESS_ENABLED=true`, and nothing here fails the request.

use chrono::{NaiveDateTime, Utc};
use salfanet_domain::online;
use salfanet_integrations::{
    mikrotik::{Endpoint, access},
    radclient,
};
use secrecy::SecretString;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};

use crate::AppState;

pub(crate) struct Customer<'a> {
    pub username: &'a str,
    pub password: &'a str,
    /// The RADIUS group, which is also the profile name the legacy route writes on the router.
    pub group: &'a str,
    pub router_id: Option<&'a str>,
    /// The customer id when a hotspot customer gets the hotspot user instead of a PPP secret. The promise route
    /// gives none: it always writes a PPP secret.
    pub hotspot_if_typed: Option<&'a str>,
    /// Whether to drop the running session, so that the customer signs in with what was restored.
    pub kick: bool,
}

/// Re-enables the account on a router in local authentication mode and drops the sessions. Like the legacy route
/// it does not wait for the router.
pub(crate) async fn reopen(state: &AppState, customer: Customer<'_>) {
    if !state.router_access {
        return;
    }
    match local_router(&state.pool, &customer).await {
        Ok(Some((endpoint, hotspot))) => {
            let username = customer.username.to_owned();
            let password = customer.password.to_owned();
            let group = customer.group.to_owned();
            let kick = customer.kick;
            tokio::spawn(async move {
                let enable = async {
                    if hotspot {
                        access::set_hotspot_user(&endpoint, &username, &password, false, None).await
                    } else {
                        access::enable_ppp_secret(&endpoint, &username, &password, &group, None)
                            .await
                    }
                };
                let drop_session = async {
                    match (kick, hotspot) {
                        (false, _) => Ok(()),
                        (true, true) => access::kick_hotspot(&endpoint, &username).await.map(drop),
                        (true, false) => access::kick_ppp(&endpoint, &username).await.map(drop),
                    }
                };
                let (enabled, kicked) = tokio::join!(enable, drop_session);
                if let Err(error) = enabled {
                    tracing::warn!(%error, %username, "router account not re-enabled");
                }
                if let Err(error) = kicked {
                    tracing::warn!(%error, %username, "router session not dropped");
                }
            });
        }
        Ok(None) => {}
        Err(error) => tracing::warn!(%error, "router of the customer not read"),
    }
}

/// The router and whether the hotspot user is the account, for a router that authenticates by itself.
async fn local_router(
    pool: &MySqlPool,
    customer: &Customer<'_>,
) -> Result<Option<(Endpoint, bool)>, sqlx::Error> {
    let Some(router_id) = customer.router_id else {
        return Ok(None);
    };
    let mode: Option<String> = sqlx::query_scalar("SELECT authMode FROM nas WHERE id = ?")
        .bind(router_id)
        .fetch_optional(pool)
        .await?;
    if !mode.is_some_and(|m| m.is_empty() || m == "local") {
        return Ok(None);
    }
    let hotspot = match customer.hotspot_if_typed {
        Some(id) => {
            sqlx::query_scalar::<_, String>("SELECT connectionType FROM pppoe_users WHERE id = ?")
                .bind(id)
                .fetch_optional(pool)
                .await?
                .is_some_and(|kind| kind == "HOTSPOT")
        }
        None => false,
    };
    Ok(endpoint(pool, router_id).await?.map(|e| (e, hotspot)))
}

pub(crate) async fn endpoint(
    pool: &MySqlPool,
    router_id: &str,
) -> Result<Option<Endpoint>, sqlx::Error> {
    let found = online::endpoints(pool, [router_id.to_owned()]).await?;
    Ok(found.into_iter().next().map(|(_, endpoint)| endpoint))
}

/// `disconnectPPPoEUser`: closes the open `radacct` row, sends the CoA Disconnect-Request and removes the session
/// over the router API, so the customer signs in again with the restored profile.
/// The result is the object the legacy function returns, which some routes pass on to the client.
pub(crate) async fn disconnect(state: &AppState, username: &str) -> Value {
    if !state.router_access {
        return json!({ "success": false, "error": "Router access is disabled" });
    }
    try_disconnect(&state.pool, username)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, username, "customer session not disconnected");
            json!({ "success": false, "error": "Database query failed" })
        })
}

pub(crate) async fn try_disconnect(pool: &MySqlPool, username: &str) -> Result<Value, sqlx::Error> {
    let open = sqlx::query(
        "SELECT nasipaddress, acctsessionid, framedipaddress, username FROM radacct
          WHERE username = ? AND acctstoptime IS NULL ORDER BY acctstarttime DESC LIMIT 1",
    )
    .bind(username)
    .fetch_optional(pool)
    .await?;
    let newest_active = "SELECT id FROM nas WHERE isActive = 1 ORDER BY createdAt DESC LIMIT 1";

    let Some(open) = open else {
        // Connected but not in radacct (local authentication, a rename, an accounting gap).
        let own: Option<String> = sqlx::query_scalar(
            "SELECT n.id FROM pppoe_users u JOIN nas n ON n.id = u.routerId WHERE u.username = ? LIMIT 1",
        )
        .bind(username)
        .fetch_optional(pool)
        .await?;
        let router = match own {
            Some(id) => Some(id),
            None => {
                sqlx::query_scalar(newest_active)
                    .fetch_optional(pool)
                    .await?
            }
        };
        let mut kicked = 0;
        if let Some(id) = router
            && let Some(endpoint) = endpoint(pool, &id).await?
        {
            match access::kick_ppp(&endpoint, username).await {
                Ok(count) => kicked = count,
                Err(error) => tracing::warn!(%error, username, "router session not dropped"),
            }
        }
        let message = if kicked > 0 {
            format!("Disconnected via MikroTik API ({kicked} session(s))")
        } else {
            "No active session".to_owned()
        };
        return Ok(json!({ "success": true, "message": message }));
    };

    let nas_address: String = open.try_get("nasipaddress")?;
    let session: String = open.try_get("acctsessionid")?;
    let framed: String = open.try_get("framedipaddress")?;
    let user: String = open.try_get("username")?;

    let mut nas =
        sqlx::query("SELECT id, nasname, ipAddress, secret FROM nas WHERE nasname = ? LIMIT 1")
            .bind(&nas_address)
            .fetch_optional(pool)
            .await?;
    if nas.is_none() {
        let id: Option<String> = sqlx::query_scalar(newest_active)
            .fetch_optional(pool)
            .await?;
        if let Some(id) = id {
            nas = sqlx::query("SELECT id, nasname, ipAddress, secret FROM nas WHERE id = ?")
                .bind(id)
                .fetch_optional(pool)
                .await?;
        }
    }
    let Some(nas) = nas else {
        return Ok(json!({ "success": false, "error": "NAS not configured" }));
    };
    let id: String = nas.try_get("id")?;
    let nasname: String = nas.try_get("nasname")?;
    // The management address (over a VPN, say) wins over the one the router reports.
    let target = nas
        .try_get::<Option<String>, _>("ipAddress")?
        .filter(|ip| !ip.is_empty())
        .unwrap_or(nasname);
    let secret = SecretString::from(nas.try_get::<String, _>("secret")?);

    let db = !session.is_empty()
        && mark_stopped(pool, &session).await.unwrap_or_else(|error| {
            tracing::warn!(%error, username, "session not marked stopped");
            false
        });

    let calling: Option<String> = if session.is_empty() {
        None
    } else {
        sqlx::query_scalar("SELECT callingstationid FROM radacct WHERE acctsessionid = ? LIMIT 1")
            .bind(&session)
            .fetch_optional(pool)
            .await?
    };
    let mut attributes = vec![("NAS-IP-Address", target.as_str())];
    if !framed.is_empty() {
        attributes.push(("Framed-IP-Address", &framed));
    }
    attributes.push(("User-Name", &user));
    if !session.is_empty() {
        attributes.push(("Acct-Session-Id", &session));
    }
    if let Some(mac) = calling.as_deref().filter(|mac| !mac.is_empty()) {
        attributes.push(("Calling-Station-Id", mac));
    }
    let coa = radclient::disconnect(&target, &secret, &attributes)
        .await
        .unwrap_or_else(|error| {
            tracing::warn!(%error, username, "CoA disconnect not sent");
            false
        });
    let mut api = false;

    if let Some(endpoint) = endpoint(pool, &id).await? {
        // Same address as the CoA packet.
        let endpoint = Endpoint {
            host: target,
            ..endpoint
        };
        match access::kick_first_ppp(&endpoint, username).await {
            Ok(count) => api = count > 0,
            Err(error) => tracing::warn!(%error, username, "router session not dropped"),
        }
    }
    let message = if api {
        format!("MikroTik API disconnected {username}")
    } else if coa {
        format!("CoA disconnected {username}")
    } else if db {
        "Session marked stopped in DB".to_owned()
    } else {
        "All disconnect methods failed".to_owned()
    };
    Ok(json!({
        "success": db || coa || api,
        "message": message,
        "apiSuccess": api,
        "coaSuccess": coa,
        "dbSuccess": db,
    }))
}

async fn mark_stopped(pool: &MySqlPool, session: &str) -> Result<bool, sqlx::Error> {
    let row = sqlx::query(
        "SELECT radacctid, acctstarttime FROM radacct WHERE acctsessionid = ? AND acctstoptime IS NULL LIMIT 1",
    )
    .bind(session)
    .fetch_optional(pool)
    .await?;
    let Some(row) = row else {
        return Ok(false);
    };
    let Some(started) = row.try_get::<Option<NaiveDateTime>, _>("acctstarttime")? else {
        return Ok(false);
    };
    let stopped = Utc::now().naive_utc();
    sqlx::query(
        "UPDATE radacct SET acctstoptime = ?, acctterminatecause = 'Admin-Reset', acctsessiontime = ?
          WHERE radacctid = ?",
    )
    .bind(stopped)
    .bind((stopped - started).num_seconds().max(0))
    .bind(row.try_get::<i64, _>("radacctid")?)
    .execute(pool)
    .await?;
    Ok(true)
}

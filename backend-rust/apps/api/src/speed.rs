//! Giving running PPPoE sessions a new speed (`mikrotik/rate-limit.ts`): a CoA packet first, then the RouterOS API,
//! and dropping the session last, so that the customer comes back with the new speed.

use std::sync::Arc;

use salfanet_integrations::mikrotik::sync;
use sqlx::{MySqlPool, Row};

use crate::{AppState, coa, router_access};

/// Every running session of a package, one after the other, in the background. Nothing without router access.
pub(crate) fn apply_to_sessions(state: &Arc<AppState>, profile: &str, rate: &str) {
    if !state.router_access {
        return;
    }
    let (state, profile, rate) = (state.clone(), profile.to_owned(), rate.to_owned());
    tokio::spawn(async move {
        let users: Vec<String> =
            match sqlx::query_scalar("SELECT username FROM pppoe_users WHERE profileId = ?")
                .bind(&profile)
                .fetch_all(&state.pool)
                .await
            {
                Ok(users) => users,
                Err(error) => {
                    tracing::error!(%error, "customers of the package not read");
                    return;
                }
            };
        for username in &users {
            match one(&state.pool, username, &rate).await {
                Ok(Some(way)) => tracing::info!(username, way, "session speed changed"),
                Ok(None) => {}
                Err(error) => tracing::error!(%error, username, "session speed not changed"),
            }
        }
    });
}

/// How the speed was changed, or `None` without a session or a router.
async fn one(
    pool: &MySqlPool,
    username: &str,
    rate: &str,
) -> Result<Option<&'static str>, sqlx::Error> {
    let Some(mut session) = coa::open_session(pool, username).await? else {
        return Ok(None);
    };
    let mut router = None;
    for sql in [
        "SELECT id, ipAddress, secret FROM nas WHERE nasname = ? OR ipAddress = ? LIMIT 1",
        "SELECT id, ipAddress, secret FROM nas WHERE isActive = 1 AND ? = ? LIMIT 1",
    ] {
        router = sqlx::query(sql)
            .bind(&session.nas)
            .bind(&session.nas)
            .fetch_optional(pool)
            .await?;
        if router.is_some() {
            break;
        }
    }
    let Some(router) = router else {
        return Ok(None);
    };
    // The packets go to the management address, which is reachable through the VPN.
    session.nas = router.try_get("ipAddress")?;
    let secret = coa::secret_or_default(router.try_get("secret")?);
    if coa::change_rate(username, &session, &secret, rate).await {
        return Ok(Some("coa"));
    }
    let id: String = router.try_get("id")?;
    if let Some(endpoint) = router_access::endpoint(pool, &id).await? {
        match sync::set_ppp_rate(&endpoint, username, rate).await {
            Ok(true) => return Ok(Some("api")),
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, username, "router did not take the speed"),
        }
    }
    Ok(coa::dropped(username, &session, &secret)
        .await
        .then_some("disconnect"))
}

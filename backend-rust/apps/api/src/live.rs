//! What each router says about its own PPP sessions, kept for twenty seconds.
//!
//! The customer app polls every thirty seconds; without this, every customer would open their own API session on the
//! router. The legacy backend keeps the same list in Redis; this one is in memory and not shared with it. A router
//! that could not be asked is remembered too, so that a dead one holds up one caller and not a queue of them.

use std::{
    collections::HashMap,
    sync::{Arc, Mutex, PoisonError},
    time::{Duration, Instant},
};

use salfanet_domain::online;
use salfanet_integrations::mikrotik::{self, PppSession};
use sqlx::MySqlPool;

const KEEP: Duration = Duration::from_secs(20);

/// `None`: the router did not answer.
type Answer = Option<Arc<Vec<PppSession>>>;
type Slot = Arc<tokio::sync::Mutex<Option<(Instant, Answer)>>>;

#[derive(Default)]
pub struct Sessions {
    routers: Mutex<HashMap<String, Slot>>,
}

impl Sessions {
    /// The sessions of one router, or `None` when it has no login, cannot be reached or refuses.
    pub(crate) async fn of(&self, pool: &MySqlPool, router: &str) -> Answer {
        let slot = Arc::clone(
            self.routers
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .entry(router.to_owned())
                .or_default(),
        );
        // Held while asking: others who want the same router wait for this answer.
        let mut kept = slot.lock().await;
        if let Some((at, answer)) = kept.as_ref()
            && at.elapsed() < KEEP
        {
            return answer.clone();
        }
        let answer = ask(pool, router).await;
        *kept = Some((Instant::now(), answer.clone()));
        answer
    }
}

async fn ask(pool: &MySqlPool, router: &str) -> Answer {
    let endpoint = match online::endpoints(pool, [router.to_owned()]).await {
        Ok(found) => found.into_iter().next()?.1,
        Err(error) => {
            tracing::error!(%error, "could not read the router");
            return None;
        }
    };
    match mikrotik::ppp_sessions(&endpoint).await {
        Ok(sessions) => Some(Arc::new(sessions)),
        Err(error) => {
            tracing::warn!(host = %endpoint.host, %error, "cannot list PPP sessions");
            None
        }
    }
}

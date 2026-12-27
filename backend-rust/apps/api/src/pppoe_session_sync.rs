//! The `pppoe_session_sync` job: brings open `radacct` rows in line with the PPP sessions the routers report. A row
//! whose customer is gone from a router that answered is closed, as is a row of an unknown name; a customer who is
//! online without a row gets one. The routers are only read.

use std::collections::{HashMap, HashSet};

use chrono::{NaiveDateTime, TimeDelta, Utc};
use salfanet_domain::{online, period::CompanyClock};
use salfanet_integrations::mikrotik::{self, DetailedSession};
use serde_json::{Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row};

use crate::AppState;

/// The most open rows one run looks at, as in the legacy job.
const OPEN_LIMIT: u32 = 500;
const BATCH: usize = 50;
const FAILED: &str = "Database query failed";

struct Nas {
    id: String,
    name: String,
    nas: String,
    ip: Option<String>,
}

struct Open {
    row: i64,
    username: String,
    nas: String,
}

#[derive(Default)]
struct Tally {
    synced: u32,
    closed: usize,
    orphaned: usize,
    total: usize,
    created: u32,
}

/// What the answering routers report, keyed by both of their addresses.
struct Active {
    by_address: HashMap<String, HashSet<String>>,
    names: Vec<String>,
}

async fn ask(
    pool: &MySqlPool,
    routers: &[Nas],
    errors: &mut Vec<String>,
) -> Result<(Active, Vec<(String, mikrotik::Endpoint)>, bool), sqlx::Error> {
    let found = online::endpoints(pool, routers.iter().map(|r| r.id.clone())).await?;
    let mut active = Active {
        by_address: HashMap::new(),
        names: Vec::new(),
    };
    let mut endpoints = Vec::new();
    let mut seen = HashSet::new();
    let mut answered = false;
    for router in routers {
        let Some((id, endpoint)) = found.iter().find(|(id, _)| *id == router.id) else {
            errors.push(format!(
                "Router {} API failed: router has no API credentials",
                router.name
            ));
            continue;
        };
        endpoints.push((id.clone(), endpoint.clone()));
        let sessions = match mikrotik::ppp_sessions(endpoint).await {
            Ok(sessions) => sessions,
            Err(error) => {
                errors.push(format!("Router {} API failed: {error}", router.name));
                continue;
            }
        };
        let names: HashSet<String> = sessions.into_iter().map(|s| s.username).collect();
        for name in &names {
            if seen.insert(name.clone()) {
                active.names.push(name.clone());
            }
        }
        let ip = router.ip.clone().filter(|ip| !ip.is_empty());
        let address = if router.nas.is_empty() {
            ip.clone().unwrap_or_default()
        } else {
            router.nas.clone()
        };
        if let Some(ip) = ip
            && ip != address
        {
            active.by_address.insert(ip, names.clone());
        }
        active.by_address.insert(address, names);
        answered = true;
    }
    Ok((active, endpoints, answered))
}

/// The values of `column` among `wanted`, spelled as stored.
async fn known(
    pool: &MySqlPool,
    select: &'static str,
    wanted: &HashSet<&str>,
) -> Result<HashSet<String>, sqlx::Error> {
    if wanted.is_empty() {
        return Ok(HashSet::new());
    }
    let mut query = QueryBuilder::new(select);
    let mut list = query.separated(", ");
    for name in wanted {
        list.push_bind(*name);
    }
    list.push_unseparated(")");
    query
        .build_query_scalar::<String>()
        .fetch_all(pool)
        .await
        .map(|names| names.into_iter().collect())
}

async fn close(
    pool: &MySqlPool,
    rows: &[i64],
    cause: &str,
    now: NaiveDateTime,
    label: &str,
    errors: &mut Vec<String>,
) -> usize {
    let mut closed = 0;
    for batch in rows.chunks(BATCH) {
        let mut query = QueryBuilder::new("UPDATE radacct SET acctstoptime = ");
        query.push_bind(now);
        query.push(", acctupdatetime = ").push_bind(now);
        query.push(", acctterminatecause = ").push_bind(cause);
        query.push(" WHERE radacctid IN (");
        let mut list = query.separated(", ");
        for row in batch {
            list.push_bind(row);
        }
        list.push_unseparated(")");
        match query.build().execute(pool).await {
            Ok(_) => closed += batch.len(),
            Err(error) => {
                tracing::warn!(%error, "{label} sessions not closed");
                errors.push(format!("{label} close error: {FAILED}"));
            }
        }
    }
    closed
}

fn cut(text: &str, length: usize) -> String {
    text.chars().take(length).collect()
}

/// Seconds online and when that began.
fn started(live: Option<&DetailedSession>, now: NaiveDateTime) -> (i64, NaiveDateTime) {
    let seconds = live.map_or(0, |s| s.uptime_seconds);
    let start = TimeDelta::try_seconds(seconds)
        .filter(|_| seconds > 0)
        .and_then(|length| now.checked_sub_signed(length))
        .unwrap_or(now);
    (seconds, start)
}

async fn add(
    pool: &MySqlPool,
    username: &str,
    router_id: &str,
    live: Option<&DetailedSession>,
    now: NaiveDateTime,
) -> Result<bool, sqlx::Error> {
    let router = sqlx::query("SELECT nasname, ipAddress FROM nas WHERE id = ?")
        .bind(router_id)
        .fetch_optional(pool)
        .await?;
    let Some(router) = router else {
        return Ok(false);
    };
    let nas: String = router.try_get("nasname")?;
    let address = if nas.is_empty() {
        router
            .try_get::<Option<String>, _>("ipAddress")?
            .unwrap_or_default()
    } else {
        nas
    };
    let open =
        sqlx::query("SELECT 1 FROM radacct WHERE username = ? AND acctstoptime IS NULL LIMIT 1")
            .bind(username)
            .fetch_optional(pool)
            .await?;
    if open.is_some() {
        return Ok(false);
    }
    let (seconds, start) = started(live, now);
    let stamp = Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO radacct (acctsessionid, acctuniqueid, username, realm, nasipaddress, nasportid, nasporttype,
                acctstarttime, acctupdatetime, acctstoptime, acctsessiontime, acctauthentic, connectinfo_start,
                acctinputoctets, acctoutputoctets, calledstationid, callingstationid, acctterminatecause,
                servicetype, framedprotocol, framedipaddress)
         VALUES (?, ?, ?, NULL, ?, '', 'Ethernet', ?, ?, NULL, ?, 'RADIUS', '', ?, ?, '', ?, '',
                'Framed-User', 'PPP', ?)",
    )
    .bind(format!("mt-sync-{stamp}-{}", cut(username, 8)))
    .bind(format!("mt-{username}-{stamp}"))
    .bind(username)
    .bind(address)
    .bind(start)
    .bind(now)
    .bind(seconds)
    .bind(live.map_or(0, |s| s.received))
    .bind(live.map_or(0, |s| s.sent))
    .bind(cut(live.and_then(|s| s.mac.as_deref()).unwrap_or_default(), 50))
    .bind(cut(live.and_then(|s| s.address.as_deref()).unwrap_or_default(), 15))
    .execute(pool)
    .await?;
    Ok(true)
}

/// Rows for customers who are online without one, and fresh figures for the rows added that way.
async fn mirror(
    pool: &MySqlPool,
    open: &[Open],
    active: &Active,
    endpoints: Vec<(String, mikrotik::Endpoint)>,
    now: NaiveDateTime,
) -> Result<u32, sqlx::Error> {
    let listed: HashSet<&str> = open.iter().map(|s| s.username.as_str()).collect();
    let missing: Vec<&str> = active
        .names
        .iter()
        .map(String::as_str)
        .filter(|name| !listed.contains(name))
        .collect();
    let mut customers: Vec<(String, Option<String>)> = Vec::new();
    if !missing.is_empty() {
        let mut query =
            QueryBuilder::new("SELECT username, routerId FROM pppoe_users WHERE username IN (");
        let mut list = query.separated(", ");
        for name in &missing {
            list.push_bind(*name);
        }
        list.push_unseparated(")");
        for row in query.build().fetch_all(pool).await? {
            customers.push((row.try_get("username")?, row.try_get("routerId")?));
        }
    }
    let synthetic = sqlx::query(
        "SELECT CAST(radacctid AS SIGNED) AS radacctid, username FROM radacct
          WHERE acctstoptime IS NULL AND acctsessionid LIKE 'mt-sync-%'",
    )
    .fetch_all(pool)
    .await?;
    if customers.is_empty() && synthetic.is_empty() {
        return Ok(0);
    }

    let detailed = mikrotik::detailed_sessions(endpoints, true, false).await;
    let mut live: HashMap<&str, &DetailedSession> = HashMap::new();
    for session in &detailed {
        live.entry(&session.username).or_insert(session);
    }

    let mut created = 0;
    for (username, router) in &customers {
        let Some(router) = router else {
            continue;
        };
        match add(
            pool,
            username,
            router,
            live.get(username.as_str()).copied(),
            now,
        )
        .await
        {
            Ok(true) => created += 1,
            Ok(false) => {}
            Err(error) => tracing::warn!(%error, username, "session row not added"),
        }
    }
    for row in synthetic {
        let username: String = row.try_get("username")?;
        let Some(session) = live.get(username.as_str()) else {
            continue;
        };
        let updated = sqlx::query(
            "UPDATE radacct SET framedipaddress = ?, callingstationid = ?, acctupdatetime = ?, acctsessiontime = ?,
                    acctinputoctets = ?, acctoutputoctets = ?
              WHERE radacctid = ?",
        )
        .bind(cut(session.address.as_deref().unwrap_or_default(), 15))
        .bind(cut(session.mac.as_deref().unwrap_or_default(), 50))
        .bind(now)
        .bind(session.uptime_seconds)
        .bind(session.received)
        .bind(session.sent)
        .bind(row.try_get::<i64, _>("radacctid")?)
        .execute(pool)
        .await;
        if let Err(error) = updated {
            tracing::warn!(%error, username, "session row not refreshed");
        }
    }
    Ok(created)
}

async fn sync(state: &AppState, errors: &mut Vec<String>) -> Result<Tally, sqlx::Error> {
    let pool = &state.pool;
    let clock = CompanyClock::load(pool, state.fallback_timezone).await?;
    // The company's wall clock, which is how accounting times are stored.
    let now = Utc::now().naive_utc() + clock.offset();

    let routers = sqlx::query("SELECT id, name, nasname, ipAddress FROM nas WHERE isActive = 1")
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            Ok(Nas {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                nas: row.try_get("nasname")?,
                ip: row.try_get("ipAddress")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    if routers.is_empty() {
        return Ok(Tally::default());
    }
    let (active, endpoints, answered) = ask(pool, &routers, errors).await?;

    let mut query = QueryBuilder::new(
        "SELECT CAST(radacctid AS SIGNED) AS radacctid, username, nasipaddress FROM radacct
          WHERE acctstoptime IS NULL LIMIT ",
    );
    query.push(OPEN_LIMIT);
    let open = query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            Ok(Open {
                row: row.try_get("radacctid")?,
                username: row.try_get("username")?,
                nas: row.try_get("nasipaddress")?,
            })
        })
        .collect::<Result<Vec<_>, sqlx::Error>>()?;
    // As the legacy job does: with nothing open, nothing is added either.
    if open.is_empty() {
        return Ok(Tally::default());
    }

    let names: HashSet<&str> = open.iter().map(|s| s.username.as_str()).collect();
    let customers = known(
        pool,
        "SELECT username FROM pppoe_users WHERE username IN (",
        &names,
    )
    .await?;
    let vouchers = known(
        pool,
        "SELECT code FROM hotspot_vouchers WHERE code IN (",
        &names,
    )
    .await?;

    let mut tally = Tally {
        total: open.len(),
        ..Tally::default()
    };
    let (mut stale, mut unknown) = (Vec::new(), Vec::new());
    for session in &open {
        let customer = customers.contains(&session.username);
        let voucher = vouchers.contains(&session.username);
        if !customer && !voucher {
            unknown.push(session.row);
        } else if voucher && !customer {
            // Hotspot sessions are not in `/ppp/active`; the hotspot job looks after them.
            tally.synced += 1;
        } else if active
            .by_address
            .get(&session.nas)
            .is_some_and(|names| !names.contains(&session.username))
        {
            stale.push(session.row);
        } else {
            // Online, or on a router that did not answer: left open.
            tally.synced += 1;
        }
    }
    tally.closed = close(pool, &stale, "Session-Timeout-Cron", now, "Stale", errors).await;
    tally.orphaned = close(
        pool,
        &unknown,
        "Orphaned-Session-Cleanup",
        now,
        "Orphan",
        errors,
    )
    .await;
    if answered {
        tally.created = mirror(pool, &open, &active, endpoints, now).await?;
    }
    Ok(tally)
}

/// The result object of the legacy job. A failure is reported in `errors`, never returned.
pub(crate) async fn run(state: &AppState) -> Value {
    let mut errors = Vec::new();
    let tally = sync(state, &mut errors).await.unwrap_or_else(|error| {
        tracing::warn!(%error, "PPPoE session sync failed");
        errors.push(FAILED.to_owned());
        Tally::default()
    });
    json!({
        "synced": tally.synced,
        "closed": tally.closed,
        "orphaned": tally.orphaned,
        "total": tally.total,
        "created": tally.created,
        "errors": errors,
    })
}

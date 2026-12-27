//! The `hotspot_sync` job. On top of what `hotspot_voucher_sync` reads from routers and RADIUS, it ends vouchers
//! whose time is up, closes their sessions, adds a `radacct` row for a voucher that a router reports online without
//! one (and closes such a row when the voucher is gone from the routers), and lowers `Session-Timeout` to the time
//! that is left. The routers are only read.

use std::collections::{HashMap, HashSet};

use chrono::{NaiveDateTime, Utc};
use salfanet_domain::online;
use salfanet_integrations::mikrotik::{self, DetailedSession};
use serde_json::{Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row};

use crate::{AppState, collector_pay::when, collector_setoran::now_ms, hotspot_status};

const FAILED: &str = "Database query failed";
/// Rows added by this job; only these are closed again when the router no longer lists the voucher.
const OWN_ROWS: &str = "hs-sync-";

#[derive(Default)]
struct Tally {
    expired: u64,
    closed: u64,
    total: i64,
    activated: usize,
    updated: usize,
    created: u32,
    ended: u32,
    timeouts: u32,
}

struct Voucher {
    code: String,
    first: NaiveDateTime,
    router: Option<String>,
}

fn note(errors: &mut Vec<String>, step: &str, error: &sqlx::Error) {
    tracing::warn!(%error, step, "hotspot sync step failed");
    errors.push(format!("{step}: {FAILED}"));
}

async fn close_expired(pool: &MySqlPool, now: NaiveDateTime) -> Result<u64, sqlx::Error> {
    sqlx::query(
        "UPDATE radacct SET acctstoptime = ?, acctupdatetime = ?, acctterminatecause = 'Voucher-Expired'
          WHERE acctstoptime IS NULL
            AND username IN (SELECT code FROM hotspot_vouchers WHERE status = 'EXPIRED')",
    )
    .bind(now)
    .bind(now)
    .execute(pool)
    .await
    .map(|done| done.rows_affected())
}

/// What the routers of these vouchers report online, one session per voucher: the one with the most traffic.
async fn connected(
    pool: &MySqlPool,
    vouchers: &[Voucher],
) -> Result<(HashMap<String, DetailedSession>, HashMap<String, String>), sqlx::Error> {
    let wanted: HashSet<&str> = vouchers
        .iter()
        .filter_map(|v| v.router.as_deref())
        .collect();
    let mut addresses = HashMap::new();
    let mut active = Vec::new();
    if !wanted.is_empty() {
        let mut query = QueryBuilder::new(
            "SELECT id, nasname, ipAddress FROM nas WHERE isActive = 1 AND id IN (",
        );
        let mut list = query.separated(", ");
        for id in &wanted {
            list.push_bind(*id);
        }
        list.push_unseparated(") ORDER BY id");
        for row in query.build().fetch_all(pool).await? {
            let id: String = row.try_get("id")?;
            let nas: String = row.try_get("nasname")?;
            let address = if nas.is_empty() {
                row.try_get::<Option<String>, _>("ipAddress")?
                    .unwrap_or_default()
            } else {
                nas
            };
            active.push(id.clone());
            addresses.insert(id, address);
        }
    }
    let endpoints = online::endpoints(pool, active).await?;
    // A voucher of a router without API login is left alone.
    addresses.retain(|id, _| endpoints.iter().any(|(known, _)| known == id));
    let codes: HashSet<&str> = vouchers.iter().map(|v| v.code.as_str()).collect();
    let mut live: HashMap<String, DetailedSession> = HashMap::new();
    for session in mikrotik::detailed_sessions(endpoints, false, true).await {
        if !codes.contains(session.username.as_str()) {
            continue;
        }
        let traffic = |s: &DetailedSession| s.received.saturating_add(s.sent);
        match live.get(&session.username) {
            Some(known) if traffic(known) > traffic(&session) => {}
            _ => {
                live.insert(session.username.clone(), session);
            }
        }
    }
    Ok((live, addresses))
}

async fn add(
    pool: &MySqlPool,
    voucher: &Voucher,
    address: &str,
    live: &DetailedSession,
    now: NaiveDateTime,
) -> Result<(), sqlx::Error> {
    let stamp = Utc::now().timestamp_millis();
    sqlx::query(
        "INSERT INTO radacct (acctsessionid, acctuniqueid, username, realm, nasipaddress, nasportid, nasporttype,
                acctstarttime, acctupdatetime, acctstoptime, acctsessiontime, acctauthentic, connectinfo_start,
                acctinputoctets, acctoutputoctets, calledstationid, callingstationid, acctterminatecause,
                servicetype, framedprotocol, framedipaddress)
         VALUES (?, ?, ?, NULL, ?, '', 'Ethernet', ?, ?, NULL, ?, 'RADIUS', '', ?, ?, '', ?, '',
                'Framed-User', 'PPP', ?)",
    )
    .bind(format!("{OWN_ROWS}{stamp}-{}", voucher.code))
    .bind(format!("hs-{}-{stamp}", voucher.code))
    .bind(&voucher.code)
    .bind(address)
    .bind(voucher.first)
    .bind(now)
    .bind(live.uptime_seconds)
    .bind(live.received)
    .bind(live.sent)
    .bind(live.mac.as_deref().unwrap_or_default())
    .bind(live.address.as_deref().unwrap_or_default())
    .execute(pool)
    .await?;
    Ok(())
}

/// Adds and closes this job's own rows.
async fn mirror(
    pool: &MySqlPool,
    now: NaiveDateTime,
    tally: &mut Tally,
) -> Result<(), sqlx::Error> {
    let vouchers = sqlx::query(
        "SELECT code, firstLoginAt, routerId FROM hotspot_vouchers
          WHERE status = 'ACTIVE' AND firstLoginAt IS NOT NULL ORDER BY id",
    )
    .fetch_all(pool)
    .await?
    .iter()
    .filter_map(|row| {
        let first = when(row, "firstLoginAt")?;
        Some(row.try_get("code").and_then(|code| {
            Ok(Voucher {
                code,
                first,
                router: row.try_get("routerId")?,
            })
        }))
    })
    .collect::<Result<Vec<_>, sqlx::Error>>()?;
    if vouchers.is_empty() {
        return Ok(());
    }
    let open = sqlx::query(
        "SELECT CAST(a.radacctid AS SIGNED) AS radacctid, a.username, a.acctsessionid FROM radacct a
           JOIN hotspot_vouchers v ON v.code = a.username
          WHERE a.acctstoptime IS NULL AND v.status = 'ACTIVE' AND v.firstLoginAt IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    let (live, addresses) = connected(pool, &vouchers).await?;
    let mut listed = HashSet::new();
    for row in &open {
        listed.insert(row.try_get::<String, _>("username")?);
    }
    for voucher in vouchers.iter().filter(|v| !listed.contains(&v.code)) {
        let Some(session) = live.get(&voucher.code) else {
            continue;
        };
        let Some(address) = voucher.router.as_ref().and_then(|id| addresses.get(id)) else {
            continue;
        };
        match add(pool, voucher, address, session, now).await {
            Ok(()) => tally.created += 1,
            Err(error) => tracing::warn!(%error, code = voucher.code, "session row not added"),
        }
    }
    for row in &open {
        let username: String = row.try_get("username")?;
        let session: String = row.try_get("acctsessionid")?;
        if !session.starts_with(OWN_ROWS) || live.contains_key(&username) {
            continue;
        }
        let done = sqlx::query(
            "UPDATE radacct SET acctstoptime = ?, acctupdatetime = ?, acctterminatecause = 'Hotspot-Disconnect'
              WHERE radacctid = ?",
        )
        .bind(now)
        .bind(now)
        .bind(row.try_get::<i64, _>("radacctid")?)
        .execute(pool)
        .await;
        match done {
            Ok(_) => tally.ended += 1,
            Err(error) => tracing::warn!(%error, username, "session row not closed"),
        }
    }
    Ok(())
}

/// The profile name as it appears in a voucher's own RADIUS group.
fn slug(profile: &str) -> String {
    profile
        .to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

async fn time_left(pool: &MySqlPool, now: NaiveDateTime) -> Result<u32, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT v.code, v.expiresAt, p.name FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId
          WHERE v.status = 'ACTIVE' AND v.expiresAt IS NOT NULL",
    )
    .fetch_all(pool)
    .await?;
    let mut done = 0;
    for row in &rows {
        let code: String = row.try_get("code")?;
        let Some(end) = when(row, "expiresAt") else {
            continue;
        };
        let group = format!(
            "hotspot-{}-{code}",
            slug(&row.try_get::<String, _>("name")?)
        );
        // At least one second: zero would mean no limit.
        let left = (end - now).num_seconds().max(1);
        let set = sqlx::query(
            "UPDATE radgroupreply SET value = ? WHERE groupname = ? AND attribute = 'Session-Timeout'",
        )
        .bind(left.to_string())
        .bind(group)
        .execute(pool)
        .await;
        match set {
            Ok(_) => done += 1,
            Err(error) => tracing::warn!(%error, code, "Session-Timeout not updated"),
        }
    }
    Ok(done)
}

/// The result object of the legacy job. A failed step is reported in `errors` and the others still run.
pub(crate) async fn run(state: &AppState) -> Value {
    let pool = &state.pool;
    // Voucher times are Prisma columns, in UTC.
    let now = now_ms();
    let mut errors = Vec::new();
    let mut tally = Tally::default();

    match hotspot_status::sync_all(pool).await {
        Ok(done) => {
            tally.updated = done.updated;
            tally.activated = done.radius.activated;
            errors.extend(
                done.results
                    .iter()
                    .filter_map(|r| r["errors"].as_array())
                    .flatten()
                    .filter_map(|e| e.as_str().map(str::to_owned)),
            );
        }
        Err(error) => note(&mut errors, "Voucher sync", &error),
    }

    let expired = sqlx::query(
        "UPDATE hotspot_vouchers SET status = 'EXPIRED', updatedAt = ?
          WHERE status IN ('WAITING', 'ACTIVE') AND expiresAt < ?",
    )
    .bind(now)
    .bind(now)
    .execute(pool)
    .await;
    match expired {
        Ok(done) => tally.expired = done.rows_affected(),
        Err(error) => note(&mut errors, "Expire vouchers", &error),
    }
    match close_expired(pool, now).await {
        Ok(count) => tally.closed = count,
        Err(error) => note(&mut errors, "Close expired sessions", &error),
    }
    if let Err(error) = mirror(pool, now, &mut tally).await {
        note(&mut errors, "Synthetic radacct", &error);
    }
    match time_left(pool, now).await {
        Ok(count) => tally.timeouts = count,
        Err(error) => note(&mut errors, "Session-Timeout update", &error),
    }
    let active = sqlx::query_scalar::<_, i64>(
        "SELECT COUNT(*) FROM hotspot_vouchers WHERE status = 'ACTIVE'",
    )
    .fetch_one(pool)
    .await;
    match active {
        Ok(count) => tally.total = count,
        Err(error) => note(&mut errors, "Count vouchers", &error),
    }

    json!({
        "expired": tally.expired,
        "expiredSessionsClosed": tally.closed,
        "total": tally.total,
        "activated": tally.activated,
        "mikrotikUpdated": tally.updated,
        "syntheticCreated": tally.created,
        "syntheticClosed": tally.ended,
        "timeoutUpdated": tally.timeouts,
        "errors": errors,
    })
}

#[cfg(test)]
mod tests {
    use super::slug;

    #[test]
    fn group_names_keep_letters_and_digits_only() {
        assert_eq!(slug("Paket 1 Hari (5M)"), "paket1hari5m");
    }
}

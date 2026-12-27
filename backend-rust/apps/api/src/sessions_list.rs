//! `GET /api/sessions` (sessions.view): who is online, from RADIUS accounting and from the routers themselves.
//!
//! As the legacy route does, it first closes accounting rows that stopped reporting hours ago. The routers are only
//! read.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Json,
    extract::{RawQuery, State},
    http::HeaderMap,
};
use chrono::{NaiveDateTime, Utc};
use salfanet_domain::{online, period::CompanyClock};
use salfanet_integrations::mikrotik::{self, DetailedSession, Kind};
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row};

use crate::{
    AppState,
    admin::{failed, require},
    error::ApiError,
    query::{Params, parse_int},
};

const FAILED: &str = "Internal server error";

const CLOSE_STALE: &str = "UPDATE radacct
       SET acctstoptime = acctupdatetime, acctterminatecause = 'Lost-Carrier',
           acctsessiontime = TIMESTAMPDIFF(SECOND, acctstarttime, acctupdatetime)
     WHERE acctstoptime IS NULL AND acctupdatetime IS NOT NULL
       AND TIMESTAMPDIFF(HOUR, acctupdatetime, NOW()) > 8
       AND TIMESTAMPDIFF(HOUR, acctupdatetime, NOW()) < 720";

#[derive(Clone, Serialize)]
struct RouterRef {
    id: String,
    name: String,
}

#[derive(Clone, Serialize)]
struct Customer {
    id: String,
    #[serde(rename = "customerId")]
    customer_id: Option<String>,
    name: String,
    phone: String,
    profile: Option<String>,
    area: Option<RouterRef>,
}

#[derive(Clone, Serialize)]
struct Voucher {
    id: String,
    status: String,
    profile: Option<String>,
    #[serde(rename = "batchCode")]
    batch_code: Option<String>,
    #[serde(rename = "expiresAt")]
    expires_at: Option<String>,
    agent: Option<RouterRef>,
}

struct StoredVoucher {
    voucher: Voucher,
    first_login: Option<NaiveDateTime>,
    router: Option<(String, String, String)>,
}

/// One row of the answer; the field order is the order in the JSON.
#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
struct Session {
    id: String,
    username: String,
    session_id: Option<String>,
    #[serde(rename = "type")]
    kind: &'static str,
    nas_ip_address: Option<String>,
    framed_ip_address: Option<String>,
    mac_address: String,
    called_station_id: String,
    start_time: Option<String>,
    last_update: Option<String>,
    duration: i64,
    duration_formatted: String,
    upload_bytes: i64,
    download_bytes: i64,
    total_bytes: i64,
    upload_formatted: String,
    download_formatted: String,
    total_formatted: String,
    router: RouterRef,
    user: Option<Customer>,
    voucher: Option<Voucher>,
    data_source: &'static str,
}

impl Session {
    fn set_traffic(&mut self, upload: i64, download: i64) {
        self.upload_bytes = upload;
        self.download_bytes = download;
        self.total_bytes = upload.saturating_add(download);
        self.upload_formatted = bytes_text(upload);
        self.download_formatted = bytes_text(download);
        self.total_formatted = bytes_text(self.total_bytes);
    }

    fn set_duration(&mut self, seconds: i64) {
        self.duration = seconds;
        self.duration_formatted = duration_text(seconds);
    }

    fn has_mac(&self) -> bool {
        !self.mac_address.is_empty() && self.mac_address != "-"
    }
}

/// `toFixed(2)` of the value in the largest unit, halves rounded up as JavaScript does.
pub(crate) fn bytes_text(bytes: i64) -> String {
    const UNITS: [&str; 5] = ["B", "KB", "MB", "GB", "TB"];
    let Ok(bytes) = u128::try_from(bytes) else {
        return "0 B".to_owned();
    };
    if bytes == 0 {
        return "0 B".to_owned();
    }
    let mut unit = 0;
    let mut size: u128 = 1;
    while unit < UNITS.len() - 1 && bytes >= size * 1024 {
        size *= 1024;
        unit += 1;
    }
    let cents = (bytes * 100 + size / 2) / size;
    format!("{}.{:02} {}", cents / 100, cents % 100, UNITS[unit])
}

fn duration_text(seconds: i64) -> String {
    if seconds == 0 {
        return "0s".to_owned();
    }
    let (days, hours) = (seconds / 86_400, seconds % 86_400 / 3600);
    let (minutes, rest) = (seconds % 3600 / 60, seconds % 60);
    if days > 0 {
        format!("{days}d {hours}h {minutes}m")
    } else if hours > 0 {
        format!("{hours}h {minutes}m {rest}s")
    } else if minutes > 0 {
        format!("{minutes}m {rest}s")
    } else {
        format!("{rest}s")
    }
}

fn iso_ms(ms: i64) -> String {
    chrono::DateTime::from_timestamp_millis(ms)
        .unwrap_or_default()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

/// A stored DATETIME read as if it were UTC.
fn ms(value: NaiveDateTime) -> i64 {
    value.and_utc().timestamp_millis()
}

pub(crate) fn like(text: &str) -> String {
    let escaped = text
        .replace('\\', "\\\\")
        .replace('%', "\\%")
        .replace('_', "\\_");
    format!("%{escaped}%")
}

/// `Array.prototype.slice`.
fn slice<T: Clone>(all: &[T], from: i64, to: i64) -> Vec<T> {
    let length = i64::try_from(all.len()).unwrap_or(i64::MAX);
    let place = |at: i64| {
        let at = if at < 0 {
            length.saturating_add(at).max(0)
        } else {
            at.min(length)
        };
        usize::try_from(at).unwrap_or(0)
    };
    all.get(place(from)..place(to).max(place(from)))
        .map(<[T]>::to_vec)
        .unwrap_or_default()
}

struct Nas {
    id: String,
    name: String,
    nas_ip: String,
    ip: Option<String>,
    local_auth: bool,
}

async fn routers(pool: &MySqlPool, only: Option<&str>) -> Result<Vec<Nas>, sqlx::Error> {
    let mut query = QueryBuilder::new(
        "SELECT id, name, nasname, ipAddress, authMode FROM nas WHERE isActive = 1",
    );
    if let Some(only) = only {
        query.push(" AND id = ").push_bind(only.to_owned());
    }
    query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            Ok(Nas {
                id: row.try_get("id")?,
                name: row.try_get("name")?,
                nas_ip: row.try_get("nasname")?,
                ip: row.try_get("ipAddress")?,
                local_auth: row.try_get::<String, _>("authMode")? == "local",
            })
        })
        .collect()
}

async fn customers(
    pool: &MySqlPool,
    names: &[String],
) -> Result<HashMap<String, Customer>, sqlx::Error> {
    if names.is_empty() {
        return Ok(HashMap::new());
    }
    let mut query = QueryBuilder::new(
        "SELECT u.id, u.username, u.customer_id, u.name, u.phone, p.name AS profile, a.id AS area_id,
                a.name AS area_name
           FROM pppoe_users u
           LEFT JOIN pppoe_profiles p ON p.id = u.profileId
           LEFT JOIN pppoe_areas a ON a.id = u.areaId
          WHERE u.username IN (",
    );
    let mut list = query.separated(", ");
    for name in names {
        list.push_bind(name);
    }
    list.push_unseparated(")");
    query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            let area = row
                .try_get::<Option<String>, _>("area_id")?
                .zip(row.try_get::<Option<String>, _>("area_name")?)
                .map(|(id, name)| RouterRef { id, name });
            Ok((
                row.try_get("username")?,
                Customer {
                    id: row.try_get("id")?,
                    customer_id: row.try_get("customer_id")?,
                    name: row.try_get("name")?,
                    phone: row.try_get("phone")?,
                    profile: row.try_get("profile")?,
                    area,
                },
            ))
        })
        .collect()
}

const VOUCHERS: &str = "SELECT v.id, v.code, CAST(v.status AS CHAR) AS status, v.batchCode, v.firstLoginAt, v.expiresAt,
        a.id AS agent_id, a.name AS agent_name, p.name AS profile, n.id AS router_id, n.name AS router_name,
        n.nasname AS router_ip
   FROM hotspot_vouchers v
   LEFT JOIN hotspot_profiles p ON p.id = v.profileId
   LEFT JOIN agents a ON a.id = v.agentId
   LEFT JOIN nas n ON n.id = v.routerId
  WHERE ";

fn stored_voucher(row: &sqlx::mysql::MySqlRow) -> Result<(String, StoredVoucher), sqlx::Error> {
    let text = |column: &str| row.try_get::<Option<String>, _>(column);
    let agent = text("agent_id")?
        .zip(text("agent_name")?)
        .map(|(id, name)| RouterRef { id, name });
    let router = text("router_id")?
        .zip(text("router_name")?)
        .zip(text("router_ip")?)
        .map(|((id, name), ip)| (id, name, ip));
    Ok((
        row.try_get("code")?,
        StoredVoucher {
            voucher: Voucher {
                id: row.try_get("id")?,
                status: row.try_get("status")?,
                profile: text("profile")?,
                batch_code: text("batchCode")?,
                expires_at: row
                    .try_get::<Option<NaiveDateTime>, _>("expiresAt")?
                    .map(|v| iso_ms(ms(v))),
                agent,
            },
            first_login: row.try_get("firstLoginAt")?,
            router,
        },
    ))
}

async fn vouchers(
    pool: &MySqlPool,
    codes: &[String],
) -> Result<HashMap<String, StoredVoucher>, sqlx::Error> {
    if codes.is_empty() {
        return Ok(HashMap::new());
    }
    let mut query = QueryBuilder::new(VOUCHERS);
    query.push("v.code IN (");
    let mut list = query.separated(", ");
    for code in codes {
        list.push_bind(code);
    }
    list.push_unseparated(")");
    query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(stored_voucher)
        .collect()
}

/// ACTIVE vouchers with no open accounting row: signed in on the router without RADIUS hearing about it.
async fn orphans(
    pool: &MySqlPool,
    listed: &HashSet<&str>,
    router: Option<&str>,
) -> Result<Vec<(String, StoredVoucher)>, sqlx::Error> {
    let mut query = QueryBuilder::new(VOUCHERS);
    query.push(
        "v.status = 'ACTIVE' AND v.firstLoginAt IS NOT NULL AND (v.expiresAt IS NULL OR v.expiresAt > ",
    );
    query.push_bind(Utc::now().naive_utc()).push(")");
    if !listed.is_empty() {
        query.push(" AND v.code NOT IN (");
        let mut list = query.separated(", ");
        for code in listed {
            list.push_bind(*code);
        }
        list.push_unseparated(")");
    }
    if let Some(router) = router {
        query
            .push(" AND v.routerId = ")
            .push_bind(router.to_owned());
    }
    query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(stored_voucher)
        .collect()
}

/// For each code, when it last stopped and the newest address it had.
async fn past(
    pool: &MySqlPool,
    codes: &[String],
) -> Result<(HashMap<String, i64>, HashMap<String, String>), sqlx::Error> {
    let (mut stops, mut addresses) = (HashMap::new(), HashMap::new());
    if codes.is_empty() {
        return Ok((stops, addresses));
    }
    let mut query = QueryBuilder::new(
        "SELECT username, acctstoptime, framedipaddress FROM radacct
          WHERE acctstoptime IS NOT NULL AND username IN (",
    );
    let mut list = query.separated(", ");
    for code in codes {
        list.push_bind(code);
    }
    list.push_unseparated(") ORDER BY acctstoptime DESC");
    for row in query.build().fetch_all(pool).await? {
        let username: String = row.try_get("username")?;
        let stopped: NaiveDateTime = row.try_get("acctstoptime")?;
        stops.entry(username.clone()).or_insert(ms(stopped));
        let address: Option<String> = row.try_get("framedipaddress")?;
        if let Some(address) = address.filter(|a| !a.is_empty()) {
            addresses.entry(username).or_insert(address);
        }
    }
    Ok((stops, addresses))
}

async fn last_macs(
    pool: &MySqlPool,
    names: &[String],
) -> Result<HashMap<String, String>, sqlx::Error> {
    let mut macs = HashMap::new();
    if names.is_empty() {
        return Ok(macs);
    }
    let mut query = QueryBuilder::new(
        "SELECT username, callingstationid FROM radacct WHERE callingstationid <> '' AND username IN (",
    );
    let mut list = query.separated(", ");
    for name in names {
        list.push_bind(name);
    }
    list.push_unseparated(") ORDER BY acctstarttime DESC");
    for row in query.build().fetch_all(pool).await? {
        macs.entry(row.try_get::<String, _>("username")?)
            .or_insert(row.try_get::<String, _>("callingstationid")?);
    }
    Ok(macs)
}

struct Clock {
    /// The company's wall clock read as UTC, which is how accounting times are stored.
    wall: i64,
    utc: i64,
}

fn accounted(
    row: &sqlx::mysql::MySqlRow,
    clock: &Clock,
    routers: &HashMap<String, RouterRef>,
    customers: &HashMap<String, Customer>,
    vouchers: &HashMap<String, StoredVoucher>,
) -> Result<Option<Session>, sqlx::Error> {
    let username: String = row.try_get("username")?;
    let customer = customers.get(&username);
    let voucher = vouchers.get(&username);
    if customer.is_none() && voucher.is_none() {
        return Ok(None);
    }
    let text = |column: &str| -> Result<String, sqlx::Error> {
        Ok(row
            .try_get::<Option<String>, _>(column)?
            .unwrap_or_default())
    };
    let count = |column: &str| -> Result<i64, sqlx::Error> {
        Ok(row.try_get::<Option<i64>, _>(column)?.unwrap_or(0))
    };
    let kind = if customer.is_some() {
        "pppoe"
    } else {
        "hotspot"
    };
    let started = row.try_get::<Option<NaiveDateTime>, _>("acctstarttime")?;
    let updated = row.try_get::<Option<NaiveDateTime>, _>("acctupdatetime")?;
    let mut start_ms = started.map_or(clock.wall, ms);
    let mut start_time = started.map(|v| iso_ms(ms(v)));
    if kind == "hotspot"
        && let Some(first) = voucher.and_then(|v| v.first_login)
    {
        start_ms = ms(first);
        start_time = Some(iso_ms(start_ms));
    }
    let update_ms = updated.map_or(0, ms);
    let duration = if update_ms > start_ms {
        (update_ms - start_ms) / 1000
    } else {
        match count("acctsessiontime")? {
            0 => ((clock.wall - start_ms) / 1000).max(0),
            seconds => seconds,
        }
    };
    // Re-derived from this server's clock: the router's clock may be wrong, the difference of its two times is not.
    let derived = started.is_some() && duration > 0;
    if derived {
        start_time = Some(iso_ms(clock.utc - duration * 1000));
    }
    let nas_ip = text("nasipaddress")?;
    let router = routers.get(&nas_ip).cloned().unwrap_or_else(|| RouterRef {
        id: "unknown".to_owned(),
        name: nas_ip.clone(),
    });
    let mut session = Session {
        id: row.try_get::<i64, _>("radacctid")?.to_string(),
        session_id: Some(text("acctsessionid")?),
        kind,
        nas_ip_address: Some(nas_ip),
        framed_ip_address: Some(text("framedipaddress")?).filter(|a| !a.is_empty()),
        mac_address: text("callingstationid")?,
        called_station_id: Some(text("calledstationid")?)
            .filter(|c| !c.is_empty())
            .unwrap_or_else(|| "-".to_owned()),
        start_time,
        last_update: if derived {
            Some(iso_ms(clock.utc))
        } else {
            updated.map(|v| iso_ms(ms(v)))
        },
        duration: 0,
        duration_formatted: String::new(),
        upload_bytes: 0,
        download_bytes: 0,
        total_bytes: 0,
        upload_formatted: String::new(),
        download_formatted: String::new(),
        total_formatted: String::new(),
        router,
        user: customer.cloned(),
        voucher: (kind == "hotspot")
            .then(|| voucher.map(|v| v.voucher.clone()))
            .flatten(),
        data_source: "radius",
        username,
    };
    session.set_duration(duration);
    session.set_traffic(count("acctinputoctets")?, count("acctoutputoctets")?);
    Ok(Some(session))
}

/// A voucher the router reports online although RADIUS has no open row for it.
fn synthetic(
    code: String,
    stored: StoredVoucher,
    address: Option<String>,
    live: &DetailedSession,
    clock: &Clock,
) -> Session {
    let first = stored.first_login.map_or(clock.utc, ms);
    let router = stored.router.clone();
    let mut session = Session {
        id: format!("voucher-{}", stored.voucher.id),
        username: code,
        session_id: None,
        kind: "hotspot",
        nas_ip_address: router.as_ref().map(|(_, _, ip)| ip.clone()),
        framed_ip_address: address,
        mac_address: "-".to_owned(),
        called_station_id: "-".to_owned(),
        start_time: Some(iso_ms(first)),
        last_update: None,
        duration: 0,
        duration_formatted: String::new(),
        upload_bytes: 0,
        download_bytes: 0,
        total_bytes: 0,
        upload_formatted: String::new(),
        download_formatted: String::new(),
        total_formatted: String::new(),
        router: router.map_or_else(
            || RouterRef {
                id: "unknown".to_owned(),
                name: "Unknown".to_owned(),
            },
            |(id, name, _)| RouterRef { id, name },
        ),
        user: None,
        voucher: Some(stored.voucher),
        data_source: "radius",
    };
    session.set_duration(((clock.utc - first) / 1000).max(0));
    session.set_traffic(0, 0);
    if live.uptime_seconds > 0 {
        session.start_time = Some(iso_ms(clock.utc - live.uptime_seconds * 1000));
    }
    session
}

/// What the router says about a hotspot row that came from the database.
fn overlay_hotspot(session: &mut Session, live: &DetailedSession, clock: &Clock) {
    if live.address.is_some() {
        session.framed_ip_address = live.address.clone();
    }
    if let Some(mac) = &live.mac {
        session.mac_address = mac.clone();
    }
    if live.id.is_some() {
        session.session_id = live.id.clone();
    }
    if live.uptime_seconds > 0 {
        session.start_time = Some(iso_ms(clock.utc - live.uptime_seconds * 1000));
    }
    session.last_update = Some(iso_ms(clock.utc));
    session.set_duration(live.uptime_seconds);
    session.set_traffic(live.received, live.sent);
    session.data_source = "mikrotik";
}

/// A session only the router knows about.
fn from_router(
    live: &DetailedSession,
    router_name: &str,
    customer: Option<&Customer>,
    voucher: Option<&StoredVoucher>,
    clock: &Clock,
) -> Session {
    let kind = match live.kind {
        Kind::Ppp => "pppoe",
        Kind::Hotspot => "hotspot",
    };
    let suffix = live
        .id
        .as_deref()
        .or(live.mac.as_deref())
        .or(live.address.as_deref())
        .unwrap_or_default();
    let mut session = Session {
        id: format!("mt-{}-{}-{suffix}", live.router, live.username),
        username: live.username.clone(),
        session_id: Some(live.id.clone().unwrap_or_default()),
        kind,
        nas_ip_address: Some(String::new()),
        framed_ip_address: live.address.clone(),
        mac_address: live.mac.clone().unwrap_or_else(|| "-".to_owned()),
        called_station_id: "-".to_owned(),
        start_time: Some(iso_ms(clock.utc - live.uptime_seconds.max(0) * 1000)),
        last_update: Some(iso_ms(clock.utc)),
        duration: 0,
        duration_formatted: String::new(),
        upload_bytes: 0,
        download_bytes: 0,
        total_bytes: 0,
        upload_formatted: String::new(),
        download_formatted: String::new(),
        total_formatted: String::new(),
        router: RouterRef {
            id: live.router.clone(),
            name: router_name.to_owned(),
        },
        user: customer.filter(|_| kind == "pppoe").cloned(),
        voucher: voucher
            .filter(|_| kind == "hotspot")
            .map(|v| v.voucher.clone()),
        data_source: "mikrotik",
    };
    session.set_duration(live.uptime_seconds);
    session.set_traffic(live.received, live.sent);
    session
}

fn matches(session: &Session, needle: &str) -> bool {
    let has = |text: &str| text.to_lowercase().contains(needle);
    has(&session.username)
        || session.framed_ip_address.as_deref().is_some_and(has)
        || has(&session.mac_address)
        || session.user.as_ref().is_some_and(|u| {
            has(&u.name) || u.customer_id.as_deref().is_some_and(has) || has(&u.phone)
        })
}

async fn load(pool: &MySqlPool, state: &AppState, params: &Params) -> Result<Value, sqlx::Error> {
    let given = |name: &str| params.get(name).filter(|v| !v.is_empty());
    let kind = given("type");
    let only = given("routerId");
    let search = given("search");

    if let Err(error) = sqlx::query(CLOSE_STALE).execute(pool).await {
        tracing::error!(%error, "stale sessions not closed");
    }

    let nas = routers(pool, only).await?;
    let mut by_ip = HashMap::new();
    let mut addresses = Vec::new();
    for router in &nas {
        let entry = RouterRef {
            id: router.id.clone(),
            name: router.name.clone(),
        };
        by_ip.insert(router.nas_ip.clone(), entry.clone());
        addresses.push(router.nas_ip.clone());
        if let Some(ip) = &router.ip
            && !ip.is_empty()
            && *ip != router.nas_ip
        {
            by_ip.insert(ip.clone(), entry);
            addresses.push(ip.clone());
        }
    }

    let mut query = QueryBuilder::new(
        "SELECT CAST(radacctid AS SIGNED) AS radacctid, acctsessionid, username, nasipaddress, framedipaddress,
                callingstationid, calledstationid, acctstarttime, acctupdatetime,
                CAST(acctsessiontime AS SIGNED) AS acctsessiontime,
                CAST(acctinputoctets AS SIGNED) AS acctinputoctets,
                CAST(acctoutputoctets AS SIGNED) AS acctoutputoctets
           FROM radacct WHERE acctstoptime IS NULL",
    );
    // As the legacy route does: a router that matches nothing does not narrow the list.
    if only.is_some() && !addresses.is_empty() {
        query.push(" AND nasipaddress IN (");
        let mut list = query.separated(", ");
        for address in &addresses {
            list.push_bind(address);
        }
        list.push_unseparated(")");
    }
    if let Some(search) = search {
        let pattern = like(search);
        query
            .push(" AND (username LIKE ")
            .push_bind(pattern.clone());
        query
            .push(" OR framedipaddress LIKE ")
            .push_bind(pattern.clone());
        query
            .push(" OR callingstationid LIKE ")
            .push_bind(pattern)
            .push(")");
    }
    query.push(" ORDER BY acctstarttime DESC");
    let open = query.build().fetch_all(pool).await?;

    let mut names = Vec::new();
    let mut seen = HashSet::new();
    for row in &open {
        let name: String = row.try_get("username")?;
        if seen.insert(name.clone()) {
            names.push(name);
        }
    }
    let (known, codes) = (
        customers(pool, &names).await?,
        vouchers(pool, &names).await?,
    );

    let utc = Utc::now().timestamp_millis();
    let zone = CompanyClock::load(pool, state.fallback_timezone).await?;
    let clock = Clock {
        wall: utc + zone.offset().num_milliseconds(),
        utc,
    };

    let listed: HashSet<&str> = names
        .iter()
        .map(String::as_str)
        .filter(|name| codes.contains_key(*name))
        .collect();
    let mut orphaned = orphans(pool, &listed, only).await?;
    let orphan_codes: Vec<String> = orphaned.iter().map(|(code, _)| code.clone()).collect();
    let (stops, last_addresses) = past(pool, &orphan_codes).await?;
    orphaned.retain(
        |(code, stored)| match (stops.get(code), stored.first_login) {
            (Some(stopped), Some(first)) => *stopped < ms(first),
            _ => true,
        },
    );

    let endpoints = online::endpoints(pool, nas.iter().map(|r| r.id.clone())).await?;
    let mut ordered = Vec::new();
    for router in &nas {
        ordered.extend(endpoints.iter().filter(|(id, _)| *id == router.id).cloned());
    }
    let ppp = kind.is_none_or(|k| k == "pppoe");
    let hotspot = kind.is_none_or(|k| k == "hotspot");
    let live = if ppp || hotspot {
        mikrotik::detailed_sessions(ordered, ppp, hotspot).await
    } else {
        Vec::new()
    };
    let mut live_by_name: HashMap<&str, &DetailedSession> = HashMap::new();
    for one in &live {
        live_by_name.entry(&one.username).or_insert(one);
    }

    let mut sessions = Vec::new();
    for row in &open {
        if let Some(session) = accounted(row, &clock, &by_ip, &known, &codes)? {
            sessions.push(session);
        }
    }
    // A voucher without an accounting row is shown only while a router has it online.
    for (code, stored) in orphaned {
        if let Some(one) = live_by_name.get(code.as_str()) {
            let address = last_addresses.get(&code).cloned();
            sessions.push(synthetic(code, stored, address, one, &clock));
        }
    }

    let missing: Vec<String> = sessions
        .iter()
        .filter(|s| s.kind == "hotspot" && !s.has_mac())
        .map(|s| s.username.clone())
        .collect();
    let macs = last_macs(pool, &missing).await?;
    for session in &mut sessions {
        if session.kind == "hotspot"
            && !session.has_mac()
            && let Some(mac) = macs.get(&session.username)
        {
            session.mac_address = mac.clone();
        }
        let Some(one) = live_by_name.get(session.username.as_str()) else {
            continue;
        };
        if session.kind == "hotspot" {
            overlay_hotspot(session, one, &clock);
            continue;
        }
        session.set_traffic(one.received, one.sent);
        if session.framed_ip_address.is_none() {
            session.framed_ip_address = one.address.clone();
        }
        if !session.has_mac()
            && let Some(mac) = &one.mac
        {
            session.mac_address = mac.clone();
        }
    }

    let existing: HashSet<String> = sessions.iter().map(|s| s.username.clone()).collect();
    let mut live_names: Vec<String> = live_by_name.keys().map(|n| (*n).to_owned()).collect();
    live_names.sort_unstable();
    let (live_customers, live_vouchers) = (
        customers(pool, &live_names).await?,
        vouchers(pool, &live_names).await?,
    );
    for one in live.iter().filter(|one| !existing.contains(&one.username)) {
        let router = nas.iter().find(|r| r.id == one.router);
        let customer = live_customers.get(&one.username);
        let voucher = live_vouchers.get(&one.username);
        // A router that signs people in itself also shows those the database does not know.
        if customer.is_none() && voucher.is_none() && !router.is_some_and(|r| r.local_auth) {
            continue;
        }
        let name = router.map_or("", |r| r.name.as_str());
        sessions.push(from_router(one, name, customer, voucher, &clock));
    }

    if let Some(kind) = kind {
        sessions.retain(|s| s.kind == kind);
    }
    if let Some(search) = search {
        let needle = search.to_lowercase();
        sessions.retain(|s| matches(s, &needle));
    }
    answer(pool, params, &sessions).await
}

async fn answer(
    pool: &MySqlPool,
    params: &Params,
    sessions: &[Session],
) -> Result<Value, sqlx::Error> {
    let total = i64::try_from(sessions.len()).unwrap_or(i64::MAX);
    let count = |kind: &str| sessions.iter().filter(|s| s.kind == kind).count();
    let upload: i64 = sessions.iter().map(|s| s.upload_bytes).sum();
    let download: i64 = sessions.iter().map(|s| s.download_bytes).sum();

    let page = parse_int(params.get("page").filter(|v| !v.is_empty()).unwrap_or("1"));
    let limit =
        parse_int(params.get("limit").filter(|v| !v.is_empty()).unwrap_or("0")).filter(|l| *l > 0);
    let shown = match (limit, page) {
        (Some(limit), Some(page)) => {
            let from = page.saturating_sub(1).saturating_mul(limit);
            slice(sessions, from, from.saturating_add(limit))
        }
        (Some(_), None) => Vec::new(),
        (None, _) => sessions.to_vec(),
    };

    let all = sqlx::query(
        "SELECT COUNT(*) AS sessions,
                CAST(COALESCE(SUM(acctinputoctets), 0) AS SIGNED)
                  + CAST(COALESCE(SUM(acctoutputoctets), 0) AS SIGNED) AS bytes,
                CAST(COALESCE(SUM(acctsessiontime), 0) AS SIGNED) AS seconds
           FROM radacct",
    )
    .fetch_one(pool)
    .await?;
    let (all_bytes, seconds): (i64, i64) = (all.try_get("bytes")?, all.try_get("seconds")?);

    Ok(json!({
        "sessions": shown,
        "stats": {
            "total": total,
            "pppoe": count("pppoe"),
            "hotspot": count("hotspot"),
            "totalUpload": upload,
            "totalDownload": download,
            "totalBandwidth": upload + download,
            "totalUploadFormatted": bytes_text(upload),
            "totalDownloadFormatted": bytes_text(download),
            "totalBandwidthFormatted": bytes_text(upload + download),
        },
        "allTimeStats": {
            "totalSessions": all.try_get::<i64, _>("sessions")?,
            "totalBandwidth": all_bytes,
            "totalBandwidthFormatted": bytes_text(all_bytes),
            "totalDuration": seconds,
            "totalDurationFormatted": duration_text(seconds),
        },
        "pagination": {
            "page": page,
            "limit": limit.unwrap_or(total),
            "total": total,
            "totalPages": limit.map_or(1, |l| (total.saturating_add(l - 1) / l).max(1)),
        },
        "mode": "radius",
    }))
}

/// `GET /api/sessions`
pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["sessions.view"]).await?;
    let params = Params::parse(raw.as_deref());
    load(&state.pool, &state, &params)
        .await
        .map(Json)
        .map_err(failed(FAILED))
}

#[cfg(test)]
mod tests {
    use super::{bytes_text, duration_text, slice};

    #[test]
    fn texts_like_javascript() {
        assert_eq!(bytes_text(0), "0 B");
        assert_eq!(bytes_text(512), "512.00 B");
        assert_eq!(bytes_text(1152), "1.13 KB");
        assert_eq!(bytes_text(5 * 1024 * 1024 * 1024), "5.00 GB");
        assert_eq!(duration_text(0), "0s");
        assert_eq!(duration_text(90_061), "1d 1h 1m");
        assert_eq!(duration_text(3600), "1h 0m 0s");
    }

    #[test]
    fn slices_like_javascript() {
        let all = [1, 2, 3, 4];
        assert_eq!(slice(&all, 2, 4), [3, 4]);
        assert_eq!(slice(&all, -2, 0), Vec::<i32>::new());
        assert_eq!(slice(&all, 6, 8), Vec::<i32>::new());
    }
}

//! Hotspot vouchers (`services/hotspot.service.ts` and the routes under `/api/hotspot/voucher`): the list, making,
//! importing, editing and deleting them, and putting them in RADIUS again.
//!
//! Router changes are made only with `RUST_ROUTER_ACCESS_ENABLED=true`. Unlike the legacy code a deleted voucher
//! also loses its own RADIUS group, and a random code that another voucher already has never touches that voucher.

use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

use axum::{
    Json,
    body::Bytes,
    extract::{Multipart, Path, RawQuery, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{NaiveDateTime, SecondsFormat, Utc};
use salfanet_auth::Admin;
use salfanet_domain::{
    audit::{self, Entry},
    online,
    period::CompanyClock,
};
use salfanet_integrations::mikrotik::{Endpoint, hotspot};
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row, Transaction, mysql::MySqlRow};

use crate::{
    AppState,
    admin::{require, require_admin},
    body::Body,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    collector_users::thousands,
    error::ApiError,
    invoice_generate::random,
    pppoe_update::{exists, given, shown},
    push,
    query::{Paging, Params},
    whatsapp::send_message,
};

const INTERNAL: &str = "Internal server error";
const FAILED: ApiError = ApiError::Failed(INTERNAL);
/// Rows per statement.
const CHUNK: usize = 500;

fn failed(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "voucher request failed");
    FAILED
}

fn refused(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Rejected(status, message.into())
}

fn bad(message: &str) -> ApiError {
    refused(StatusCode::BAD_REQUEST, message)
}

// ── Codes ──

const UPPER: &str = "ABCDEFGHJKLMNPQRSTUVWXYZ";
const LOWER: &str = "abcdefghjklmnpqrstuvwxyz";
const DIGITS: &str = "123456789";

struct CodeType {
    key: &'static str,
    label: &'static str,
    parts: &'static [&'static str],
}

const CODE_TYPES: [CodeType; 8] = [
    CodeType {
        key: "alpha-upper",
        label: "ABCDEFGHJKLMN",
        parts: &[UPPER],
    },
    CodeType {
        key: "alpha-lower",
        label: "abcdefghjklmnp",
        parts: &[LOWER],
    },
    CodeType {
        key: "alpha-mixed",
        label: "AbCdEfGhJKLMN",
        parts: &[UPPER, LOWER],
    },
    CodeType {
        key: "alpha-camel",
        label: "aBcDeFgHjKmn",
        parts: &[UPPER, LOWER],
    },
    CodeType {
        key: "numeric",
        label: "123456789563343",
        parts: &[DIGITS],
    },
    CodeType {
        key: "alphanumeric-lower",
        label: "123456abcdefgkh",
        parts: &[LOWER, DIGITS],
    },
    CodeType {
        key: "alphanumeric-upper",
        label: "456789ABCDEFGHJ",
        parts: &[UPPER, DIGITS],
    },
    CodeType {
        key: "alphanumeric-mixed",
        label: "56789aBcDefgiJKlm",
        parts: &[UPPER, LOWER, DIGITS],
    },
];

/// The characters of a code type; an unknown one counts as the first.
fn alphabet(kind: &str) -> Vec<char> {
    let kind = CODE_TYPES
        .iter()
        .find(|t| t.key == kind)
        .unwrap_or(&CODE_TYPES[0]);
    kind.parts.iter().flat_map(|p| p.chars()).collect()
}

pub(crate) fn draw(alphabet: &[char], length: usize) -> Result<String, sqlx::Error> {
    let limit = 256 - 256 % alphabet.len();
    let mut out = String::with_capacity(length);
    while out.len() < length {
        for byte in random::<32>()? {
            // Bytes past the last whole round would favour the first characters.
            if usize::from(byte) < limit && out.len() < length {
                out.push(alphabet[usize::from(byte) % alphabet.len()]);
            }
        }
    }
    Ok(out)
}

// ── The list ──

#[derive(Clone, Copy, PartialEq)]
enum Facet {
    Profile,
    Batch,
    Router,
    Agent,
    Status,
}

struct Filter {
    equal: Vec<(Facet, &'static str, String)>,
    search: Option<String>,
}

impl Filter {
    fn read(params: &Params) -> Self {
        let mut equal = Vec::new();
        for (facet, name, column) in [
            (Facet::Profile, "profileId", "v.profileId"),
            (Facet::Batch, "batchCode", "v.batchCode"),
            (Facet::Router, "routerId", "v.routerId"),
            (Facet::Agent, "agentId", "v.agentId"),
            (Facet::Status, "status", "v.status"),
        ] {
            let value = params.non_empty(name).filter(|v| v != "all");
            if let Some(value) = value
                && (facet != Facet::Status
                    || ["WAITING", "ACTIVE", "EXPIRED"].contains(&value.as_str()))
            {
                equal.push((facet, column, value));
            }
        }
        let search = params.get("search").map(str::trim);
        Self {
            equal,
            search: search.filter(|s| !s.is_empty()).map(str::to_owned),
        }
    }

    /// `WHERE ...` without the filter on `except`.
    fn push(&self, query: &mut QueryBuilder<MySql>, except: Option<Facet>) {
        query.push(" WHERE 1 = 1");
        for (facet, column, value) in &self.equal {
            if Some(*facet) != except {
                query
                    .push(" AND ")
                    .push(*column)
                    .push(" = ")
                    .push_bind(value.clone());
            }
        }
        if let Some(search) = &self.search {
            query
                .push(" AND v.code LIKE ")
                .push_bind(format!("%{search}%"));
        }
    }

    /// The values of a column among the vouchers the other filters leave.
    async fn options(
        &self,
        pool: &MySqlPool,
        facet: Facet,
        column: &str,
        order: &str,
    ) -> Result<Vec<String>, sqlx::Error> {
        let mut query = QueryBuilder::new("SELECT DISTINCT v.");
        query.push(column).push(" FROM hotspot_vouchers v");
        self.push(&mut query, Some(facet));
        query
            .push(" AND v.")
            .push(column)
            .push(" <> '' ORDER BY v.")
            .push(column)
            .push(order);
        query.build_query_scalar().fetch_all(pool).await
    }
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.view"]).await?;
    let params = Params::parse(raw.as_deref());
    let paging = Paging::parse(&params, 100).ok_or(FAILED)?;
    let filter = Filter::read(&params);
    read_list(&state, &paging, &filter)
        .await
        .map(Json)
        .map_err(failed)
}

async fn read_list(
    state: &AppState,
    paging: &Paging,
    filter: &Filter,
) -> Result<Value, sqlx::Error> {
    let pool = &state.pool;
    let mut query = QueryBuilder::new(
        "SELECT COUNT(*) AS total,
            COUNT(CASE WHEN v.status = 'WAITING' THEN 1 END) AS waiting,
            COUNT(CASE WHEN v.status = 'ACTIVE' THEN 1 END) AS active,
            COUNT(CASE WHEN v.status = 'EXPIRED' THEN 1 END) AS expired,
            CAST(COALESCE(SUM(p.sellingPrice), 0) AS SIGNED) AS value
           FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId",
    );
    filter.push(&mut query, Some(Facet::Status));
    let stats = query.build().fetch_one(pool).await?;
    let mut query = QueryBuilder::new("SELECT COUNT(*) FROM hotspot_vouchers v");
    filter.push(&mut query, None);
    let total: i64 = query.build_query_scalar().fetch_one(pool).await?;

    let mut query = QueryBuilder::new(
        "SELECT v.id, v.code, v.password, v.profileId, v.routerId, v.agentId, v.voucherType, v.codeType,
            CAST(v.status AS CHAR) AS status, v.createdAt, v.updatedAt, v.batchCode, v.expiresAt, v.firstLoginAt,
            v.lastUsedBy, v.orderId, p.name AS plan, p.sellingPrice, p.validityValue,
            CAST(p.validityUnit AS CHAR) AS validityUnit, p.usageQuota, p.usageDuration,
            CAST(p.usageDurationUnit AS CHAR) AS usageDurationUnit, r.name AS router, r.shortname,
            a.name AS agent, a.phone
           FROM hotspot_vouchers v
           LEFT JOIN hotspot_profiles p ON p.id = v.profileId
           LEFT JOIN nas r ON r.id = v.routerId
           LEFT JOIN agents a ON a.id = v.agentId",
    );
    filter.push(&mut query, None);
    query
        .push(
            " ORDER BY CASE v.status WHEN 'ACTIVE' THEN 0 WHEN 'EXPIRED' THEN 1 WHEN 'WAITING' THEN 2 ELSE 9 END,
              v.createdAt DESC LIMIT ",
        )
        .push_bind(paging.limit)
        .push(" OFFSET ")
        .push_bind(paging.offset);
    let rows = query.build().fetch_all(pool).await?;
    let clock = CompanyClock::new(state.fallback_timezone);
    let vouchers = rows
        .iter()
        .map(|row| voucher(row, &clock))
        .collect::<Result<Vec<_>, _>>()?;

    let batches = filter
        .options(pool, Facet::Batch, "batchCode", " DESC")
        .await?;
    let profiles = filter
        .options(pool, Facet::Profile, "profileId", "")
        .await?;
    let routers = filter.options(pool, Facet::Router, "routerId", "").await?;
    let agents = filter.options(pool, Facet::Agent, "agentId", "").await?;
    let count = |name: &str| stats.try_get::<i64, _>(name);
    let pages = u64::try_from(total)
        .unwrap_or_default()
        .checked_div(paging.limit)
        .map(|_| {
            u64::try_from(total)
                .unwrap_or_default()
                .div_ceil(paging.limit)
        });
    Ok(json!({
        "vouchers": vouchers,
        "batches": batches,
        "filterOptions": { "profileIds": profiles, "routerIds": routers, "agentIds": agents },
        "codeTypes": CODE_TYPES.iter().map(|t| json!({ "value": t.key, "label": t.label })).collect::<Vec<_>>(),
        "total": total,
        "totalPages": pages,
        "currentPage": paging.page,
        "pageSize": paging.limit,
        "stats": {
            "total": count("total")?, "waiting": count("waiting")?, "active": count("active")?,
            "expired": count("expired")?, "totalValue": count("value")?,
        },
    }))
}

/// One row of the list. The times are the company's wall clock without a zone, which is what the clients expect.
/// The legacy answer repeats the joined columns under names such as `profile.name`; no client reads those.
fn voucher(row: &MySqlRow, clock: &CompanyClock) -> Result<Value, sqlx::Error> {
    let time = |name: &str| {
        when(row, name).map(|at| {
            clock
                .local(at.and_utc())
                .format("%Y-%m-%dT%H:%M:%S%.3f")
                .to_string()
        })
    };
    let related = |id: &str, name: &str, other: (&str, &str)| match text(row, id) {
        Some(id) if text(row, name).is_some() => {
            let mut map = Map::new();
            map.insert("id".to_owned(), json!(id));
            map.insert("name".to_owned(), json!(text(row, name)));
            map.insert(other.0.to_owned(), json!(text(row, other.1)));
            Value::Object(map)
        }
        _ => Value::Null,
    };
    let quota: Option<i64> = row.try_get("usageQuota")?;
    Ok(json!({
        "id": text(row, "id"), "code": text(row, "code"), "password": text(row, "password"),
        "profileId": text(row, "profileId"), "routerId": text(row, "routerId"), "agentId": text(row, "agentId"),
        "voucherType": text(row, "voucherType"), "codeType": text(row, "codeType"), "status": text(row, "status"),
        "createdAt": time("createdAt"), "updatedAt": time("updatedAt"), "batchCode": text(row, "batchCode"),
        "expiresAt": time("expiresAt"), "firstLoginAt": time("firstLoginAt"),
        "lastUsedBy": text(row, "lastUsedBy"), "orderId": text(row, "orderId"),
        "profile": {
            "name": text(row, "plan"), "sellingPrice": row.try_get::<Option<i32>, _>("sellingPrice")?,
            "validityValue": row.try_get::<Option<i32>, _>("validityValue")?,
            "validityUnit": text(row, "validityUnit"), "usageQuota": quota.filter(|q| *q != 0),
            "usageDuration": row.try_get::<Option<i32>, _>("usageDuration")?,
            "usageDurationUnit": text(row, "usageDurationUnit"),
        },
        "router": related("routerId", "router", ("shortname", "shortname")),
        "agent": related("agentId", "agent", ("phone", "phone")),
    }))
}

// ── RADIUS ──

/// The part of a voucher's own RADIUS group that comes from the profile's name.
fn plain(name: &str) -> String {
    name.to_lowercase()
        .chars()
        .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        .collect()
}

fn group_of(profile: &str, code: &str) -> String {
    format!("hotspot-{}-{code}", plain(profile))
}

pub(crate) fn seconds(value: i32, unit: &str) -> i64 {
    let value = i64::from(value);
    match unit {
        "MINUTES" => value * 60,
        "HOURS" => value * 3600,
        "DAYS" => value * 86_400,
        "MONTHS" => value * 30 * 86_400,
        _ => 0,
    }
}

async fn insert_rows(
    tx: &mut Transaction<'_, MySql>,
    into: &str,
    rows: &[Vec<String>],
) -> Result<(), sqlx::Error> {
    for rows in rows.chunks(CHUNK) {
        let mut query = QueryBuilder::<MySql>::new(into);
        query.push_values(rows, |mut row, values| {
            for value in values {
                row.push_bind(value.clone());
            }
        });
        query.build().execute(&mut **tx).await?;
    }
    Ok(())
}

/// What RADIUS needs of a voucher.
struct Login<'a> {
    code: &'a str,
    password: &'a str,
}

struct Terms {
    profile: String,
    /// The profile on the router, by RADIUS attribute.
    mikrotik: String,
    speed: String,
    seconds: i64,
}

async fn write_radius(
    tx: &mut Transaction<'_, MySql>,
    logins: &[Login<'_>],
    terms: &Terms,
) -> Result<(), sqlx::Error> {
    let row = |values: &[&str]| values.iter().map(|v| (*v).to_owned()).collect::<Vec<_>>();
    let mut checks = Vec::with_capacity(logins.len());
    let mut groups = Vec::with_capacity(logins.len());
    let mut replies = Vec::with_capacity(logins.len() * 3);
    let time = terms.seconds.to_string();
    for login in logins {
        let group = group_of(&terms.profile, login.code);
        checks.push(row(&[
            login.code,
            "Cleartext-Password",
            ":=",
            login.password,
        ]));
        groups.push(row(&[login.code, &group, "1"]));
        replies.push(row(&[&group, "Mikrotik-Group", ":=", &terms.mikrotik]));
        replies.push(row(&[&group, "Mikrotik-Rate-Limit", ":=", &terms.speed]));
        replies.push(row(&[&group, "Session-Timeout", ":=", &time]));
    }
    insert_rows(
        tx,
        "INSERT INTO radcheck (username, attribute, op, value) ",
        &checks,
    )
    .await?;
    insert_rows(
        tx,
        "INSERT INTO radusergroup (username, groupname, priority) ",
        &groups,
    )
    .await?;
    insert_rows(
        tx,
        "INSERT INTO radgroupreply (groupname, attribute, op, value) ",
        &replies,
    )
    .await
}

/// `syncVoucherToRadius`. A voucher in use keeps the time it has left.
async fn sync_radius(pool: &MySqlPool, id: &str) -> Result<(), sqlx::Error> {
    let row = sqlx::query(
        "SELECT v.code, v.password, CAST(v.status AS CHAR) AS status, v.expiresAt, p.name, p.groupProfile, p.speed,
                p.validityValue, CAST(p.validityUnit AS CHAR) AS validityUnit
           FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId WHERE v.id = ?",
    )
    .bind(id)
    .fetch_one(pool)
    .await?;
    let code: String = row.try_get("code")?;
    let password = text(&row, "password")
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| code.clone());
    let terms = Terms {
        seconds: match when(&row, "expiresAt") {
            Some(end) if text(&row, "status").as_deref() == Some("ACTIVE") => {
                (end - now_ms()).num_seconds().max(1)
            }
            _ => seconds(
                row.try_get("validityValue")?,
                &row.try_get::<String, _>("validityUnit")?,
            ),
        },
        ..Terms::of(&row)?
    };
    let group = group_of(&terms.profile, &code);
    let mut tx = pool.begin().await?;
    for (sql, extra) in [
        (
            "DELETE FROM radcheck WHERE username = ? AND attribute = ? AND nas_identifier IS NULL",
            "Cleartext-Password",
        ),
        (
            "DELETE FROM radusergroup WHERE username = ? AND groupname = ? AND nas_identifier IS NULL",
            group.as_str(),
        ),
    ] {
        sqlx::query(sql)
            .bind(&code)
            .bind(extra)
            .execute(&mut *tx)
            .await?;
    }
    sqlx::query("DELETE FROM radgroupreply WHERE groupname = ?")
        .bind(&group)
        .execute(&mut *tx)
        .await?;
    let login = Login {
        code: &code,
        password: &password,
    };
    write_radius(&mut tx, &[login], &terms).await?;
    tx.commit().await
}

impl Terms {
    /// From a row with the profile's `name`, `groupProfile` and `speed`.
    fn of(row: &MySqlRow) -> Result<Self, sqlx::Error> {
        Ok(Self {
            profile: row.try_get("name")?,
            mikrotik: text(row, "groupProfile")
                .filter(|g| !g.is_empty())
                .unwrap_or_else(|| "SALFANET".to_owned()),
            speed: row.try_get("speed")?,
            seconds: 0,
        })
    }
}

async fn delete_in(
    pool: &MySqlPool,
    sql: &'static str,
    values: &[String],
) -> Result<(), sqlx::Error> {
    for values in values.chunks(CHUNK) {
        let mut query = QueryBuilder::<MySql>::new(sql);
        push_list(&mut query, values);
        query.build().execute(pool).await?;
    }
    Ok(())
}

fn push_list(query: &mut QueryBuilder<MySql>, values: &[String]) {
    query.push(" (");
    let mut list = query.separated(", ");
    for value in values {
        list.push_bind(value.clone());
    }
    query.push(")");
}

/// A voucher that is being deleted.
struct Gone {
    code: String,
    profile: String,
    agent: Option<String>,
    router: Option<String>,
}

fn gone(row: &MySqlRow) -> Gone {
    let filled = |name: &str| text(row, name).filter(|v| !v.is_empty());
    Gone {
        code: text(row, "code").unwrap_or_default(),
        profile: text(row, "profile").unwrap_or_default(),
        agent: filled("agentId"),
        router: filled("routerId"),
    }
}

const GONE: &str = "SELECT v.code, v.agentId, v.routerId, p.name AS profile
    FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId WHERE ";

async fn forget_radius(pool: &MySqlPool, vouchers: &[Gone]) -> Result<(), sqlx::Error> {
    let codes: Vec<String> = vouchers.iter().map(|v| v.code.clone()).collect();
    let groups: Vec<String> = vouchers
        .iter()
        .map(|v| group_of(&v.profile, &v.code))
        .collect();
    delete_in(
        pool,
        "DELETE FROM radgroupreply WHERE groupname IN",
        &groups,
    )
    .await?;
    delete_in(pool, "DELETE FROM radcheck WHERE username IN", &codes).await?;
    delete_in(pool, "DELETE FROM radusergroup WHERE username IN", &codes).await
}

// ── Routers ──

/// Every active router that can be asked, by id.
async fn routers(pool: &MySqlPool) -> Result<HashMap<String, Endpoint>, sqlx::Error> {
    let ids: Vec<String> = sqlx::query_scalar("SELECT id FROM nas WHERE isActive = 1")
        .fetch_all(pool)
        .await?;
    Ok(online::endpoints(pool, ids).await?.into_iter().collect())
}

#[derive(Default)]
struct Reached {
    total: usize,
    failed: usize,
}

/// Puts new vouchers in RADIUS and, where router access is on, on the routers. Trouble with either is logged.
pub(crate) async fn publish(state: &AppState, ids: Vec<String>) {
    for id in &ids {
        if let Err(error) = sync_radius(&state.pool, id).await {
            tracing::error!(%error, "voucher not put in RADIUS");
        }
    }
    if state.router_access && !ids.is_empty() {
        let pool = state.pool.clone();
        on_routers(async move { to_routers(&pool, &ids).await }).await;
    }
}

/// Puts vouchers on their router, or on every router when they have none.
async fn to_routers(pool: &MySqlPool, ids: &[String]) -> Result<Reached, sqlx::Error> {
    let routers = routers(pool).await?;
    let mut work: HashMap<&str, Vec<hotspot::Voucher>> = HashMap::new();
    let mut reached = Reached::default();
    for ids in ids.chunks(CHUNK) {
        let mut query = QueryBuilder::new(
            "SELECT v.code, v.password, v.routerId, p.name AS profile, a.name AS agent, a.phone
               FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId
               LEFT JOIN agents a ON a.id = v.agentId WHERE v.id IN",
        );
        push_list(&mut query, ids);
        for row in query.build().fetch_all(pool).await? {
            let code = text(&row, "code").unwrap_or_default();
            let make = || hotspot::Voucher {
                password: text(&row, "password")
                    .filter(|p| !p.is_empty())
                    .unwrap_or_else(|| code.clone()),
                profile: text(&row, "profile").unwrap_or_default(),
                comment: match (text(&row, "phone"), text(&row, "agent")) {
                    (Some(phone), Some(agent)) => format!("salfanet:{phone}-{agent}"),
                    _ => "salfanet:admin".to_owned(),
                },
                code: code.clone(),
            };
            match text(&row, "routerId").filter(|r| !r.is_empty()) {
                Some(router) => {
                    reached.total += 1;
                    match routers.get_key_value(&router) {
                        Some((id, _)) => work.entry(id).or_default().push(make()),
                        None => reached.failed += 1,
                    }
                }
                None => {
                    for id in routers.keys() {
                        reached.total += 1;
                        work.entry(id).or_default().push(make());
                    }
                }
            }
        }
    }
    for (id, vouchers) in work {
        let Some(endpoint) = routers.get(id) else {
            continue;
        };
        reached.failed += match hotspot::put_vouchers(endpoint, &vouchers).await {
            Ok(refusals) => {
                if let Some((code, reason)) = refusals.iter().next() {
                    tracing::warn!(
                        router = id,
                        count = refusals.len(),
                        code,
                        reason,
                        "router refused vouchers"
                    );
                }
                refusals.len()
            }
            Err(error) => {
                tracing::warn!(%error, router = id, "vouchers not put on the router");
                vouchers.len()
            }
        };
    }
    Ok(reached)
}

async fn forget_routers(pool: &MySqlPool, vouchers: &[Gone]) -> Result<(), sqlx::Error> {
    let routers = routers(pool).await?;
    for (id, endpoint) in &routers {
        let codes: HashSet<&str> = vouchers
            .iter()
            .filter(|v| v.router.as_ref().is_none_or(|router| router == id))
            .map(|v| v.code.as_str())
            .collect();
        if codes.is_empty() {
            continue;
        }
        match hotspot::remove_vouchers(endpoint, &codes).await {
            Ok(refusals) if refusals.is_empty() => {}
            Ok(refusals) => {
                tracing::warn!(router = id, count = refusals.len(), "router kept vouchers");
            }
            Err(error) => tracing::warn!(%error, router = id, "vouchers left on the router"),
        }
    }
    Ok(())
}

/// Runs router work on its own task, so that a client that hangs up does not stop it halfway.
async fn on_routers<T: Default + Send + 'static>(
    work: impl Future<Output = Result<T, sqlx::Error>> + Send + 'static,
) -> T {
    match tokio::spawn(work).await {
        Ok(Ok(done)) => done,
        Ok(Err(error)) => {
            tracing::error!(%error, "routers of the vouchers not read");
            T::default()
        }
        Err(error) => {
            tracing::error!(%error, "router work stopped");
            T::default()
        }
    }
}

// ── Making ──

async fn log(
    pool: &MySqlPool,
    admin: &Admin,
    module: &str,
    action: &str,
    description: String,
    metadata: Option<Value>,
) {
    audit::record_for(
        pool,
        Some(&admin.id),
        Entry {
            username: Some(admin.username.as_str())
                .filter(|n| !n.is_empty())
                .unwrap_or("Admin"),
            role: Some(&admin.role),
            action,
            description,
            module,
            ip_address: None,
            metadata,
        },
    )
    .await;
}

/// JavaScript's number of a field, `default` when it is not sent.
fn number(body: &Body, name: &str, default: f64) -> Result<f64, ApiError> {
    match body.get(name) {
        None => Ok(default),
        Some(Value::Null) => Ok(0.0),
        Some(Value::Number(n)) => n.as_f64().ok_or(FAILED),
        Some(Value::String(s)) => s.trim().parse().map_err(|_| FAILED),
        Some(_) => Err(FAILED),
    }
}

/// Text that has a default when it is not sent.
fn or_default<'a>(body: &'a Body, name: &str, default: &'a str) -> Result<&'a str, ApiError> {
    match body.get(name) {
        None => Ok(default),
        Some(value) => value.as_str().ok_or(FAILED),
    }
}

/// The router and agent a voucher is meant for must exist.
async fn check_owner(
    pool: &MySqlPool,
    router: Option<&str>,
    agent: Option<&str>,
) -> Result<(), ApiError> {
    if let Some(router) = router
        && !exists(pool, "SELECT 1 FROM nas WHERE id = ?", router)
            .await
            .map_err(failed)?
    {
        return Err(refused(StatusCode::NOT_FOUND, "Router not found not found"));
    }
    if let Some(agent) = agent
        && !exists(pool, "SELECT 1 FROM agents WHERE id = ?", agent)
            .await
            .map_err(failed)?
    {
        return Err(refused(StatusCode::NOT_FOUND, "Agent not found not found"));
    }
    Ok(())
}

async fn terms(pool: &MySqlPool, profile: &str) -> Result<Terms, ApiError> {
    let row = sqlx::query(
        "SELECT name, groupProfile, speed, validityValue, CAST(validityUnit AS CHAR) AS validityUnit
           FROM hotspot_profiles WHERE id = ?",
    )
    .bind(profile)
    .fetch_optional(pool)
    .await
    .map_err(failed)?
    .ok_or_else(|| refused(StatusCode::NOT_FOUND, "Profile not found not found"))?;
    let read = || {
        Ok(Terms {
            seconds: seconds(
                row.try_get("validityValue")?,
                &row.try_get::<String, _>("validityUnit")?,
            ),
            ..Terms::of(&row)?
        })
    };
    read().map_err(failed)
}

struct Batch<'a> {
    code: &'a str,
    profile: &'a str,
    router: Option<&'a str>,
    agent: Option<&'a str>,
    kind: &'a str,
    code_type: &'a str,
}

struct Fresh {
    id: String,
    code: String,
    password: Option<String>,
}

/// Saves the vouchers whose code is still free, and returns those.
async fn insert(
    pool: &MySqlPool,
    batch: &Batch<'_>,
    vouchers: Vec<Fresh>,
) -> Result<Vec<Fresh>, sqlx::Error> {
    let mut kept = Vec::with_capacity(vouchers.len());
    let mut vouchers = vouchers.into_iter().peekable();
    let now = now_ms();
    while vouchers.peek().is_some() {
        let mut part: Vec<Fresh> = vouchers.by_ref().take(CHUNK).collect();
        let codes: Vec<String> = part.iter().map(|v| v.code.clone()).collect();
        let mut query = QueryBuilder::new("SELECT code FROM hotspot_vouchers WHERE code IN");
        push_list(&mut query, &codes);
        let taken: Vec<String> = query.build_query_scalar().fetch_all(pool).await?;
        // Codes are compared without regard to case, as the column is.
        let taken: HashSet<String> = taken.iter().map(|c| c.to_lowercase()).collect();
        part.retain(|v| !taken.contains(&v.code.to_lowercase()));
        if part.is_empty() {
            continue;
        }
        let mut query = QueryBuilder::new(
            "INSERT IGNORE INTO hotspot_vouchers (id, code, password, profileId, routerId, agentId, voucherType,
                codeType, batchCode, status, createdAt, updatedAt) ",
        );
        query.push_values(&part, |mut row, voucher| {
            row.push_bind(voucher.id.clone())
                .push_bind(voucher.code.clone())
                .push_bind(voucher.password.clone())
                .push_bind(batch.profile.to_owned())
                .push_bind(batch.router.map(str::to_owned))
                .push_bind(batch.agent.map(str::to_owned))
                .push_bind(batch.kind.to_owned())
                .push_bind(batch.code_type.to_owned())
                .push_bind(batch.code.to_owned())
                .push_bind("WAITING")
                .push_bind(now)
                .push_bind(now);
        });
        let done = query.build().execute(pool).await?;
        if usize::try_from(done.rows_affected()).ok() != Some(part.len()) {
            // A code was taken in between, or two differ only by case: keep what was really saved.
            let ids: Vec<String> = part.iter().map(|v| v.id.clone()).collect();
            let mut query = QueryBuilder::new("SELECT id FROM hotspot_vouchers WHERE id IN");
            push_list(&mut query, &ids);
            let saved: HashSet<String> = query
                .build_query_scalar()
                .fetch_all(pool)
                .await?
                .into_iter()
                .collect();
            part.retain(|v| saved.contains(&v.id));
        }
        kept.append(&mut part);
    }
    Ok(kept)
}

pub async fn generate(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["vouchers.generate"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    if !body.has("quantity") || !body.has("profileId") {
        return Err(bad("Quantity and Profile are required"));
    }
    let quantity = number(&body, "quantity", 0.0)?;
    if quantity > 25_000.0 {
        return Err(bad("Maximum 25,000 vouchers per request"));
    }
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let quantity = quantity.max(0.0).ceil() as usize;
    let profile = given(&body, "profileId")?.ok_or(FAILED)?;
    let router = given(&body, "routerId")?;
    let agent = given(&body, "agentId")?;
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
    let length = number(&body, "codeLength", 6.0)?.clamp(0.0, 64.0).ceil() as usize;
    let prefix = or_default(&body, "prefix", "")?;
    let kind = or_default(&body, "voucherType", "same")?;
    let code_type = or_default(&body, "codeType", "alpha-upper")?;
    let pool = &state.pool;
    let terms = terms(pool, profile).await?;
    check_owner(pool, router, agent).await?;

    let batch_code = match given(&body, "batchCode")? {
        Some(code) => code.to_owned(),
        None => CompanyClock::new(state.fallback_timezone)
            .local(Utc::now())
            .format("BATCH-%Y%m%d-%H%M")
            .to_string(),
    };
    let letters = alphabet(code_type);
    // The length includes the prefix.
    let tail = length.saturating_sub(prefix.chars().count()).max(1);
    let mut codes = HashSet::with_capacity(quantity);
    let mut vouchers = Vec::with_capacity(quantity);
    let mut tries = 0;
    while vouchers.len() < quantity {
        let code = format!("{prefix}{}", draw(&letters, tail).map_err(failed)?);
        if !codes.insert(code.clone()) {
            tries += 1;
            if tries > 100 {
                tracing::warn!("too few codes of this length left");
                return Err(FAILED);
            }
            continue;
        }
        tries = 0;
        vouchers.push(Fresh {
            id: uuid::Uuid::new_v4().to_string(),
            password: if kind == "different" {
                Some(draw(&letters, length).map_err(failed)?)
            } else {
                None
            },
            code,
        });
    }
    let batch = Batch {
        code: &batch_code,
        profile,
        router,
        agent,
        kind,
        code_type,
    };
    let vouchers = insert(pool, &batch, vouchers).await.map_err(failed)?;
    let count = vouchers.len();
    let synced = match batch_radius(pool, &vouchers, &terms).await {
        Ok(()) => count,
        Err(error) => {
            tracing::error!(%error, "vouchers not put in RADIUS");
            0
        }
    };
    if state.router_access && count > 0 {
        let pool = pool.clone();
        let ids: Vec<String> = vouchers.into_iter().map(|v| v.id).collect();
        tokio::spawn(async move {
            if let Err(error) = to_routers(&pool, &ids).await {
                tracing::error!(%error, "vouchers not put on the routers");
            }
        });
    }
    log(
        pool,
        &admin,
        "hotspot",
        "GENERATE_VOUCHERS",
        format!("Generated {count} vouchers in batch {batch_code}"),
        Some(json!({ "batchCode": batch_code, "profileId": profile, "quantity": count })),
    )
    .await;
    if let Some(agent) = agent
        && count > 0
    {
        let message = format!(
            "Admin menambahkan {count} voucher {} ke akun Anda (batch: {batch_code}).",
            terms.profile
        );
        push::agent(
            &state,
            agent,
            "voucher_generated",
            "Voucher Ditambahkan Admin",
            &message,
        )
        .await;
    }
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "success": true, "count": count, "batchCode": batch_code, "syncCount": synced,
            "message": format!("{count} vouchers generated and synced to RADIUS"),
        })),
    ))
}

async fn batch_radius(
    pool: &MySqlPool,
    vouchers: &[Fresh],
    terms: &Terms,
) -> Result<(), sqlx::Error> {
    let logins: Vec<Login<'_>> = vouchers
        .iter()
        .map(|v| Login {
            code: &v.code,
            password: v.password.as_deref().unwrap_or(&v.code),
        })
        .collect();
    let mut tx = pool.begin().await?;
    write_radius(&mut tx, &logins, terms).await?;
    tx.commit().await
}

fn valid_name(name: &str) -> bool {
    (3..=64).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._@-".contains(&b))
}

/// One hotspot user with a name and password of the admin's choice.
pub async fn manual(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["vouchers.generate"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    if !body.has("username") || !body.has("profileId") {
        return Err(bad("Username dan profil wajib diisi"));
    }
    let username = given(&body, "username")?.unwrap_or_default().trim();
    let password = given(&body, "password")?.unwrap_or_default().trim();
    if !valid_name(username) {
        return Err(bad(
            "Username 3-64 karakter: huruf, angka, titik, garis bawah, @ atau tanda minus",
        ));
    }
    if !password.is_empty()
        && (!(3..=64).contains(&password.encode_utf16().count())
            || password.contains(char::is_whitespace))
    {
        return Err(bad("Password 3-64 karakter tanpa spasi"));
    }
    let profile = given(&body, "profileId")?.ok_or(FAILED)?;
    let (router, agent) = (given(&body, "routerId")?, given(&body, "agentId")?);
    let pool = &state.pool;
    let plan = terms(pool, profile).await?.profile;
    check_owner(pool, router, agent).await?;
    for sql in [
        "SELECT 1 FROM hotspot_vouchers WHERE code = ?",
        "SELECT 1 FROM radcheck WHERE username = ? LIMIT 1",
        "SELECT 1 FROM pppoe_users WHERE username = ?",
    ] {
        if exists(pool, sql, username).await.map_err(failed)? {
            return Err(bad(&format!("Username \"{username}\" sudah dipakai")));
        }
    }
    let separate = !password.is_empty() && password != username;
    let id = uuid::Uuid::new_v4().to_string();
    let batch = Batch {
        code: &Utc::now().format("MANUAL-%Y%m%d").to_string(),
        profile,
        router,
        agent,
        kind: if separate { "different" } else { "same" },
        code_type: "manual",
    };
    let voucher = Fresh {
        id: id.clone(),
        code: username.to_owned(),
        password: separate.then(|| password.to_owned()),
    };
    if insert(pool, &batch, vec![voucher])
        .await
        .map_err(failed)?
        .is_empty()
    {
        return Err(FAILED);
    }
    let radius = match sync_radius(pool, &id).await {
        Ok(()) => true,
        Err(error) => {
            tracing::error!(%error, "hotspot user not put in RADIUS");
            false
        }
    };
    let reached = if state.router_access {
        let (pool, ids) = (pool.clone(), vec![id.clone()]);
        on_routers(async move { to_routers(&pool, &ids).await }).await
    } else {
        Reached::default()
    };
    // `null`: there was no router to put it on.
    let on_router = (reached.total > 0).then_some(reached.failed == 0);
    log(
        pool,
        &admin,
        "hotspot",
        "CREATE_MANUAL_HOTSPOT_USER",
        format!("Menambah user hotspot manual {username} ({plan})"),
        Some(json!({ "voucherId": id, "profileId": profile, "routerId": router })),
    )
    .await;
    let mut warnings = Vec::new();
    if !radius {
        warnings.push("RADIUS gagal disinkron");
    }
    if on_router == Some(false) {
        warnings.push("MikroTik gagal disinkron");
    }
    let message = if warnings.is_empty() {
        "User hotspot ditambahkan".to_owned()
    } else {
        format!(
            "User dibuat, tetapi {}. Coba Sinkron ulang.",
            warnings.join(" dan ")
        )
    };
    Ok((
        StatusCode::CREATED,
        Json(json!({
            "success": true, "id": id, "username": username, "radiusSynced": radius, "routerSynced": on_router,
            "message": message,
        })),
    ))
}

// ── Import and export ──

/// The values of a CSV line the way the legacy pattern `(".*?"|[^",]+)(?=\s*,|\s*$)` finds them: an empty field is
/// not a value at all.
fn csv_values(line: &str) -> Vec<String> {
    let chars: Vec<char> = line.chars().collect();
    let ends = |mut at: usize| {
        while chars.get(at).is_some_and(|c| c.is_whitespace()) {
            at += 1;
        }
        chars.get(at).is_none_or(|c| *c == ',')
    };
    let mut values = Vec::new();
    let mut at = 0;
    while at < chars.len() {
        let quoted = (chars[at] == '"')
            .then(|| (at + 1..chars.len()).find(|j| chars[*j] == '"' && ends(j + 1)))
            .flatten()
            .map(|j| j + 1);
        let bare = || {
            let stop = (at..chars.len())
                .find(|j| matches!(chars[*j], '"' | ','))
                .unwrap_or(chars.len());
            (at + 1..=stop).rev().find(|end| ends(*end))
        };
        let Some(end) = quoted.or_else(bare) else {
            at += 1;
            continue;
        };
        let value: String = chars[at..end].iter().collect();
        let value = value.strip_prefix('"').unwrap_or(&value);
        let value = value.strip_suffix('"').unwrap_or(value);
        values.push(value.trim().to_owned());
        at = end;
    }
    values
}

const IMPORT_FAILED: ApiError = ApiError::Failed("Failed to import vouchers");

pub async fn import(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    form: Result<Multipart, axum::extract::multipart::MultipartRejection>,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.generate"]).await?;
    let mut form = form.map_err(|_| IMPORT_FAILED)?;
    let (mut file, mut profile, mut batch) = (None, None, None);
    while let Some(field) = form.next_field().await.map_err(|_| IMPORT_FAILED)? {
        let slot = match field.name() {
            Some("file") => &mut file,
            Some("profileId") => &mut profile,
            Some("batchCode") => &mut batch,
            _ => continue,
        };
        let bytes = field.bytes().await.map_err(|_| IMPORT_FAILED)?;
        if slot.is_none() {
            *slot = Some(String::from_utf8_lossy(&bytes).into_owned());
        }
    }
    let (Some(file), Some(profile)) = (file, profile.filter(|p| !p.is_empty())) else {
        return Err(bad("File and profile are required"));
    };
    let pool = &state.pool;
    let failed = |error: sqlx::Error| {
        tracing::error!(%error, "vouchers not imported");
        IMPORT_FAILED
    };
    if !exists(
        pool,
        "SELECT 1 FROM hotspot_profiles WHERE id = ?",
        &profile,
    )
    .await
    .map_err(failed)?
    {
        return Err(refused(StatusCode::NOT_FOUND, "Profile not found"));
    }
    let file = file.strip_prefix('\u{feff}').unwrap_or(&file);
    let lines: Vec<&str> = file
        .split('\n')
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    let [first, rows @ ..] = lines.as_slice() else {
        return Err(bad("CSV file is empty or invalid"));
    };
    if rows.is_empty() {
        return Err(bad("CSV file is empty or invalid"));
    }
    let Some(column) = first
        .split(',')
        .collect::<Vec<_>>()
        .iter()
        .rposition(|name| name.trim().to_lowercase() == "code")
    else {
        return Err(bad("Missing required column: code"));
    };
    let batch = batch
        .filter(|b| !b.is_empty())
        .unwrap_or_else(|| format!("IMPORT-{}", Utc::now().timestamp_millis()));
    let mut errors = Vec::new();
    let mut ids = Vec::new();
    for (index, line) in rows.iter().enumerate() {
        let mut refuse = |code: &str, error: &str| {
            errors.push(json!({ "line": index + 2, "code": code, "error": error }));
        };
        let code = csv_values(line).into_iter().nth(column).unwrap_or_default();
        if code.is_empty() {
            refuse("unknown", "Missing voucher code");
            continue;
        }
        let id = uuid::Uuid::new_v4().to_string();
        match import_one(pool, &id, &code, &batch, &profile).await {
            Ok(true) => ids.push(id),
            Ok(false) => refuse(&code, "Voucher code already exists"),
            Err(error) => {
                tracing::error!(%error, "voucher not imported");
                refuse(&code, "Voucher tidak dapat disimpan");
            }
        }
    }
    let success = ids.len();
    if state.router_access && success > 0 {
        let pool = pool.clone();
        on_routers(async move { to_routers(&pool, &ids).await }).await;
    }
    Ok(Json(json!({
        "success": true, "batchCode": batch,
        "results": { "success": success, "failed": errors.len(), "errors": errors },
    })))
}

/// `false` when the code is taken. Trouble with RADIUS does not undo the import.
async fn import_one(
    pool: &MySqlPool,
    id: &str,
    code: &str,
    batch: &str,
    profile: &str,
) -> Result<bool, sqlx::Error> {
    if exists(pool, "SELECT 1 FROM hotspot_vouchers WHERE code = ?", code).await? {
        return Ok(false);
    }
    let now = now_ms();
    sqlx::query(
        "INSERT INTO hotspot_vouchers (id, code, batchCode, profileId, status, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, 'WAITING', ?, ?)",
    )
    .bind(id)
    .bind(code)
    .bind(batch)
    .bind(profile)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    if let Err(error) = sync_radius(pool, id).await {
        tracing::error!(%error, "imported voucher not put in RADIUS");
    }
    Ok(true)
}

/// `?type=template` and `?type=export`: CSV files.
pub async fn csv(
    State(state): State<Arc<AppState>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    const FAILED: &str = "Failed to process request";
    require(&state, &headers, &["vouchers.view"]).await?;
    let file = |kind: &'static str, name: String, body: String| {
        (
            [
                (header::CONTENT_TYPE, kind.to_owned()),
                (
                    header::CONTENT_DISPOSITION,
                    format!("attachment; filename=\"{name}\""),
                ),
            ],
            body,
        )
            .into_response()
    };
    match Params::parse(raw.as_deref()).get("type") {
        Some("template") => Ok(file(
            "text/csv",
            "hotspot-voucher-template.csv".to_owned(),
            "code\nHOTSPOT123\nHOTSPOT456\nHOTSPOT789".to_owned(),
        )),
        Some("export") => {
            let rows = sqlx::query(
                "SELECT v.code, v.batchCode, p.name AS profile, CAST(v.status AS CHAR) AS status, v.firstLoginAt,
                        v.expiresAt, v.lastUsedBy, v.createdAt
                   FROM hotspot_vouchers v LEFT JOIN hotspot_profiles p ON p.id = v.profileId
                  ORDER BY v.createdAt DESC",
            )
            .fetch_all(&state.pool)
            .await
            .map_err(|error| ApiError::Query {
                error,
                message: FAILED,
            })?;
            let mut out = String::from(
                "code,batchCode,profileName,status,firstLoginAt,expiresAt,lastUsedBy,createdAt\n",
            );
            let iso = |at: Option<NaiveDateTime>| {
                at.map(|at| at.and_utc().to_rfc3339_opts(SecondsFormat::Millis, true))
                    .unwrap_or_default()
            };
            for row in &rows {
                let plain = |name: &str| text(row, name).unwrap_or_default();
                let fields = [
                    plain("code"),
                    plain("batchCode"),
                    plain("profile"),
                    plain("status"),
                    iso(when(row, "firstLoginAt")),
                    iso(when(row, "expiresAt")),
                    plain("lastUsedBy"),
                    iso(when(row, "createdAt")),
                ];
                out.push_str(&fields.map(|f| format!("\"{f}\"")).join(","));
                out.push('\n');
            }
            Ok(file(
                "text/csv; charset=utf-8",
                format!(
                    "hotspot-vouchers-export-{}.csv",
                    Utc::now().format("%Y-%m-%d")
                ),
                out,
            ))
        }
        _ => Err(bad("Invalid type parameter")),
    }
}

// ── Editing ──

fn ids_of(value: Option<&Value>) -> Option<&Vec<Value>> {
    value
        .and_then(Value::as_array)
        .filter(|ids| !ids.is_empty())
}

fn texts(ids: &[Value], error: &'static str) -> Result<Vec<String>, ApiError> {
    ids.iter()
        .map(|id| id.as_str().map(str::to_owned))
        .collect::<Option<_>>()
        .ok_or(ApiError::Failed(error))
}

/// Gives vouchers another profile, router or agent.
pub async fn patch(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["hotspot.manage"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    let ids = ids_of(body.get("ids")).ok_or_else(|| bad("ids is required"))?;
    let agent = given(&body, "agentId")?;
    let mut set: Vec<(&str, Option<&str>)> = Vec::new();
    if let Some(profile) = given(&body, "profileId")? {
        set.push(("profileId", Some(profile)));
    }
    if let Some(router) = given(&body, "routerId")? {
        set.push(("routerId", Some(router)));
    } else if body.has("clearRouter") {
        set.push(("routerId", None));
    }
    if agent.is_some() {
        set.push(("agentId", agent));
    } else if body.has("clearAgent") {
        set.push(("agentId", None));
    }
    if set.is_empty() {
        return Err(bad("No fields to update"));
    }
    let ids = texts(ids, INTERNAL)?;
    let pool = &state.pool;
    let mut updated = 0;
    let mut tx = pool.begin().await.map_err(failed)?;
    for ids in ids.chunks(CHUNK) {
        let mut query = QueryBuilder::<MySql>::new("UPDATE hotspot_vouchers SET updatedAt = ");
        query.push_bind(now_ms());
        for (column, value) in &set {
            query
                .push(", ")
                .push(*column)
                .push(" = ")
                .push_bind(value.map(str::to_owned));
        }
        query.push(" WHERE id IN");
        push_list(&mut query, ids);
        updated += query
            .build()
            .execute(&mut *tx)
            .await
            .map_err(failed)?
            .rows_affected();
    }
    tx.commit().await.map_err(failed)?;
    let names: Vec<&str> = set.iter().map(|(column, _)| *column).collect();
    log(
        pool,
        &admin,
        "voucher",
        "UPDATE",
        format!("Updated {updated} voucher(s): {}", names.join(", ")),
        None,
    )
    .await;
    if let Some(agent) = agent
        && updated > 0
    {
        let mut query = QueryBuilder::new(
            "SELECT p.name FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId WHERE v.id IN",
        );
        push_list(&mut query, &ids[..ids.len().min(CHUNK)]);
        query.push(" LIMIT 1");
        let profile: Option<String> = query
            .build_query_scalar()
            .fetch_optional(pool)
            .await
            .map_err(failed)?;
        let message = format!(
            "Admin menambahkan {updated} voucher {} ke akun Anda.",
            profile.as_deref().unwrap_or("Voucher")
        );
        push::agent(
            &state,
            agent,
            "voucher_generated",
            "Voucher Ditambahkan Admin",
            &message,
        )
        .await;
    }
    Ok(Json(json!({ "updated": updated })))
}

/// Puts every voucher that can still be used in RADIUS and on the routers again.
pub async fn resync(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["hotspot.manage"]).await?;
    let pool = &state.pool;
    let vouchers: Vec<(String, String)> = sqlx::query_as(
        "SELECT id, code FROM hotspot_vouchers WHERE status IN ('WAITING', 'ACTIVE') ORDER BY id",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::error!(%error, "vouchers not read");
        ApiError::Unsuccessful("Database query failed")
    })?;
    let total = vouchers.len();
    let access = state.router_access;
    let pool = pool.clone();
    // On its own task: it can outlast the client's patience.
    let errors = tokio::spawn(async move {
        let mut errors = Vec::new();
        let mut ids = Vec::with_capacity(vouchers.len());
        for (id, code) in vouchers {
            match sync_radius(&pool, &id).await {
                Ok(()) => ids.push(id),
                Err(error) => {
                    tracing::error!(%error, "voucher not put in RADIUS");
                    errors.push(json!({ "code": code, "error": "Database query failed" }));
                }
            }
        }
        if access && let Err(error) = to_routers(&pool, &ids).await {
            tracing::error!(%error, "vouchers not put on the routers");
        }
        errors
    })
    .await
    .map_err(|_| ApiError::Unsuccessful(INTERNAL))?;
    Ok(Json(json!({
        "success": true, "total": total, "synced": total - errors.len(), "failed": errors.len(), "errors": errors,
    })))
}

// ── Deleting ──

/// Deletes what `find` selects, from the vouchers, RADIUS and the routers, and tells the agents. The number deleted.
async fn delete(
    state: &AppState,
    find: impl Fn(&mut QueryBuilder<MySql>),
    message: impl Fn(usize, &Gone) -> String,
) -> Result<usize, sqlx::Error> {
    let pool = &state.pool;
    let mut query = QueryBuilder::new(GONE);
    find(&mut query);
    let vouchers: Vec<Gone> = query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(gone)
        .collect();
    if vouchers.is_empty() {
        return Ok(0);
    }
    let mut query = QueryBuilder::new("DELETE v FROM hotspot_vouchers v WHERE ");
    find(&mut query);
    query.build().execute(pool).await?;
    if let Err(error) = forget_radius(pool, &vouchers).await {
        tracing::error!(%error, "deleted vouchers left in RADIUS");
    }
    let mut agents: Vec<(&str, usize, &Gone)> = Vec::new();
    for voucher in &vouchers {
        let Some(agent) = voucher.agent.as_deref() else {
            continue;
        };
        match agents.iter_mut().find(|(id, ..)| *id == agent) {
            Some((_, count, _)) => *count += 1,
            None => agents.push((agent, 1, voucher)),
        }
    }
    for (agent, count, first) in agents {
        push::agent(
            state,
            agent,
            "voucher_deleted",
            "Voucher Dihapus",
            &message(count, first),
        )
        .await;
    }
    let count = vouchers.len();
    if state.router_access {
        let pool = pool.clone();
        on_routers(async move { forget_routers(&pool, &vouchers).await }).await;
    }
    Ok(count)
}

/// One voucher. `None` when there is none with this id.
async fn delete_one(state: &AppState, id: &str) -> Result<Option<()>, sqlx::Error> {
    let count = delete(
        state,
        |query| {
            query.push("v.id = ").push_bind(id.to_owned());
        },
        |_, voucher| {
            format!(
                "Admin telah menghapus voucher {} ({}).",
                voucher.code, voucher.profile
            )
        },
    )
    .await?;
    Ok((count > 0).then_some(()))
}

/// `DELETE /api/hotspot/voucher?id=` or `?batchCode=`
pub async fn remove(
    State(state): State<Arc<AppState>>,
    RawQuery(raw): RawQuery,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.delete"]).await?;
    let params = Params::parse(raw.as_deref());
    let count = if let Some(batch) = params.non_empty("batchCode") {
        delete(
            &state,
            |query| {
                query.push("v.batchCode = ").push_bind(batch.clone());
            },
            |count, voucher| {
                format!(
                    "Admin telah menghapus {count} voucher {} dari batch {batch}.",
                    voucher.profile
                )
            },
        )
        .await
        .map_err(failed)?
    } else if let Some(id) = params.non_empty("id") {
        delete_one(&state, &id)
            .await
            .map_err(failed)?
            .ok_or_else(|| refused(StatusCode::NOT_FOUND, "Voucher not found not found"))?;
        1
    } else {
        return Err(bad("Voucher ID or Batch Code required"));
    };
    Ok(Json(
        json!({ "message": format!("{count} voucher(s) deleted"), "count": count }),
    ))
}

/// `DELETE /api/hotspot/voucher/{id}`
pub async fn remove_one(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.delete"]).await?;
    delete_one(&state, &id)
        .await
        .map_err(failed)?
        .ok_or_else(|| refused(StatusCode::NOT_FOUND, "Voucher not found"))?;
    Ok(Json(json!({ "message": "Voucher deleted successfully" })))
}

const DELETE_FAILED: &str = "Failed to delete vouchers";

async fn delete_ids(state: &AppState, ids: &[Value]) -> Result<usize, ApiError> {
    let ids = texts(ids, DELETE_FAILED)?;
    delete(
        state,
        |query| {
            query.push("v.id IN");
            push_list(query, &ids);
        },
        |count, voucher| {
            format!(
                "Admin telah menghapus {count} voucher {} dari akun Anda.",
                voucher.profile
            )
        },
    )
    .await
    .map_err(|error| ApiError::Query {
        error,
        message: DELETE_FAILED,
    })
}

/// `POST /api/hotspot/voucher/delete-multiple`: `{ voucherIds }`
pub async fn delete_multiple(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.delete"]).await?;
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(DELETE_FAILED))?;
    let ids = ids_of(body.get("voucherIds")).ok_or_else(|| bad("Voucher IDs array is required"))?;
    let count = delete_ids(&state, ids).await?;
    Ok(Json(json!({
        "success": true, "deleted": count, "message": format!("{count} voucher(s) deleted successfully"),
    })))
}

/// `POST /api/hotspot/voucher/bulk-delete`: `{ ids }`
pub async fn bulk_delete(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.delete"]).await?;
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(DELETE_FAILED))?;
    let ids = ids_of(body.get("ids")).ok_or_else(|| bad("Voucher IDs are required"))?;
    let count = delete_ids(&state, ids).await?;
    Ok(Json(json!({ "success": true, "count": count })))
}

/// `POST /api/hotspot/voucher/delete-expired`. The routers removed these by themselves, and agents are not told.
pub async fn delete_expired(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    const MESSAGE: &str = "Failed to delete expired vouchers";
    require(&state, &headers, &["vouchers.delete"]).await?;
    let pool = &state.pool;
    let run = async {
        let vouchers: Vec<Gone> =
            sqlx::query(sqlx::AssertSqlSafe(format!("{GONE} v.status = 'EXPIRED'")))
                .fetch_all(pool)
                .await?
                .iter()
                .map(gone)
                .collect();
        let codes: Vec<String> = vouchers.iter().map(|v| v.code.clone()).collect();
        // Only the ones just read: another may expire meanwhile, and would stay in RADIUS.
        delete_in(
            pool,
            "DELETE FROM hotspot_vouchers WHERE status = 'EXPIRED' AND code IN",
            &codes,
        )
        .await?;
        if let Err(error) = forget_radius(pool, &vouchers).await {
            tracing::error!(%error, "expired vouchers left in RADIUS");
        }
        Ok(vouchers.len())
    };
    let count = run.await.map_err(|error| ApiError::Query {
        error,
        message: MESSAGE,
    })?;
    Ok(Json(json!({ "success": true, "count": count })))
}

// ── WhatsApp ──

/// `POST /api/hotspot/voucher/send-whatsapp`: `{ phone, vouchers }`
pub async fn send_whatsapp(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["whatsapp.send"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    let vouchers = ids_of(body.get("vouchers")).ok_or_else(|| bad("No vouchers selected"))?;
    let Some(phone) = given(&body, "phone")? else {
        return Err(bad("Phone number is required"));
    };
    let company: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT name, phone FROM companies LIMIT 1")
            .fetch_optional(&state.pool)
            .await
            .map_err(failed)?;
    let (name, office) = company.unwrap_or_default();
    let message = card(
        vouchers,
        name.as_deref()
            .filter(|n| !n.is_empty())
            .unwrap_or("SALFANET"),
        office.as_deref().unwrap_or_default(),
    )
    .ok_or(FAILED)?;
    if state.whatsapp.is_none() {
        return Err(refused(
            StatusCode::SERVICE_UNAVAILABLE,
            "Pengiriman WhatsApp belum diaktifkan di backend ini. Hubungi admin.",
        ));
    }
    let phone = phone.to_owned();
    let task = state.clone();
    // On its own task, so that a client that hangs up does not stop a message halfway.
    tokio::spawn(async move {
        let client = task.whatsapp.as_ref().ok_or_else(String::new)?;
        send_message(&task.pool, client, &phone, &message).await
    })
    .await
    .map_err(|_| FAILED)?
    .map_err(|_| FAILED)?;
    Ok(Json(
        json!({ "success": true, "message": "WhatsApp sent successfully" }),
    ))
}

/// The message with the vouchers. `None` where the legacy code fails: a voucher without a price.
fn card(vouchers: &[Value], company: &str, office: &str) -> Option<String> {
    const LINE: &str = "━━━━━━━━━━━━━━━━━━";
    let mut out = format!(
        "🎟️ *Voucher Hotspot Internet*\n\nHalo! Berikut adalah voucher internet Anda:\n\n{LINE}\n\n"
    );
    for (index, voucher) in vouchers.iter().enumerate() {
        let field = |name: &str| {
            voucher
                .get(name)
                .map_or_else(|| "undefined".to_owned(), shown)
        };
        let price = match voucher.get("price")? {
            Value::Number(n) => n.as_i64().map_or_else(|| n.to_string(), thousands),
            Value::String(s) => s.clone(),
            _ => return None,
        };
        out.push_str(&format!(
            "*Voucher {}*\n🔑 Code: *{}*\n📦 Paket: {}\n💰 Harga: Rp {price}\n⏳ Masa Aktif: {}\n\n",
            index + 1,
            field("code"),
            field("profileName"),
            field("validity")
        ));
    }
    out.push_str(&format!(
        "{LINE}\n\n📌 *Cara Menggunakan:*\n1. Hubungkan ke WiFi hotspot kami\n2. Buka browser, akan muncul halaman login\n3. Masukkan kode voucher\n4. Klik Login dan nikmati internet!\n\n⚠️ *Penting:*\n• Voucher akan aktif setelah login pertama\n• Simpan kode voucher dengan baik\n• Masa aktif dihitung sejak login pertama\n\n📞 Butuh bantuan? Hubungi: {office}\n\nTerima kasih! 🙏\n{company}"
    ));
    Some(out)
}

/// `POST /api/hotspot/voucher/{id}` is the same as `send-whatsapp`, whatever the id.
pub async fn send_whatsapp_by_id(
    state: State<Arc<AppState>>,
    Path(_): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    send_whatsapp(state, headers, bytes).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csv_lines_are_read_like_the_legacy_pattern() {
        // The space after the quote is a value of its own there.
        assert_eq!(csv_values("A1,\"b, c\" , d "), ["A1", "b, c", "", "d"]);
        assert_eq!(csv_values("A1,,d"), ["A1", "d"]);
        assert_eq!(csv_values("\"X9\""), ["X9"]);
        assert!(csv_values(",").is_empty());
    }

    #[test]
    fn codes_use_only_the_letters_of_their_type() {
        let letters = alphabet("numeric");
        let code = draw(&letters, 40).unwrap_or_default();
        assert_eq!(code.len(), 40);
        assert!(code.chars().all(|c| ('1'..='9').contains(&c)));
        assert_eq!(alphabet("tak dikenal"), alphabet("alpha-upper"));
        assert_eq!(alphabet("alphanumeric-mixed").len(), 57);
    }

    #[test]
    fn a_voucher_has_its_own_radius_group() {
        assert_eq!(
            group_of("Paket 1 Hari ✓", "AB12"),
            "hotspot-paket1hari-AB12"
        );
        assert_eq!(seconds(2, "MONTHS"), 5_184_000);
    }

    #[test]
    fn hotspot_names_are_plain() {
        assert!(valid_name("budi.01@kos"));
        for name in ["ab", "dua kata", "é12"] {
            assert!(!valid_name(name), "{name}");
        }
    }

    #[test]
    fn the_message_needs_a_price() {
        let voucher =
            json!({ "code": "A1", "profileName": "Harian", "price": 5000, "validity": "1 Hari" });
        let text = card(&[voucher], "ISP", "0800").unwrap_or_default();
        assert!(text.contains("💰 Harga: Rp 5.000\n"));
        assert!(text.ends_with("Terima kasih! 🙏\nISP"));
        assert!(card(&[json!({ "code": "A1" })], "ISP", "").is_none());
    }
}

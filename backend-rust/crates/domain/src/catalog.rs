//! Areas and service plans. The legacy backend caches the first two in Redis;
//! reading the database directly is always at least as fresh.

use chrono::NaiveDateTime;
use serde::Serialize;
use sqlx::{FromRow, MySqlPool, QueryBuilder};

use crate::json;

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Area {
    id: String,
    name: String,
    description: Option<String>,
    is_active: bool,
    #[serde(serialize_with = "json::utc")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "json::utc")]
    updated_at: NaiveDateTime,
    /// The legacy response also carries Prisma's `_count` object.
    #[sqlx(skip)]
    #[serde(rename = "_count")]
    count: UserCount,
    user_count: i64,
}

#[derive(Serialize, Default)]
struct UserCount {
    users: i64,
}

pub async fn areas(pool: &MySqlPool) -> Result<Vec<Area>, sqlx::Error> {
    let mut areas: Vec<Area> = sqlx::query_as(
        "SELECT a.id, a.name, a.description, a.isActive, a.createdAt, a.updatedAt,
                (SELECT COUNT(*) FROM pppoe_users u WHERE u.areaId = a.id) AS userCount
         FROM pppoe_areas a ORDER BY a.name ASC",
    )
    .fetch_all(pool)
    .await?;
    for area in &mut areas {
        area.count.users = area.user_count;
    }
    Ok(areas)
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct PppoeProfile {
    id: String,
    name: String,
    price: i32,
    #[serde(serialize_with = "json::utc")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "json::utc")]
    updated_at: NaiveDateTime,
    description: Option<String>,
    download_speed: i32,
    upload_speed: i32,
    rate_limit: Option<String>,
    group_name: String,
    mikrotik_profile_name: Option<String>,
    ip_pool_name: Option<String>,
    ip_pool_range: Option<String>,
    local_address: Option<String>,
    radius_pool_name: Option<String>,
    last_router_id: Option<String>,
    hpp: Option<i32>,
    ppn_active: bool,
    ppn_rate: i32,
    is_active: bool,
    hidden_from_public: bool,
    #[serde(serialize_with = "json::utc_option")]
    last_sync_at: Option<NaiveDateTime>,
    synced_to_radius: bool,
    validity_unit: String,
    validity_value: i32,
    shared_user: bool,
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct PppoeProfileUsage {
    #[serde(flatten)]
    #[sqlx(flatten)]
    profile: PppoeProfile,
    user_count: i64,
}

pub(crate) const PROFILE_COLUMNS: &str = "p.id, p.name, p.price, p.createdAt, p.updatedAt,
    p.description, p.downloadSpeed, p.uploadSpeed, p.rateLimit, p.groupName,
    p.mikrotikProfileName, p.ipPoolName, p.ipPoolRange, p.localAddress, p.radiusPoolName,
    p.lastRouterId, p.hpp, p.ppnActive, p.ppnRate, p.isActive, p.hiddenFromPublic,
    p.lastSyncAt, p.syncedToRadius, p.validityUnit, p.validityValue, p.sharedUser";

pub async fn pppoe_profiles(pool: &MySqlPool) -> Result<Vec<PppoeProfileUsage>, sqlx::Error> {
    let mut query = QueryBuilder::new("SELECT ");
    query.push(PROFILE_COLUMNS).push(
        ", (SELECT COUNT(*) FROM pppoe_users u WHERE u.profileId = p.id) AS userCount
         FROM pppoe_profiles p ORDER BY p.createdAt DESC",
    );
    query.build_query_as().fetch_all(pool).await
}

/// One package, every column.
pub async fn pppoe_profile(
    pool: &MySqlPool,
    id: &str,
) -> Result<Option<PppoeProfile>, sqlx::Error> {
    let mut query = QueryBuilder::new("SELECT ");
    query
        .push(PROFILE_COLUMNS)
        .push(" FROM pppoe_profiles p WHERE p.id = ")
        .push_bind(id);
    query.build_query_as().fetch_optional(pool).await
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct HotspotProfile {
    id: String,
    name: String,
    shared_users: i32,
    #[serde(serialize_with = "json::utc")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "json::utc")]
    updated_at: NaiveDateTime,
    agent_access: bool,
    cost_price: i32,
    e_voucher_access: bool,
    group_profile: Option<String>,
    is_active: bool,
    reseller_fee: i32,
    selling_price: i32,
    speed: String,
    validity_unit: String,
    validity_value: i32,
    usage_quota: Option<i64>,
    usage_duration: Option<i32>,
    usage_duration_unit: String,
}

pub async fn hotspot_profiles(pool: &MySqlPool) -> Result<Vec<HotspotProfile>, sqlx::Error> {
    let mut profiles: Vec<HotspotProfile> = sqlx::query_as(
        "SELECT id, name, sharedUsers, createdAt, updatedAt, agentAccess, costPrice,
                eVoucherAccess, groupProfile, isActive, resellerFee, sellingPrice, speed,
                validityUnit, validityValue, usageQuota, usageDuration, usageDurationUnit
         FROM hotspot_profiles ORDER BY createdAt DESC",
    )
    .fetch_all(pool)
    .await?;
    for profile in &mut profiles {
        // Legacy `usageQuota ? Number(usageQuota) : null`: zero reads as unlimited.
        profile.usage_quota = profile.usage_quota.filter(|q| *q != 0);
    }
    Ok(profiles)
}

/// One hotspot profile, every column.
pub async fn hotspot_profile(
    pool: &MySqlPool,
    id: &str,
) -> Result<Option<HotspotProfile>, sqlx::Error> {
    let mut profile: Option<HotspotProfile> = sqlx::query_as(
        "SELECT id, name, sharedUsers, createdAt, updatedAt, agentAccess, costPrice,
                eVoucherAccess, groupProfile, isActive, resellerFee, sellingPrice, speed,
                validityUnit, validityValue, usageQuota, usageDuration, usageDurationUnit
         FROM hotspot_profiles WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    if let Some(profile) = &mut profile {
        profile.usage_quota = profile.usage_quota.filter(|q| *q != 0);
    }
    Ok(profile)
}

/// What the public registration form lists.
#[derive(Serialize, FromRow)]
pub struct PublicArea {
    id: String,
    name: String,
}

/// Active areas by name, for `GET /api/public/areas`.
pub async fn public_areas(pool: &MySqlPool) -> Result<Vec<PublicArea>, sqlx::Error> {
    sqlx::query_as("SELECT id, name FROM pppoe_areas WHERE isActive = 1 ORDER BY name ASC")
        .fetch_all(pool)
        .await
}

/// One plan on the customer app's registration screen. The field order is the
/// legacy one: Prisma's `select` order, then `ppnRate` (re-added after the
/// spread) and `displayPrice`.
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct PublicProfile {
    id: String,
    name: String,
    download_speed: i32,
    upload_speed: i32,
    price: i32,
    description: Option<String>,
    ppn_rate: i32,
    #[sqlx(skip)]
    display_price: i64,
    #[serde(skip)]
    ppn_active: bool,
}

/// What the customer pays: the price plus PPN when the plan has it. JavaScript's
/// `Math.round` rounds halves up, which `(x + 0.5).floor()` does too.
fn display_price(price: i32, ppn_rate: i32) -> i64 {
    if ppn_rate > 0 {
        let price = f64::from(price);
        (price + (price * f64::from(ppn_rate)) / 100.0 + 0.5).floor() as i64
    } else {
        i64::from(price)
    }
}

/// `GET /api/public/profiles`: active plans that are not hidden, cheapest first.
pub async fn public_profiles(pool: &MySqlPool) -> Result<Vec<PublicProfile>, sqlx::Error> {
    let mut profiles: Vec<PublicProfile> = sqlx::query_as(
        "SELECT id, name, downloadSpeed, uploadSpeed, price, description, ppnRate, ppnActive
         FROM pppoe_profiles WHERE isActive = 1 AND hiddenFromPublic = 0
         ORDER BY price ASC",
    )
    .fetch_all(pool)
    .await?;
    for profile in &mut profiles {
        // Legacy `ppnActive ? ppnRate : 0`.
        if !profile.ppn_active {
            profile.ppn_rate = 0;
        }
        profile.display_price = display_price(profile.price, profile.ppn_rate);
    }
    Ok(profiles)
}

/// A way to pay, as the customer app lists it.
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct PublicGateway {
    id: String,
    name: String,
    provider: String,
    is_active: bool,
}

/// `GET /api/public/payment-gateways`: active gateways by name, then "QRIS" last
/// when the company has it switched on with a static code.
pub async fn public_payment_gateways(pool: &MySqlPool) -> Result<Vec<PublicGateway>, sqlx::Error> {
    let mut gateways: Vec<PublicGateway> = sqlx::query_as(
        "SELECT id, name, provider, isActive FROM payment_gateways
         WHERE isActive = 1 ORDER BY name ASC",
    )
    .fetch_all(pool)
    .await?;
    // `findFirst` with no order: the same `LIMIT 1` the other company reads use.
    let qris: Option<(Option<bool>, Option<String>)> =
        sqlx::query_as("SELECT qrisEnabled, qrisStaticCode FROM companies LIMIT 1")
            .fetch_optional(pool)
            .await?;
    // JavaScript truthiness: NULL and "" are both false.
    if let Some((Some(true), Some(code))) = qris
        && !code.is_empty()
    {
        gateways.push(PublicGateway {
            id: "qris_own".into(),
            name: "QRIS (semua e-wallet & m-banking)".into(),
            provider: "qris_own".into(),
            is_active: true,
        });
    }
    Ok(gateways)
}

#[cfg(test)]
mod display_price_tests {
    use super::display_price;

    #[test]
    fn no_ppn_is_the_price() {
        assert_eq!(display_price(150_000, 0), 150_000);
    }

    #[test]
    fn ppn_is_added_and_rounded_half_up() {
        assert_eq!(display_price(100_000, 11), 111_000);
        // 1 + 0.5 = 1.5 rounds to 2, as Math.round does.
        assert_eq!(display_price(10, 5), 11);
        assert_eq!(display_price(150_000, 11), 166_500);
        assert_eq!(display_price(0, 11), 0);
    }
}

/// One plan in the e-voucher shop: the `select` of the legacy route.
#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct EvoucherProfile {
    id: String,
    name: String,
    selling_price: i32,
    speed: String,
    validity_value: i32,
    validity_unit: String,
    e_voucher_access: bool,
}

/// Active hotspot plans sold as e-vouchers, cheapest first.
pub async fn evoucher_profiles(pool: &MySqlPool) -> Result<Vec<EvoucherProfile>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, name, sellingPrice, speed, validityValue, validityUnit, eVoucherAccess
         FROM hotspot_profiles WHERE isActive = 1 AND eVoucherAccess = 1
         ORDER BY sellingPrice ASC",
    )
    .fetch_all(pool)
    .await
}

/// The marketing numbers of `GET /api/public/stats`, rounded down to tens.
pub struct PublicStats {
    pub active_users: i64,
    pub active_vouchers: i64,
}

pub async fn public_stats(pool: &MySqlPool) -> Result<PublicStats, sqlx::Error> {
    let users: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM pppoe_users WHERE status = 'active'")
        .fetch_one(pool)
        .await?;
    let vouchers: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM hotspot_vouchers WHERE status = 'ACTIVE'")
            .fetch_one(pool)
            .await?;
    Ok(PublicStats {
        active_users: users / 10 * 10,
        active_vouchers: vouchers / 10 * 10,
    })
}

//! The permission master list and the per-role templates, as the admin screens read them.

use chrono::NaiveDateTime;
use serde::Serialize;
use sqlx::{FromRow, MySqlPool};

use crate::json;

/// The roles of the `AdminRole` enum.
pub const ROLES: [&str; 7] = [
    "SUPER_ADMIN",
    "FINANCE",
    "CUSTOMER_SERVICE",
    "TECHNICIAN",
    "MARKETING",
    "VIEWER",
    "COLLECTOR",
];

/// Active permissions by category, each category by key.
pub struct Grouped(Vec<(String, Vec<Entry>)>);

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Entry {
    id: String,
    key: String,
    name: String,
    description: Option<String>,
    category: String,
    is_active: bool,
    #[serde(serialize_with = "json::utc")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "json::utc")]
    updated_at: NaiveDateTime,
}

impl Serialize for Grouped {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::SerializeMap;
        let mut map = serializer.serialize_map(Some(self.0.len()))?;
        for (category, entries) in &self.0 {
            map.serialize_entry(category, entries)?;
        }
        map.end()
    }
}

pub async fn grouped(pool: &MySqlPool) -> Result<Grouped, sqlx::Error> {
    let rows: Vec<Entry> = sqlx::query_as(
        "SELECT id, `key`, name, description, category, isActive, createdAt, updatedAt
         FROM permissions WHERE isActive = 1 ORDER BY category ASC, `key` ASC",
    )
    .fetch_all(pool)
    .await?;
    let mut groups: Vec<(String, Vec<Entry>)> = Vec::new();
    for entry in rows {
        match groups.last_mut() {
            Some((category, list)) if *category == entry.category => list.push(entry),
            _ => groups.push((entry.category.clone(), vec![entry])),
        }
    }
    Ok(Grouped(groups))
}

/// Keys of the active permissions in a role's template. The order is the one of the legacy
/// query, which is two reads: the template rows exactly as Prisma selects them (the database
/// picks the index, so the column list matters), then the permissions by id.
pub async fn role_keys(pool: &MySqlPool, role: &str) -> Result<Vec<String>, sqlx::Error> {
    let rows: Vec<(String, String, String, NaiveDateTime)> = sqlx::query_as(
        "SELECT id, role, permissionId, createdAt FROM role_permissions WHERE role = ?",
    )
    .bind(role)
    .fetch_all(pool)
    .await?;
    let ids: Vec<(String,)> = rows.into_iter().map(|(_, _, id, _)| (id,)).collect();
    if ids.is_empty() {
        return Ok(Vec::new());
    }
    let mut query =
        sqlx::QueryBuilder::new("SELECT id, `key`, isActive FROM permissions WHERE id IN (");
    let mut separated = query.separated(", ");
    for (id,) in &ids {
        separated.push_bind(id.clone());
    }
    query.push(")");
    let found: Vec<(String, String, bool)> = query.build_query_as().fetch_all(pool).await?;
    Ok(ids
        .iter()
        .filter_map(|(id,)| found.iter().find(|(pid, _, active)| pid == id && *active))
        .map(|(_, key, _)| key.clone())
        .collect())
}

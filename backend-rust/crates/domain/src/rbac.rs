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

/// Keys of the active permissions in a role's template, in the template's order.
pub async fn role_keys(pool: &MySqlPool, role: &str) -> Result<Vec<String>, sqlx::Error> {
    sqlx::query_scalar(
        "SELECT p.`key` FROM role_permissions rp JOIN permissions p ON p.id = rp.permissionId
         WHERE rp.role = ? AND p.isActive = 1 ORDER BY rp.id",
    )
    .bind(role)
    .fetch_all(pool)
    .await
}

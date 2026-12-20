//! Network incidents and backup history, as the monitoring and settings pages list them.

use chrono::NaiveDateTime;
use serde::Serialize;
use serde_json::Value;
use sqlx::{FromRow, MySqlPool};

use crate::json;

const ACTIVE: [&str; 4] = ["open", "acknowledged", "en_route", "on_site"];

#[derive(FromRow)]
#[sqlx(rename_all = "camelCase")]
struct IncidentRow {
    id: String,
    node_type: String,
    node_id: String,
    node_name: String,
    title: String,
    status: String,
    down_count: i32,
    total_count: i32,
    affected_area_ids: Option<String>,
    assignee_id: Option<String>,
    assignee_name: Option<String>,
    acknowledged_at: Option<NaiveDateTime>,
    resolved_at: Option<NaiveDateTime>,
    resolved_by: Option<String>,
    auto_resolved: bool,
    escalated_at: Option<NaiveDateTime>,
    ttr_reminded_at: Option<NaiveDateTime>,
    created_at: NaiveDateTime,
    updated_at: NaiveDateTime,
}

/// One incident, with the keys and order of Prisma's `findMany`.
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Incident {
    id: String,
    node_type: String,
    node_id: String,
    node_name: String,
    title: String,
    status: String,
    down_count: i32,
    total_count: i32,
    affected_area_ids: Value,
    assignee_id: Option<String>,
    assignee_name: Option<String>,
    #[serde(serialize_with = "json::utc_option")]
    acknowledged_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "json::utc_option")]
    resolved_at: Option<NaiveDateTime>,
    resolved_by: Option<String>,
    auto_resolved: bool,
    #[serde(serialize_with = "json::utc_option")]
    escalated_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "json::utc_option")]
    ttr_reminded_at: Option<NaiveDateTime>,
    #[serde(serialize_with = "json::utc")]
    created_at: NaiveDateTime,
    #[serde(serialize_with = "json::utc")]
    updated_at: NaiveDateTime,
}

/// Active incidents (newest 200) or resolved ones (newest 100).
pub async fn incidents(pool: &MySqlPool, resolved: bool) -> Result<Vec<Incident>, sqlx::Error> {
    let mut query = sqlx::QueryBuilder::new(
        "SELECT id, nodeType, nodeId, nodeName, title, status, downCount, totalCount,
                CAST(affectedAreaIds AS CHAR) AS affectedAreaIds, assigneeId, assigneeName,
                acknowledgedAt, resolvedAt, resolvedBy, autoResolved, escalatedAt,
                ttrRemindedAt, createdAt, updatedAt
         FROM network_incidents WHERE ",
    );
    if resolved {
        query.push("status = 'resolved' ORDER BY createdAt DESC LIMIT 100");
    } else {
        query.push("status IN (");
        let mut list = query.separated(", ");
        for status in ACTIVE {
            list.push_bind(status);
        }
        query.push(") ORDER BY createdAt DESC LIMIT 200");
    }
    let rows: Vec<IncidentRow> = query.build_query_as().fetch_all(pool).await?;
    Ok(rows
        .into_iter()
        .map(|r| Incident {
            id: r.id,
            node_type: r.node_type,
            node_id: r.node_id,
            node_name: r.node_name,
            title: r.title,
            status: r.status,
            down_count: r.down_count,
            total_count: r.total_count,
            affected_area_ids: r
                .affected_area_ids
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(Value::Null),
            assignee_id: r.assignee_id,
            assignee_name: r.assignee_name,
            acknowledged_at: r.acknowledged_at,
            resolved_at: r.resolved_at,
            resolved_by: r.resolved_by,
            auto_resolved: r.auto_resolved,
            escalated_at: r.escalated_at,
            ttr_reminded_at: r.ttr_reminded_at,
            created_at: r.created_at,
            updated_at: r.updated_at,
        })
        .collect())
}

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
pub struct Backup {
    id: String,
    filename: String,
    filepath: Option<String>,
    filesize: i64,
    #[sqlx(rename = "type")]
    #[serde(rename = "type")]
    kind: String,
    status: String,
    method: String,
    error: Option<String>,
    #[serde(serialize_with = "json::utc")]
    created_at: NaiveDateTime,
}

/// The newest 50 backups.
pub async fn backup_history(pool: &MySqlPool) -> Result<Vec<Backup>, sqlx::Error> {
    sqlx::query_as(
        "SELECT id, filename, filepath, filesize, `type`, status, method, error, createdAt
         FROM backup_history ORDER BY createdAt DESC LIMIT 50",
    )
    .fetch_all(pool)
    .await
}

//! `PATCH /api/pppoe/installers/{id}` renames, deactivates or reactivates an installer.
//! `GET`/`POST /api/pppoe/installers/import-technicians` gives customers a technician registered,
//! and who have no installer yet, the installer made from that technician.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use chrono::NaiveDateTime;
use salfanet_domain::audit::{self, Entry};
use serde_json::{Map, Value, json};
use sqlx::{MySql, MySqlPool, QueryBuilder, Row};

use crate::{
    AppState,
    admin::{actor, require, require_admin},
    body::Body,
    collector::iso,
    collector_setoran::now_ms,
    error::ApiError,
    installers::tidy,
    pppoe_create::installer_of,
};

const MAX_NAME_UNITS: usize = 100;
const SAVE_FAILED: ApiError = ApiError::Failed("Gagal menyimpan instalatur");
const IMPORT_FAILED: ApiError = ApiError::Failed("Gagal mengisi instalatur dari data PSB");
const WITHOUT: &str = "installer_id IS NULL AND registered_by_technician_id IS NOT NULL";

fn save_failed(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "installer not saved");
    SAVE_FAILED
}

fn import_failed(error: sqlx::Error) -> ApiError {
    tracing::error!(%error, "installers not imported");
    IMPORT_FAILED
}

fn refused(status: StatusCode, message: impl Into<String>) -> ApiError {
    ApiError::Rejected(status, message.into())
}

struct Stored {
    name: String,
    active: bool,
    /// The row as the legacy route answers it.
    fields: Map<String, Value>,
}

async fn stored(pool: &MySqlPool, id: &str) -> Result<Option<Stored>, sqlx::Error> {
    let row = sqlx::query(
        "SELECT id, name, isActive, technician_id, createdAt, updatedAt FROM installers WHERE id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await?;
    row.map(|row| {
        let name: String = row.try_get("name")?;
        let active: bool = row.try_get("isActive")?;
        let mut fields = Map::new();
        fields.insert("id".to_owned(), json!(row.try_get::<String, _>("id")?));
        fields.insert("name".to_owned(), json!(name));
        fields.insert("isActive".to_owned(), json!(active));
        fields.insert(
            "technicianId".to_owned(),
            json!(row.try_get::<Option<String>, _>("technician_id")?),
        );
        for column in ["createdAt", "updatedAt"] {
            fields.insert(
                column.to_owned(),
                json!(iso(row.try_get::<Option<NaiveDateTime>, _>(column)?)),
            );
        }
        Ok(Stored {
            name,
            active,
            fields,
        })
    })
    .transpose()
}

pub async fn change(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.edit"]).await?;
    let pool = &state.pool;
    let current = stored(pool, &id)
        .await
        .map_err(save_failed)?
        .ok_or_else(|| refused(StatusCode::NOT_FOUND, "Instalatur tidak ditemukan"))?;
    // A body that cannot be read counts as an empty one.
    let body = Body::parse(&bytes);
    let sent = |name: &str| body.as_ref().and_then(|b| b.get(name));

    let mut renamed = None;
    if let Some(value) = sent("name") {
        let name = value.as_str().map(tidy).unwrap_or_default();
        if name.is_empty() {
            return Err(refused(
                StatusCode::BAD_REQUEST,
                "Nama instalatur wajib diisi",
            ));
        }
        if name.encode_utf16().count() > MAX_NAME_UNITS {
            return Err(refused(
                StatusCode::BAD_REQUEST,
                "Nama instalatur maksimal 100 karakter",
            ));
        }
        if name != current.name {
            let taken: Option<String> =
                sqlx::query_scalar("SELECT id FROM installers WHERE name = ?")
                    .bind(&name)
                    .fetch_optional(pool)
                    .await
                    .map_err(save_failed)?;
            if taken.is_some() {
                return Err(refused(
                    StatusCode::CONFLICT,
                    format!("Instalatur \"{name}\" sudah ada"),
                ));
            }
            renamed = Some(name);
        }
    }
    let active = sent("isActive").and_then(Value::as_bool);
    if renamed.is_none() && active.is_none() {
        return Ok(Json(json!({ "installer": current.fields })));
    }

    let mut sql = QueryBuilder::<MySql>::new("UPDATE installers SET updatedAt = ");
    sql.push_bind(now_ms());
    if let Some(name) = &renamed {
        sql.push(", name = ").push_bind(name.clone());
    }
    if let Some(on) = active {
        sql.push(", isActive = ").push_bind(on);
    }
    sql.push(" WHERE id = ").push_bind(id.clone());
    sql.build().execute(pool).await.map_err(save_failed)?;

    let mut saved = stored(pool, &id)
        .await
        .map_err(save_failed)?
        .ok_or(SAVE_FAILED)?;
    let customers: i64 =
        sqlx::query_scalar("SELECT COUNT(*) FROM pppoe_users WHERE installer_id = ?")
            .bind(&id)
            .fetch_one(pool)
            .await
            .map_err(save_failed)?;

    let mut changes = Vec::new();
    if let Some(name) = &renamed {
        changes.push(format!("nama \"{}\" → \"{name}\"", current.name));
    }
    match active {
        Some(false) => changes.push("dinonaktifkan".to_owned()),
        Some(true) if !current.active => changes.push("diaktifkan kembali".to_owned()),
        _ => {}
    }
    let changes = if changes.is_empty() {
        "diperbarui".to_owned()
    } else {
        changes.join(", ")
    };
    let mut metadata = Map::new();
    metadata.insert("installerId".to_owned(), json!(id));
    if let Some(name) = &renamed {
        metadata.insert("name".to_owned(), json!(name));
    }
    if let Some(on) = active {
        metadata.insert("isActive".to_owned(), json!(on));
    }
    audit::record(
        pool,
        Entry {
            username: &actor(&admin),
            role: Some(&admin.role),
            action: "UPDATE_INSTALLER",
            description: format!("Instalatur \"{}\" {changes}", saved.name),
            module: "pppoe",
            // The legacy handler logs without the request, so no address.
            ip_address: None,
            metadata: Some(Value::Object(metadata)),
        },
    )
    .await;
    saved
        .fields
        .insert("customerCount".to_owned(), json!(customers));
    Ok(Json(json!({ "installer": saved.fields })))
}

pub async fn waiting(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["customers.view"]).await?;
    let count: i64 = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT COUNT(*) FROM pppoe_users WHERE {WITHOUT}"
    )))
    .fetch_one(&state.pool)
    .await
    .map_err(import_failed)?;
    Ok(Json(json!({ "count": count })))
}

pub async fn import(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    let (admin, _) = require_admin(&state, &headers, &["customers.edit"]).await?;
    let pool = &state.pool;
    let technicians: Vec<String> = sqlx::query_scalar(sqlx::AssertSqlSafe(format!(
        "SELECT DISTINCT registered_by_technician_id FROM pppoe_users WHERE {WITHOUT}"
    )))
    .fetch_all(pool)
    .await
    .map_err(import_failed)?;

    let mut assigned = 0;
    for technician in &technicians {
        let Some(installer) = installer_of(pool, technician)
            .await
            .map_err(import_failed)?
        else {
            continue;
        };
        assigned += sqlx::query(
            "UPDATE pppoe_users SET installer_id = ?, updatedAt = ?
              WHERE installer_id IS NULL AND registered_by_technician_id = ?",
        )
        .bind(installer)
        .bind(now_ms())
        .bind(technician)
        .execute(pool)
        .await
        .map_err(import_failed)?
        .rows_affected();
    }

    audit::record(
        pool,
        Entry {
            username: &actor(&admin),
            role: Some(&admin.role),
            action: "IMPORT_INSTALLERS",
            description: format!(
                "{assigned} pelanggan PSB diberi instalatur dari teknisi yang mendaftarkannya"
            ),
            module: "pppoe",
            ip_address: None,
            metadata: Some(json!({ "assigned": assigned, "technicians": technicians.len() })),
        },
    )
    .await;
    Ok(Json(
        json!({ "assigned": assigned, "technicians": technicians.len() }),
    ))
}

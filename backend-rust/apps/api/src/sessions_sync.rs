//! `POST /api/sessions/sync?type=pppoe|hotspot|all`: the two session sync jobs, run at once.

use std::sync::Arc;

use axum::{
    Json,
    extract::{RawQuery, State},
    http::HeaderMap,
};
use serde_json::{Map, Value, json};

use crate::{AppState, admin, error::ApiError, hotspot_sync, pppoe_session_sync, query::Params};

pub async fn sync(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    admin::require(&state, &headers, &["customers.isolate", "network.edit"]).await?;
    let params = Params::parse(raw.as_deref());
    let kind = params
        .get("type")
        .filter(|k| !k.is_empty())
        .unwrap_or("all")
        .to_owned();
    let all = kind == "all";
    let hotspot = kind == "hotspot";
    // In its own task, so that a caller that gives up does not stop a sync halfway.
    let results = tokio::spawn(async move {
        let mut results = Map::new();
        if all || !hotspot {
            results.insert("pppoe".to_owned(), pppoe_session_sync::run(&state).await);
        }
        if all || hotspot {
            results.insert("hotspot".to_owned(), hotspot_sync::run(&state).await);
        }
        (results, kind)
    })
    .await;
    let (results, kind) = results.map_err(|error| {
        tracing::error!(%error, "session sync task failed");
        ApiError::Failed("Sync failed")
    })?;
    Ok(Json(json!({
        "success": true,
        "message": format!("Session sync completed ({kind})"),
        "result": results,
    })))
}

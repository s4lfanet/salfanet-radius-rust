//! Routes that need no sign-in.

use std::{net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{ConnectInfo, State},
    http::{HeaderMap, StatusCode, Uri},
    response::{IntoResponse, Response},
};
use salfanet_domain::{banners, catalog, company};
use serde_json::json;

use crate::{
    AppState,
    error::ApiError,
    rate_limit::{self, VERY_RELAXED},
};

/// `GET /api/company/info`
pub async fn company_info(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
) -> Result<Response, ApiError> {
    if state.limiter.limited(
        &headers,
        Some(peer.ip()),
        uri.path(),
        VERY_RELAXED,
        rate_limit::now_ms(),
    ) {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "success": false, "error": "Too many requests" })),
        )
            .into_response());
    }
    let info = company::public_info(&state.pool).await.map_err(|error| {
        tracing::error!(error = ?error, "company info failed");
        ApiError::Unsuccessful("Internal server error")
    })?;
    let Some(info) = info else {
        return Ok((
            StatusCode::NOT_FOUND,
            Json(json!({ "success": false, "error": "Company not found" })),
        )
            .into_response());
    };
    // The legacy route asks for "public, max-age=300", but next.config.ts sets
    // no-store on every /api response and wins; the layer in lib.rs does the same.
    Ok(Json(json!({ "success": true, "data": info })).into_response())
}

/// `GET /api/public/areas`: active areas for the registration form. When the
/// read fails the legacy route answers 500 with an empty list and no message.
pub async fn areas(State(state): State<Arc<AppState>>) -> Response {
    match catalog::public_areas(&state.pool).await {
        Ok(areas) => Json(json!({ "success": true, "areas": areas })).into_response(),
        Err(error) => {
            tracing::error!(error = ?error, "public areas failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "success": false, "areas": [] })),
            )
                .into_response()
        }
    }
}

/// `GET /api/public/promo-banners`
pub async fn promo_banners(State(state): State<Arc<AppState>>) -> Response {
    match banners::active(&state.pool).await {
        Ok(banners) => Json(json!({ "success": true, "banners": banners })).into_response(),
        Err(error) => {
            tracing::error!(error = ?error, "promo banners failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "success": false, "error": "Failed to load promo banners" })),
            )
                .into_response()
        }
    }
}

/// `GET /api/public/company`: never fails; a read that fails answers 200 with
/// blank fields, as the legacy route does.
pub async fn public_company(State(state): State<Arc<AppState>>) -> Response {
    let company = company::public_profile(&state.pool)
        .await
        .unwrap_or_else(|error| {
            tracing::error!(error = ?error, "public company failed");
            company::public_profile_unavailable()
        });
    Json(json!({ "success": true, "company": company })).into_response()
}

/// `GET /api/settings/company`: no sign-in, like the legacy route. A failed
/// read answers 500 with a constant message and the fallback company.
pub async fn settings_company(State(state): State<Arc<AppState>>) -> Response {
    match company::settings(&state.pool).await {
        Ok(company) => Json(json!({ "success": true, "company": company })).into_response(),
        Err(error) => {
            tracing::error!(error = ?error, "settings company failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({
                    "error": "Failed to fetch company settings",
                    "company": company::settings_fallback(),
                })),
            )
                .into_response()
        }
    }
}

static STARTED: std::sync::LazyLock<std::time::Instant> =
    std::sync::LazyLock::new(std::time::Instant::now);

/// Starts the uptime clock; called when the router is built.
pub fn mark_started() {
    std::sync::LazyLock::force(&STARTED);
}

/// `GET /api/health`: the legacy route answers for the app; this one for the
/// Rust binary, so `version` is the binary's.
pub async fn health() -> Json<serde_json::Value> {
    Json(json!({
        "name": "Salfanet Radius API",
        "version": env!("CARGO_PKG_VERSION"),
        "status": "ok",
        "timestamp": chrono::Utc::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, true),
        "uptimeSeconds": STARTED.elapsed().as_secs_f64().round() as u64,
    }))
}

/// `GET /api/public/profiles`: the plans a customer can pick. A failed read
/// answers 500 with a constant message.
pub async fn public_profiles(State(state): State<Arc<AppState>>) -> Response {
    match catalog::public_profiles(&state.pool).await {
        Ok(profiles) => Json(json!({ "success": true, "profiles": profiles })).into_response(),
        Err(error) => {
            tracing::error!(error = ?error, "public profiles failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "success": false, "error": "Failed to load profiles" })),
            )
                .into_response()
        }
    }
}

/// `GET /api/public/payment-gateways`: the ways a customer can pay.
pub async fn public_payment_gateways(State(state): State<Arc<AppState>>) -> Response {
    match catalog::public_payment_gateways(&state.pool).await {
        Ok(gateways) => Json(json!({ "success": true, "gateways": gateways })).into_response(),
        Err(error) => {
            tracing::error!(error = ?error, "public payment gateways failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "success": false, "error": "Failed to load payment gateways" })),
            )
                .into_response()
        }
    }
}

/// `GET /api/evoucher/profiles`
pub async fn evoucher_profiles(State(state): State<Arc<AppState>>) -> Response {
    match catalog::evoucher_profiles(&state.pool).await {
        Ok(profiles) => Json(json!({ "profiles": profiles })).into_response(),
        Err(error) => {
            tracing::error!(error = ?error, "e-voucher profiles failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Failed to load profiles" })),
            )
                .into_response()
        }
    }
}

/// `GET /api/public/stats`
pub async fn stats(State(state): State<Arc<AppState>>) -> Response {
    match catalog::public_stats(&state.pool).await {
        Ok(stats) => Json(json!({
            "success": true,
            "stats": {
                "activeUsers": stats.active_users,
                "activeVouchers": stats.active_vouchers,
                "uptime": 99.9,
                "coverage": "10+ Kelurahan",
            },
        }))
        .into_response(),
        Err(error) => {
            tracing::error!(error = ?error, "public stats failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "success": false, "error": "Failed to fetch stats" })),
            )
                .into_response()
        }
    }
}

/// `GET /api/permissions/role/{role}`: the template of one role. No sign-in,
/// as in the legacy route.
pub async fn role_permissions(
    State(state): State<Arc<AppState>>,
    axum::extract::Path(role): axum::extract::Path<String>,
) -> Response {
    let role = role.to_uppercase();
    if !salfanet_domain::rbac::ROLES.contains(&role.as_str()) {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "success": false, "error": "Invalid role" })),
        )
            .into_response();
    }
    match salfanet_domain::rbac::role_keys(&state.pool, &role).await {
        Ok(permissions) => {
            Json(json!({ "success": true, "role": role, "permissions": permissions }))
                .into_response()
        }
        Err(error) => {
            tracing::error!(error = ?error, "role permissions failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "success": false, "error": "Internal server error" })),
            )
                .into_response()
        }
    }
}

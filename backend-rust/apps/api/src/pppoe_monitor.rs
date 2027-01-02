//! `/api/network/routers/{id}/pppoe-monitor`: a small script on every PPP profile of a router that tells the server
//! when a customer connects or drops. Only the block between the two markers is ever written or removed.
//!
//! The address the scripts call, `/api/monitoring/pppoe-event`, is still answered by the legacy backend.
//! Reaching the router needs `RUST_ROUTER_ACCESS_ENABLED=true`.

use std::{fmt::Write as _, sync::Arc};

use axum::{
    Json,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use hmac::{Hmac, KeyInit, Mac};
use salfanet_integrations::mikrotik::{Endpoint, access};
use serde_json::{Value, json};
use sha2::Sha256;

use crate::{AppState, admin::require, error::ApiError, router_access};

const BEGIN: &str = "# salfanet-pppoe-monitor";
const END: &str = "# end-salfanet-pppoe-monitor";

/// The legacy `pppoeEventToken`: fixed, derived from `NEXTAUTH_SECRET`.
#[must_use]
pub fn event_token(secret: &str) -> String {
    let Ok(mut mac) = Hmac::<Sha256>::new_from_slice(secret.as_bytes()) else {
        return String::new();
    };
    mac.update(b"pppoe-event-v1");
    mac.finalize()
        .into_bytes()
        .iter()
        .take(16)
        .fold(String::new(), |mut out, byte| {
            let _ = write!(out, "{byte:02x}");
            out
        })
}

/// `encodeURIComponent`.
fn encoded(text: &str) -> String {
    text.bytes().fold(String::new(), |mut out, byte| {
        if byte.is_ascii_alphanumeric() || b"-_.!~*'()".contains(&byte) {
            out.push(char::from(byte));
        } else {
            let _ = write!(out, "%{byte:02X}");
        }
        out
    })
}

fn block(base: &str, token: &str, router: &str, event: &str) -> String {
    let url = format!(
        "{}/api/monitoring/pppoe-event?t={token}&e={event}&r={}&u=",
        base.trim_end_matches('/'),
        encoded(router)
    );
    format!(
        "{BEGIN}\n:local u [:tostr $user]\n:execute (\":do {{ /tool fetch url=\\\"{url}\" . $u . \"\\\" keep-result=no }} on-error={{}}\")\n{END}"
    )
}

/// The script without this system's block.
fn stripped(script: &str) -> String {
    let Some(start) = script.find(BEGIN) else {
        return script.to_owned();
    };
    let after = script[start..]
        .find(END)
        .map_or("", |end| &script[start + end + END.len()..]);
    format!("{}{after}", &script[..start]).trim().to_owned()
}

/// What was there stays, the block goes behind it.
fn with_block(script: &str, block: &str) -> String {
    let kept = stripped(script);
    let gap = if script.is_empty() || kept.is_empty() {
        ""
    } else {
        "\n"
    };
    format!("{kept}{gap}{block}")
}

struct Router {
    name: String,
    endpoint: Endpoint,
}

fn unreachable(router: &Router, error: &salfanet_integrations::mikrotik::Error) -> String {
    tracing::warn!(%error, host = %router.endpoint.host, "PPPoE monitor: router not reached");
    format!(
        "Tidak bisa terhubung ke {}:{}",
        router.endpoint.host, router.endpoint.port
    )
}

async fn router(state: &AppState, id: &str) -> Result<Router, String> {
    if !state.router_access {
        return Err("Akses router dimatikan di backend ini".to_owned());
    }
    let read = async {
        let name: Option<String> = sqlx::query_scalar("SELECT name FROM nas WHERE id = ?")
            .bind(id)
            .fetch_optional(&state.pool)
            .await?;
        Ok::<_, sqlx::Error>((name, router_access::endpoint(&state.pool, id).await?))
    };
    match read.await {
        Ok((Some(name), Some(endpoint))) => Ok(Router { name, endpoint }),
        Ok(_) => Err("Router belum punya kredensial API".to_owned()),
        Err(error) => {
            tracing::warn!(%error, "PPPoE monitor: router not read");
            Err("Gagal menghubungi router".to_owned())
        }
    }
}

async fn status(router: &Router) -> Result<Value, String> {
    let profiles = access::ppp_profiles(&router.endpoint)
        .await
        .map_err(|error| unreachable(router, &error))?;
    let installed = |name: &str, row: &std::collections::HashMap<String, String>| {
        row.get(name).is_some_and(|script| script.contains(BEGIN))
    };
    let names: Vec<Option<&String>> = profiles
        .iter()
        .filter(|row| installed("on-up", row) && installed("on-down", row))
        .map(|row| row.get("name"))
        .collect();
    Ok(
        json!({ "success": true, "profiles": profiles.len(), "installed": names.len(), "names": names }),
    )
}

fn answer(result: Result<Value, String>) -> Response {
    match result {
        Ok(body) => Json(body).into_response(),
        Err(error) => (
            StatusCode::BAD_GATEWAY,
            Json(json!({ "success": false, "error": error })),
        )
            .into_response(),
    }
}

pub async fn show(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["routers.manage"]).await?;
    Ok(answer(
        async { status(&router(&state, &id).await?).await }.await,
    ))
}

/// The address the router is told to call: the company's public one, else the one this request came to.
async fn base_url(state: &AppState, headers: &HeaderMap) -> String {
    let configured: String =
        sqlx::query_scalar::<_, Option<String>>("SELECT baseUrl FROM companies LIMIT 1")
            .fetch_optional(&state.pool)
            .await
            .ok()
            .flatten()
            .flatten()
            .unwrap_or_default();
    let lower = configured.to_ascii_lowercase();
    if (lower.starts_with("http://") || lower.starts_with("https://"))
        && !configured.contains("localhost")
        && !configured.contains("127.0.0.1")
    {
        return configured;
    }
    let header = |name: &str| {
        headers
            .get(name)
            .and_then(|v| v.to_str().ok())
            .filter(|v| !v.is_empty())
    };
    format!(
        "{}://{}",
        header("x-forwarded-proto").unwrap_or("http"),
        header(header::HOST.as_str()).unwrap_or("localhost")
    )
}

pub async fn install(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["routers.manage"]).await?;
    let work = async {
        let router = router(&state, &id).await?;
        let base = base_url(&state, &headers).await;
        let token = &state.pppoe_event_token;
        let up = block(&base, token, &router.name, "up");
        let down = block(&base, token, &router.name, "down");
        access::rewrite_ppp_scripts(&router.endpoint, |profile| {
            let old = |name: &str| profile.get(name).map_or("", String::as_str);
            Some((
                with_block(old("on-up"), &up),
                with_block(old("on-down"), &down),
            ))
        })
        .await
        .map_err(|error| unreachable(&router, &error))?;
        status(&router).await
    };
    Ok(answer(work.await))
}

pub async fn remove(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["routers.manage"]).await?;
    let work = async {
        let router = router(&state, &id).await?;
        access::rewrite_ppp_scripts(&router.endpoint, |profile| {
            let old = |name: &str| profile.get(name).map_or("", String::as_str);
            let (up, down) = (old("on-up"), old("on-down"));
            (up.contains(BEGIN) || down.contains(BEGIN)).then(|| (stripped(up), stripped(down)))
        })
        .await
        .map_err(|error| unreachable(&router, &error))?;
        status(&router).await
    };
    Ok(answer(work.await))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_own_block_is_touched() {
        let added = block("https://x.test/", "tok", "R 1", "up");
        assert!(added.contains(
            "url=\\\"https://x.test/api/monitoring/pppoe-event?t=tok&e=up&r=R%201&u=\" . $u . \"\\\" keep-result=no"
        ));
        let both = with_block(":log info a", &added);
        assert_eq!(both, format!(":log info a\n{added}"));
        assert_eq!(with_block(&both, &added), both);
        assert_eq!(stripped(&both), ":log info a");
        assert_eq!(with_block("", &added), added);
        assert_eq!(stripped(":log info b"), ":log info b");
    }
}

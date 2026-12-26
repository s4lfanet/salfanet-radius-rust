//! `GET`/`PUT /api/settings/map`: the one row the network maps start from.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use sqlx::{Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::require,
    collector::iso,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    error::ApiError,
    qris_settings::truthy,
};

const ID: &str = "map-settings-singleton";
const LAT: f64 = -7.071_273_611_475_302;
const LON: f64 = 108.044_750_421_980_51;
const ZOOM: i32 = 13;
const THEME: &str = "default";
const OSRM: &str = "http://router.project-osrm.org";

fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

/// A stored number as the legacy answer writes it: its database layer keeps 16 significant digits, and JavaScript
/// puts no `.0` on a whole one.
fn number(value: f64) -> Value {
    let value = format!("{value:.15e}").parse().unwrap_or(value);
    if value.fract() == 0.0
        && let Ok(whole) = format!("{value:.0}").parse::<i64>()
    {
        return json!(whole);
    }
    json!(value)
}

fn shown(row: &MySqlRow) -> Result<Value, sqlx::Error> {
    Ok(json!({ "settings": {
        "id": row.try_get::<String, _>("id")?,
        "osrmApiUrl": text(row, "osrmApiUrl"),
        "followRoad": row.try_get::<bool, _>("followRoad")?,
        "defaultLat": number(row.try_get("defaultLat")?),
        "defaultLon": number(row.try_get("defaultLon")?),
        "defaultZoom": row.try_get::<i32, _>("defaultZoom")?,
        "mapTheme": text(row, "mapTheme"),
        "createdAt": iso(when(row, "createdAt")),
        "updatedAt": iso(when(row, "updatedAt")),
    } }))
}

const SELECT: &str =
    "SELECT id, osrmApiUrl, followRoad, defaultLat, defaultLon, defaultZoom, mapTheme,
         createdAt, updatedAt FROM map_settings LIMIT 1";

struct Settings<'a> {
    lat: f64,
    lon: f64,
    zoom: i32,
    theme: &'a str,
    osrm: &'a str,
    follow: bool,
}

async fn insert(state: &AppState, settings: &Settings<'_>) -> Result<(), sqlx::Error> {
    let now = now_ms();
    sqlx::query(
        "INSERT INTO map_settings (id, osrmApiUrl, followRoad, defaultLat, defaultLon, defaultZoom, mapTheme,
                createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(ID)
    .bind(settings.osrm)
    .bind(settings.follow)
    .bind(settings.lat)
    .bind(settings.lon)
    .bind(settings.zoom)
    .bind(settings.theme)
    .bind(now)
    .bind(now)
    .execute(&state.pool)
    .await?;
    Ok(())
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    Ok(match current(&state).await {
        Ok(body) => Json(body).into_response(),
        Err(error) => {
            tracing::error!(%error, "map settings not read");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch map settings",
            )
        }
    })
}

/// The row, made with the defaults the first time.
async fn current(state: &AppState) -> Result<Value, sqlx::Error> {
    if let Some(row) = sqlx::query(SELECT).fetch_optional(&state.pool).await? {
        return shown(&row);
    }
    let defaults = Settings {
        lat: LAT,
        lon: LON,
        zoom: ZOOM,
        theme: THEME,
        osrm: OSRM,
        follow: false,
    };
    insert(state, &defaults).await?;
    shown(&sqlx::query(SELECT).fetch_one(&state.pool).await?)
}

/// The number a text starts with, as JavaScript `parseFloat` (`whole` = false) or `parseInt` reads it.
fn leading(value: Option<&Value>, whole: bool) -> Option<f64> {
    let text = match value? {
        Value::Number(n) => n.as_f64()?.to_string(),
        Value::String(s) => s.clone(),
        _ => return None,
    };
    let text = text.trim_start();
    let mut end = usize::from(text.starts_with(['+', '-']));
    let bytes = text.as_bytes();
    let digits = |from: usize| {
        bytes.get(from..).map_or(0, |rest| {
            rest.iter().take_while(|b| b.is_ascii_digit()).count()
        })
    };
    let before = digits(end);
    end += before;
    let mut after = 0;
    if !whole && bytes.get(end) == Some(&b'.') {
        after = digits(end + 1);
        end += 1 + after;
    }
    if before + after == 0 {
        return None;
    }
    if !whole && matches!(bytes.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(bytes.get(end + 1), Some(b'+' | b'-')));
        let exponent = digits(end + 1 + sign);
        if exponent > 0 {
            end += 1 + sign + exponent;
        }
    }
    text.get(..end)?.parse().ok()
}

pub async fn save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = || {
        refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to save map settings",
        )
    };
    let body = match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::Null) | Err(_) => return Ok(failed()),
        Ok(body) => body,
    };
    let within =
        |value: Option<f64>, low: f64, high: f64| value.filter(|v| (low..=high).contains(v));
    let Some(lat) = within(leading(body.get("defaultLat"), false), -90.0, 90.0) else {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            "Latitude tidak valid (-90 s/d 90)",
        ));
    };
    let Some(lon) = within(leading(body.get("defaultLon"), false), -180.0, 180.0) else {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            "Longitude tidak valid (-180 s/d 180)",
        ));
    };
    let zoom = within(leading(body.get("defaultZoom"), true), 1.0, 20.0)
        .and_then(|z| format!("{z:.0}").parse::<i32>().ok());
    let Some(zoom) = zoom else {
        return Ok(refused(StatusCode::BAD_REQUEST, "Zoom tidak valid (1-20)"));
    };
    // A value of another kind is refused, as the legacy database layer does.
    let word = |name: &str, default: &'static str| match body.get(name) {
        Some(Value::String(s)) if !s.is_empty() => Some(s.clone()),
        other if !truthy(other) => Some(default.to_owned()),
        _ => None,
    };
    let (Some(theme), Some(osrm)) = (word("mapTheme", THEME), word("osrmApiUrl", OSRM)) else {
        return Ok(failed());
    };
    let settings = Settings {
        lat,
        lon,
        zoom,
        theme: &theme,
        osrm: &osrm,
        follow: truthy(body.get("followRoad")),
    };
    Ok(match store(&state, &settings).await {
        Ok(saved) => Json(saved).into_response(),
        Err(error) => {
            tracing::error!(%error, "map settings not saved");
            failed()
        }
    })
}

async fn store(state: &AppState, settings: &Settings<'_>) -> Result<Value, sqlx::Error> {
    let existing: Option<String> = sqlx::query_scalar("SELECT id FROM map_settings LIMIT 1")
        .fetch_optional(&state.pool)
        .await?;
    if let Some(id) = existing {
        sqlx::query(
            "UPDATE map_settings SET osrmApiUrl = ?, followRoad = ?, defaultLat = ?, defaultLon = ?,
                    defaultZoom = ?, mapTheme = ?, updatedAt = ? WHERE id = ?",
        )
        .bind(settings.osrm)
        .bind(settings.follow)
        .bind(settings.lat)
        .bind(settings.lon)
        .bind(settings.zoom)
        .bind(settings.theme)
        .bind(now_ms())
        .bind(id)
        .execute(&state.pool)
        .await?;
    } else {
        insert(state, settings).await?;
    }
    shown(&sqlx::query(SELECT).fetch_one(&state.pool).await?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn numbers_are_read_like_javascript() {
        let float = |v: Value| leading(Some(&v), false);
        let whole = |v: Value| leading(Some(&v), true);
        assert_eq!(float(json!(" -7.5abc")), Some(-7.5));
        assert_eq!(float(json!("1e2")), Some(100.0));
        assert_eq!(float(json!(".5")), Some(0.5));
        assert_eq!(float(json!("abc")), None);
        assert_eq!(float(json!(true)), None);
        assert_eq!(whole(json!(13.9)), Some(13.0));
        assert_eq!(whole(json!("1e1")), Some(1.0));
        assert_eq!(number(108.0), json!(108));
        assert_eq!(number(-7.5), json!(-7.5));
        assert_eq!(number(LON).to_string(), "108.0447504219805");
        assert_eq!(number(LAT).to_string(), "-7.071273611475302");
    }
}

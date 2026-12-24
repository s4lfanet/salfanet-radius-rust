//! The FreeRADIUS configuration editor and server log: `/api/freeradius/config/{list,read,save}` and
//! `/api/freeradius/logs`. Paths are fixed, programs run without a shell.

use std::{path::Path, sync::Arc, time::Duration};

use axum::{
    Json,
    body::Bytes,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
};
use salfanet_platform::time::now_utc_ms;
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{
    AppState,
    admin::{require, require_admin},
    body::Body,
    error::ApiError,
    query::Params,
};

const BASE: &str = "/etc/freeradius/3.0";
const LOG: &str = "/var/log/freeradius/radius.log";
const DIRS: [&str; 6] = [
    "sites-enabled",
    "sites-available",
    "mods-enabled",
    "mods-available",
    "policy.d",
    "dictionary.d",
];
const DEADLINE: Duration = Duration::from_secs(30);

fn refuse(status: StatusCode, message: impl Into<String>) -> (StatusCode, Json<Value>) {
    (
        status,
        Json(json!({ "success": false, "error": message.into() })),
    )
}

type Reply = Result<(StatusCode, Json<Value>), ApiError>;

fn done(body: Value) -> (StatusCode, Json<Value>) {
    (StatusCode::OK, Json(body))
}

/// The path below the configuration folder, or `None` when it is not in an allowed folder. `..` never climbs above
/// the folder.
fn allowed(name: &str) -> Option<String> {
    if name.starts_with('/') || name.contains('\0') {
        return None;
    }
    let mut parts: Vec<&str> = Vec::new();
    for part in name.split('/') {
        match part {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            other => parts.push(other),
        }
    }
    let (_, folders) = parts.split_last()?;
    match folders.first() {
        Some(first) if !DIRS.contains(first) => None,
        _ => Some(parts.join("/")),
    }
}

/// `sites-enabled` -> `Sites Enabled`, `policy.d` -> `Policy.D`.
fn title(folder: &str) -> String {
    let mut boundary = true;
    folder
        .chars()
        .map(|c| {
            let c = if c == '-' { ' ' } else { c };
            let shown = if boundary { c.to_ascii_uppercase() } else { c };
            boundary = !c.is_ascii_alphanumeric();
            shown
        })
        .collect()
}

async fn files(folder: &str) -> Vec<Value> {
    let mut found: Vec<(String, &str)> = Vec::new();
    let Ok(mut entries) = tokio::fs::read_dir(Path::new(BASE).join(folder)).await else {
        return Vec::new();
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        let Ok(kind) = entry.file_type().await else {
            continue;
        };
        if kind.is_file() || kind.is_symlink() {
            let name = entry.file_name().to_string_lossy().into_owned();
            found.push((name, if kind.is_symlink() { "link" } else { "file" }));
        }
    }
    found.sort();
    found
        .into_iter()
        .map(|(name, kind)| json!({ "name": name, "path": format!("{folder}/{name}"), "type": kind }))
        .collect()
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    let main: Vec<Value> = [
        "radiusd.conf",
        "clients.conf",
        "users",
        "proxy.conf",
        "dictionary",
    ]
    .iter()
    .map(|name| json!({ "name": name, "path": name, "type": "file" }))
    .collect();
    let mut groups = vec![json!({ "id": "main", "name": "Main Configuration", "files": main })];
    for folder in DIRS {
        let found = files(folder).await;
        if !found.is_empty() {
            groups.push(json!({ "id": folder, "name": title(folder), "files": found }));
        }
    }
    Ok(Json(json!({ "success": true, "groups": groups })))
}

pub async fn read(State(state): State<Arc<AppState>>, headers: HeaderMap, bytes: Bytes) -> Reply {
    require(&state, &headers, &["settings.view"]).await?;
    let failed = ApiError::Unsuccessful("Failed to read file");
    let Some(body) = Body::parse(&bytes) else {
        return Err(failed);
    };
    if !body.has("filename") {
        return Ok(refuse(StatusCode::BAD_REQUEST, "Filename is required"));
    }
    let Some(name) = body.get("filename").and_then(Value::as_str) else {
        return Err(failed);
    };
    let Some(path) = allowed(name) else {
        return Ok(refuse(
            StatusCode::FORBIDDEN,
            "Access denied: Directory not allowed",
        ));
    };
    Ok(match tokio::fs::read(Path::new(BASE).join(path)).await {
        Ok(content) => {
            done(json!({ "success": true, "content": String::from_utf8_lossy(&content) }))
        }
        Err(_) => refuse(StatusCode::NOT_FOUND, "File not found or unreadable"),
    })
}

/// `freeradius -C`; the text is what the check said when it failed.
async fn check() -> Result<(), String> {
    let mut command = Command::new("freeradius");
    command.arg("-C").kill_on_drop(true);
    match tokio::time::timeout(DEADLINE, command.output()).await {
        Ok(Ok(output)) if output.status.success() => Ok(()),
        Ok(Ok(output)) => {
            let said = String::from_utf8_lossy(&output.stderr).into_owned();
            Err(if said.is_empty() {
                "Command failed: freeradius -C".to_owned()
            } else {
                said
            })
        }
        Ok(Err(error)) => Err(error.to_string()),
        Err(_) => Err("freeradius -C timed out".to_owned()),
    }
}

pub async fn save(State(state): State<Arc<AppState>>, headers: HeaderMap, bytes: Bytes) -> Reply {
    require(&state, &headers, &["settings.edit"]).await?;
    let failed = ApiError::Unsuccessful("Failed to save file");
    let Some(body) = Body::parse(&bytes) else {
        return Err(failed);
    };
    if !body.has("filename") {
        return Ok(refuse(StatusCode::BAD_REQUEST, "Filename is required"));
    }
    let Some(content) = body.get("content").and_then(Value::as_str) else {
        return Ok(refuse(StatusCode::BAD_REQUEST, "Content must be a string"));
    };
    let Some(name) = body.get("filename").and_then(Value::as_str) else {
        return Err(failed);
    };
    let Some(path) = allowed(name) else {
        return Ok(refuse(
            StatusCode::FORBIDDEN,
            "Access denied: Directory not allowed",
        ));
    };
    let path = format!("{BASE}/{path}");
    // FreeRADIUS loads every file of an enabled folder whose name is letters, digits, `-`, `_` and `.`; the `~`
    // keeps it from reading the copy as a second configuration.
    let backup = format!("{path}.bak~{}", now_utc_ms().and_utc().timestamp_millis());
    let copied = tokio::fs::copy(&path, &backup).await.is_ok();
    if let Err(error) = tokio::fs::write(&path, content).await {
        tracing::error!(%error, "configuration not written");
        return Err(failed);
    }
    if let Err(said) = check().await {
        let restored = if copied {
            tokio::fs::copy(&backup, &path).await.map(|_| ())
        } else {
            tokio::fs::remove_file(&path).await
        };
        if let Err(error) = restored {
            tracing::error!(%error, "configuration not restored");
            return Err(failed);
        }
        return Ok(refuse(
            StatusCode::BAD_REQUEST,
            format!("Config syntax check failed! Changes reverted. Error: {said}"),
        ));
    }
    Ok(done(
        json!({ "success": true, "message": "File saved successfully" }),
    ))
}

pub async fn logs(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Reply {
    let (admin, _) = require_admin(&state, &headers, &["settings.view"]).await?;
    if admin.role != "SUPER_ADMIN" && admin.role != "ADMIN" {
        return Err(ApiError::Rejected(
            StatusCode::FORBIDDEN,
            "Forbidden".to_owned(),
        ));
    }
    let lines = Params::parse(query.as_deref())
        .number("lines")
        .map_or(50, |n| n.clamp(1, 1000));
    if tokio::fs::metadata(LOG).await.is_err() {
        return Ok(refuse(StatusCode::NOT_FOUND, "Log file not found"));
    }
    let mut command = Command::new("tail");
    command
        .args(["-n", &lines.to_string(), LOG])
        .kill_on_drop(true);
    Ok(
        match tokio::time::timeout(DEADLINE, command.output()).await {
            Ok(Ok(output)) if output.status.success() => {
                done(json!({ "success": true, "logs": String::from_utf8_lossy(&output.stdout) }))
            }
            _ => refuse(StatusCode::INTERNAL_SERVER_ERROR, "Failed to read the log"),
        },
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_stay_inside_the_folder() {
        assert_eq!(allowed("radiusd.conf").as_deref(), Some("radiusd.conf"));
        assert_eq!(
            allowed("sites-enabled/default").as_deref(),
            Some("sites-enabled/default")
        );
        assert_eq!(
            allowed("../../etc-like").as_deref(),
            Some("etc-like"),
            "climbing stops at the folder"
        );
        assert_eq!(allowed("sites-enabled/../users").as_deref(), Some("users"));
        for name in [
            "/etc/passwd",
            "certs/server.key",
            "sites-enabledx/a",
            "..",
            "",
        ] {
            assert_eq!(allowed(name), None, "{name}");
        }
        assert_eq!(title("policy.d"), "Policy.D");
        assert_eq!(title("mods-available"), "Mods Available");
    }
}

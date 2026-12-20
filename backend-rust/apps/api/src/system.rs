//! `/api/admin/system/info` and `/api/admin/system/changelog`: the "Informasi
//! Sistem" page. The legacy routes read git in the Node checkout; here the
//! installed build is the binary itself and updates come from the `rust-edge`
//! release through `deploy/rust-update.sh`.

use std::{
    process::Stdio,
    sync::{Arc, LazyLock},
    time::{Duration, Instant},
};

use axum::{
    Json,
    extract::{RawQuery, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{
    AppState,
    admin::{admin_session, require},
    error::ApiError,
    query::Params,
};

static STARTED: LazyLock<Instant> = LazyLock::new(Instant::now);

/// Called once at start-up so that `uptime` counts from the process start.
pub fn mark_started() {
    LazyLock::force(&STARTED);
}

const REPO: &str = "s4lfanet/salfanet-radius-rust";
/// An update that reports no progress for this long is treated as dead.
const STALE_AFTER_SECS: i64 = 15 * 60;

fn script_path() -> String {
    std::env::var("SALFANET_UPDATE_SCRIPT")
        .unwrap_or_else(|_| "/opt/salfanet-rust/deploy/rust-update.sh".to_owned())
}

fn state_dir() -> String {
    std::env::var("SALFANET_UPDATE_STATE_DIR")
        .unwrap_or_else(|_| "/var/lib/salfanet-rust-update".to_owned())
}

fn installed_sha() -> &'static str {
    option_env!("SALFANET_GIT_SHA").unwrap_or("unknown")
}

fn short(sha: &str) -> &str {
    sha.get(..7).unwrap_or(sha)
}

/// What `rust-update.sh check` says: the build that is available and whether
/// it differs from the installed one. `None` when GitHub cannot be reached.
struct Available {
    sha: String,
    newer: bool,
}

async fn available() -> Option<Available> {
    let run = Command::new("bash")
        .arg(script_path())
        .arg("check")
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let output = tokio::time::timeout(Duration::from_secs(30), run)
        .await
        .ok()?
        .ok()?;
    let newer = match output.status.code() {
        Some(10) => true,
        Some(0) => false,
        _ => return None,
    };
    let text = String::from_utf8_lossy(&output.stdout);
    let sha = text
        .lines()
        .find_map(|line| line.strip_prefix("tersedia:"))?
        .trim()
        .to_owned();
    Some(Available { sha, newer })
}

/// `{ phase, message, updatedAt }` written by the update script, mapped to the
/// phases the page knows. A report that stopped moving long ago is `idle`.
fn read_status() -> Option<Value> {
    let text = std::fs::read_to_string(format!("{}/status.json", state_dir())).ok()?;
    let file: Value = serde_json::from_str(&text).ok()?;
    let updated = file["updatedAt"]
        .as_str()
        .and_then(|t| chrono::DateTime::parse_from_rfc3339(t).ok())
        .map(|t| t.timestamp())?;
    let now = chrono::Utc::now().timestamp();
    let phase = file["phase"].as_str().unwrap_or("");
    let message = file["message"].as_str().unwrap_or("").to_owned();
    if phase == "running" && now - updated > STALE_AFTER_SECS {
        return None;
    }
    // Only a recent end state is worth showing; the page polls right after it starts one.
    if phase != "running" && now - updated > STALE_AFTER_SECS {
        return None;
    }
    Some(match phase {
        "running" => json!({ "phase": "running", "step": message, "startedAt": updated * 1000 }),
        "done" => json!({
            "phase": "done", "step": "Complete", "newCommit": installed_in(&message),
            "finishedAt": updated * 1000,
        }),
        _ => json!({
            "phase": "error", "step": phase, "error": message,
            "finishedAt": updated * 1000, "logTail": log_tail(),
        }),
    })
}

/// The commit a "terpasang abc1234 ..." / "sudah terbaru (abc1234)" message names.
fn installed_in(message: &str) -> String {
    message
        .split(|c: char| !c.is_ascii_hexdigit())
        .find(|word| word.len() >= 7 && word.len() <= 40)
        .unwrap_or("OK")
        .to_owned()
}

fn log_tail() -> String {
    let text = std::fs::read_to_string("/tmp/salfanet-rust-update.log").unwrap_or_default();
    let lines: Vec<&str> = text.lines().collect();
    lines[lines.len().saturating_sub(40)..].join("\n")
}

async fn super_admin(state: &AppState, headers: &HeaderMap, key: &str) -> Result<(), ApiError> {
    require(state, headers, &[key]).await?;
    Ok(())
}

/// `GET /api/admin/system/info`
pub async fn info(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    super_admin(&state, &headers, "settings.view").await?;
    let admin = admin_session(&state, &headers).await?;
    if admin.role != "SUPER_ADMIN" {
        return Err(ApiError::Forbidden);
    }
    let sha = installed_sha();
    let base = env!("CARGO_PKG_VERSION");
    let remote = available().await;
    let running = matches!(
        read_status().as_ref().and_then(|s| s["phase"].as_str()),
        Some("running")
    );
    Ok(Json(json!({
        "version": format!("{base}+{}", short(sha)),
        "baseVersion": base,
        "commit": short(sha),
        "commitFull": sha,
        "commitDate": "unknown",
        "commitMessage": "",
        "gitBranch": "main",
        "totalCommits": 0,
        "behindCount": 0,
        "remoteCommit": remote.as_ref().map_or("unknown".to_owned(), |r| short(&r.sha).to_owned()),
        "hasUpdate": remote.as_ref().is_some_and(|r| r.newer),
        "updateRunning": running,
        "logExists": std::path::Path::new("/tmp/salfanet-rust-update.log").exists(),
        "nodeVersion": "tanpa Node.js (Rust)",
        "runtime": "rust",
        "platform": std::env::consts::OS,
        "uptime": STARTED.elapsed().as_secs(),
    })))
}

/// Commits between the installed build and the available one, from GitHub.
async fn commits_between(from: &str, to: &str) -> Vec<Value> {
    let url = format!("https://api.github.com/repos/{REPO}/compare/{from}...{to}");
    let run = Command::new("curl")
        .args([
            "-fsSL",
            "--max-time",
            "15",
            "-H",
            "Accept: application/vnd.github+json",
        ])
        .arg(url)
        .stdin(Stdio::null())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .output();
    let Ok(Ok(output)) = tokio::time::timeout(Duration::from_secs(20), run).await else {
        return Vec::new();
    };
    let Ok(body) = serde_json::from_slice::<Value>(&output.stdout) else {
        return Vec::new();
    };
    let mut commits: Vec<Value> = body["commits"]
        .as_array()
        .map(|list| {
            list.iter()
                .map(|c| {
                    let subject = c["commit"]["message"]
                        .as_str()
                        .and_then(|m| m.lines().next())
                        .unwrap_or("");
                    json!({
                        "hash": c["sha"].as_str().map(short).unwrap_or(""),
                        "date": c["commit"]["author"]["date"],
                        "author": c["commit"]["author"]["name"],
                        "subject": subject,
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    commits.reverse(); // newest first, like `git log`
    commits.truncate(50);
    commits
}

/// `GET /api/admin/system/changelog` (`?action=status` for the poll)
pub async fn changelog(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Json<Value>, ApiError> {
    super_admin(&state, &headers, "settings.view").await?;
    let params = Params::parse(raw.as_deref());
    if params.get("action") == Some("status") {
        let status = read_status().unwrap_or_else(|| json!({ "phase": "idle" }));
        return Ok(Json(json!({ "success": true, "status": status })));
    }
    let local = installed_sha();
    let remote = available().await;
    let (has_update, remote_sha) = remote
        .as_ref()
        .map_or((false, String::new()), |r| (r.newer, r.sha.clone()));
    let commits = if has_update && local != "unknown" {
        commits_between(local, &remote_sha).await
    } else {
        Vec::new()
    };
    Ok(Json(json!({
        "success": true,
        "hasUpdate": has_update,
        "localCommit": short(local),
        "remoteCommit": short(&remote_sha),
        "commits": commits,
    })))
}

/// `POST /api/admin/system/changelog` with `{ "action": "update" }`
pub async fn update(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    body: axum::body::Bytes,
) -> Result<Response, ApiError> {
    super_admin(&state, &headers, "settings.edit").await?;
    let action = serde_json::from_slice::<Value>(&body)
        .ok()
        .and_then(|v| v["action"].as_str().map(str::to_owned));
    if action.as_deref() != Some("update") {
        return Err(ApiError::Rejected(
            StatusCode::BAD_REQUEST,
            "Unknown action".to_owned(),
        ));
    }
    if let Some(current) = read_status()
        && current["phase"] == "running"
    {
        let body = json!({
            "success": false,
            "error": "Update sedang berjalan. Tunggu hingga selesai.",
            "status": current,
        });
        return Ok((StatusCode::CONFLICT, Json(body)).into_response());
    }
    // Mark it as running before the script does, or the first poll could show the last run's end.
    let dir = state_dir();
    let marked = std::fs::create_dir_all(&dir).is_ok()
        && std::fs::write(
            format!("{dir}/status.json"),
            format!(
                "{{\"phase\":\"running\",\"message\":\"Starting...\",\"updatedAt\":\"{}\"}}\n",
                chrono::Utc::now().format("%Y-%m-%dT%H:%M:%SZ")
            ),
        )
        .is_ok();
    if !marked {
        return Err(ApiError::Failed("Failed to start update"));
    }
    // The script restarts this very process. Start it through a shell that exits at once, so the
    // script is re-parented to init and PM2's kill of this process tree does not reach it.
    let log = "/tmp/salfanet-rust-update.log";
    let started = Command::new("setsid")
        .args([
            "sh",
            "-c",
            "nohup bash \"$0\" apply >\"$1\" 2>&1 </dev/null &",
        ])
        .arg(script_path())
        .arg(log)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .await;
    if !started.is_ok_and(|s| s.success()) {
        return Err(ApiError::Failed("Failed to start update"));
    }
    Ok(Json(json!({
        "success": true,
        "message": "Update dimulai di background. Polling status untuk melihat progress.",
        "status": { "phase": "running", "step": "Starting..." },
    }))
    .into_response())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn commit_is_read_from_the_script_messages() {
        assert_eq!(
            installed_in("terpasang 3ae596e (sebelumnya 3927bed)"),
            "3ae596e"
        );
        assert_eq!(installed_in("sudah terbaru (3ae596e)"), "3ae596e");
        assert_eq!(installed_in("mengunduh"), "OK");
    }

    #[test]
    fn short_commit_keeps_seven_characters() {
        assert_eq!(short("3ae596e0123"), "3ae596e");
        assert_eq!(short("abc"), "abc");
    }
}

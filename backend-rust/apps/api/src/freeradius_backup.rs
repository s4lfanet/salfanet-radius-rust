//! `/api/admin/system/freeradius-backup` with `download`, `restore` and `upload`: archives of the FreeRADIUS
//! configuration, as in the legacy `freeradius-backup.service.ts`.
//!
//! An uploaded archive is untrusted and the service may run as root, so nothing goes through a shell, only the
//! known files are copied back, and the present configuration is archived first and put back when `freeradius -C`
//! refuses the restored one.

use std::{
    fs,
    io::ErrorKind,
    path::{Component, Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use axum::{
    Json,
    body::Bytes,
    extract::{Multipart, RawQuery, State, multipart::MultipartRejection},
    http::{HeaderMap, StatusCode, header},
    response::{IntoResponse, Response},
};
use chrono::{DateTime, Utc};
use chrono_tz::Tz;
use serde_json::{Value, json};
use tokio::{process::Command, runtime::Handle, sync::Mutex};

use crate::{AppState, admin::require_admin, error::ApiError, query::Params};

const LOG_FILE: &str = "/tmp/salfanet-fr-backup.log";
const KEEP: usize = 15;
const MAX_UPLOAD: usize = 10 * 1024 * 1024;

/// The files the installer writes; the rest of FreeRADIUS stays as the package installed it.
const FILES: [&str; 12] = [
    "clients.conf",
    "clients.d/nas-from-db.conf",
    "mods-available/sql",
    "mods-available/rest",
    "mods-available/mschap",
    "mods-enabled/sql",
    "mods-enabled/rest",
    "policy.d/filter",
    "sites-available/default",
    "sites-available/coa",
    "sites-enabled/default",
    "sites-enabled/coa",
];

/// Settings that belong to this server: a backup from another one carries its database login and API address.
const LOCAL: [(&str, &[&str]); 2] = [
    (
        "mods-available/sql",
        &["server", "port", "login", "password", "radius_db"],
    ),
    ("mods-available/rest", &["connect_uri"]),
];

/// One change of the configuration or the archives at a time, as the single-threaded legacy service had it.
static BUSY: Mutex<()> = Mutex::const_new(());

#[derive(Clone)]
struct Places {
    config: PathBuf,
    backups: PathBuf,
    zone: Tz,
}

impl Places {
    fn new(state: &AppState) -> Self {
        let set = |name: &str, fallback: &str| {
            std::env::var(name)
                .ok()
                .filter(|v| !v.is_empty())
                .map_or_else(|| PathBuf::from(fallback), PathBuf::from)
        };
        Self {
            config: set("SALFANET_FR_DIR", "/etc/freeradius/3.0"),
            backups: set(
                "SALFANET_FR_BACKUP_DIR",
                "/var/data/salfanet/backups/freeradius",
            ),
            zone: std::env::var("TZ")
                .ok()
                .and_then(|name| name.parse().ok())
                .unwrap_or(state.fallback_timezone),
        }
    }

    fn stamp(&self) -> String {
        Utc::now()
            .with_timezone(&self.zone)
            .format("%Y%m%d-%H%M%S")
            .to_string()
    }

    /// The archive of that name; `None` for anything but a plain backup file name.
    fn archive(&self, name: &str) -> Option<PathBuf> {
        safe_name(name).then(|| self.backups.join(name))
    }
}

fn safe_name(name: &str) -> bool {
    name.strip_suffix(".tar.gz").is_some_and(|stem| {
        stem.starts_with(|c: char| c.is_ascii_alphanumeric())
            && stem
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "_-.".contains(c))
    })
}

struct Ran {
    ok: bool,
    /// Standard error then standard output, trimmed.
    said: String,
    stdout: String,
    missing: bool,
}

/// Runs a program without a shell. Called from blocking code only.
fn run(program: &str, args: &[&str], limit: u64) -> Ran {
    let mut command = Command::new(program);
    command.args(args).kill_on_drop(true);
    let failed = |said: String, missing: bool| Ran {
        ok: false,
        said,
        stdout: String::new(),
        missing,
    };
    let limit = Duration::from_secs(limit);
    match Handle::current().block_on(async { tokio::time::timeout(limit, command.output()).await })
    {
        Err(_) => failed(format!("{program}: timed out"), false),
        Ok(Err(error)) => failed(error.to_string(), error.kind() == ErrorKind::NotFound),
        Ok(Ok(output)) => {
            let stdout = String::from_utf8_lossy(&output.stdout).into_owned();
            let stderr = String::from_utf8_lossy(&output.stderr);
            let mut said = format!("{stderr}\n{stdout}").trim().to_owned();
            if said.is_empty() {
                said = format!("Command failed: {program} {}", args.join(" "));
            }
            Ran {
                ok: output.status.success(),
                said,
                stdout,
                missing: false,
            }
        }
    }
}

fn last_lines(text: &str, count: usize, joined_by: &str) -> String {
    let lines: Vec<&str> = text.split('\n').collect();
    lines[lines.len().saturating_sub(count)..].join(joined_by)
}

struct Listed {
    name: String,
    size: u64,
    created: String,
}

fn list(places: &Places) -> Vec<Listed> {
    let Ok(entries) = fs::read_dir(&places.backups) else {
        return Vec::new();
    };
    let mut found: Vec<Listed> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name().into_string().ok()?;
            if !safe_name(&name) {
                return None;
            }
            let meta = fs::metadata(entry.path()).ok()?;
            let created = DateTime::<Utc>::from(meta.modified().ok()?)
                .format("%Y-%m-%dT%H:%M:%S%.3fZ")
                .to_string();
            Some(Listed {
                name,
                size: meta.len(),
                created,
            })
        })
        .collect();
    found.sort_by_key(|b| std::cmp::Reverse(b.created.clone()));
    found
}

/// Archives the configuration folder as `3.0/...` and returns the file name.
fn create(places: &Places, suffix: &str) -> Result<String, String> {
    let config = &places.config;
    if !config.exists() {
        return Err(format!(
            "Direktori FreeRADIUS tidak ditemukan: {}",
            config.display()
        ));
    }
    let dash = if suffix.is_empty() { "" } else { "-" };
    let name = format!("freeradius-config-{}{dash}{suffix}.tar.gz", places.stamp());
    let failed = |reason: &str| format!("Gagal membuat arsip: {reason}");
    fs::create_dir_all(&places.backups).map_err(|e| failed(&e.to_string()))?;
    let temporary = places.backups.join(format!(".{name}.tmp"));
    let (Some(parent), Some(base), Some(target)) = (
        config.parent().and_then(Path::to_str),
        config.file_name().and_then(|n| n.to_str()),
        temporary.to_str(),
    ) else {
        return Err(failed("path tidak valid"));
    };
    let made = run("tar", &["-czf", target, "-C", parent, base], 60);
    let kept = if made.ok {
        fs::rename(&temporary, places.backups.join(&name)).map_err(|e| e.to_string())
    } else {
        Err(made.said)
    };
    if let Err(reason) = kept {
        let _ = fs::remove_file(&temporary);
        return Err(failed(&reason));
    }
    for old in list(places).into_iter().skip(KEEP) {
        let _ = fs::remove_file(places.backups.join(old.name));
    }
    Ok(name)
}

/// Why an archive is not a FreeRADIUS configuration backup.
fn invalid(archive: &Path) -> Option<&'static str> {
    const UNREADABLE: &str = "File tidak valid atau bukan arsip .tar.gz.";
    let Some(path) = archive.to_str() else {
        return Some(UNREADABLE);
    };
    let listing = run("tar", &["-tzf", path], 60);
    if !listing.ok {
        return Some(UNREADABLE);
    }
    let entries: Vec<&str> = listing.stdout.lines().filter(|l| !l.is_empty()).collect();
    if entries.is_empty() {
        Some("Arsip kosong.")
    } else if entries.len() > 5000 {
        Some("Arsip berisi terlalu banyak file untuk sebuah config FreeRADIUS.")
    } else if entries
        .iter()
        .any(|e| e.starts_with('/') || e.split('/').any(|part| part == ".."))
    {
        Some("Arsip berisi path yang tidak aman.")
    } else if !entries
        .iter()
        .any(|e| *e == "clients.conf" || e.ends_with("/clients.conf"))
    {
        Some("Arsip ini bukan backup config FreeRADIUS (clients.conf tidak ada).")
    } else {
        None
    }
}

/// An unpacked archive, removed when dropped.
struct Unpacked {
    folder: PathBuf,
    /// Where `clients.conf` is: the folder or one below it.
    root: PathBuf,
}

impl Drop for Unpacked {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.folder);
    }
}

fn unpack(archive: &Path) -> Result<Unpacked, String> {
    use std::os::unix::fs::DirBuilderExt as _;
    let folder = std::env::temp_dir().join(format!("fr-restore-{}", uuid::Uuid::new_v4()));
    let failed = |reason: &str| format!("Arsip tidak bisa dibuka: {reason}");
    fs::DirBuilder::new()
        .mode(0o700)
        .create(&folder)
        .map_err(|e| failed(&e.to_string()))?;
    let mut unpacked = Unpacked {
        root: folder.clone(),
        folder,
    };
    let (Some(from), Some(into)) = (archive.to_str(), unpacked.folder.to_str()) else {
        return Err(failed("path tidak valid"));
    };
    let args = [
        "-xzf",
        from,
        "-C",
        into,
        "--no-same-owner",
        "--no-same-permissions",
    ];
    let opened = run("tar", &args, 60);
    if !opened.ok {
        return Err(failed(&opened.said));
    }
    if !unpacked.folder.join("clients.conf").exists() {
        unpacked.root = fs::read_dir(&unpacked.folder)
            .map_err(|e| failed(&e.to_string()))?
            .filter_map(Result::ok)
            .filter(|e| e.file_type().is_ok_and(|kind| kind.is_dir()))
            .map(|e| e.path())
            .find(|path| path.join("clients.conf").exists())
            .ok_or("Arsip ini bukan backup config FreeRADIUS (clients.conf tidak ada).")?;
    }
    Ok(unpacked)
}

/// The value of the first `key = value` line.
fn setting<'a>(content: &'a str, key: &str) -> Option<(usize, &'a str, &'a str)> {
    let blank = [' ', '\t'];
    content.split('\n').enumerate().find_map(|(number, line)| {
        let rest = line.trim_start_matches(blank).strip_prefix(key)?;
        let value = rest.trim_start_matches(blank).strip_prefix('=')?;
        let value = value.trim_start_matches(blank);
        (!value.is_empty() && !value.contains('\r'))
            .then(|| (number, &line[..line.len() - value.len()], value.trim()))
    })
}

/// Puts this server's own values into the restored file.
fn keep_local(
    mut content: String,
    current: &str,
    keys: &[&str],
    file: &str,
    log: &mut Vec<String>,
) -> String {
    for key in keys {
        let Some((_, _, local)) = setting(current, key) else {
            continue;
        };
        let Some((number, lead, theirs)) = setting(&content, key) else {
            continue;
        };
        if theirs == local {
            continue;
        }
        let line = format!("{lead}{local}");
        let mut lines: Vec<&str> = content.split('\n').collect();
        lines[number] = &line;
        content = lines.join("\n");
        log.push(format!("  {file}: {key} dipertahankan dari server ini"));
    }
    content
}

/// `path.resolve` without touching the disk.
fn resolved(base: &Path, target: &Path) -> PathBuf {
    let mut out = base.to_path_buf();
    for part in target.components() {
        match part {
            Component::RootDir => out = PathBuf::from("/"),
            Component::ParentDir => {
                out.pop();
            }
            Component::Normal(name) => out.push(name),
            Component::CurDir | Component::Prefix(_) => {}
        }
    }
    out
}

/// Copies the known files from an unpacked archive into the configuration folder and says how many went.
fn copy(from: &Path, places: &Places, keep: bool, log: &mut Vec<String>) -> std::io::Result<usize> {
    let real_root = from.canonicalize()?;
    let mut restored = 0;
    for file in FILES {
        let (source, target) = (from.join(file), places.config.join(file));
        let Ok(meta) = source.symlink_metadata() else {
            log.push(format!("  lewati (tidak ada di backup): {file}"));
            continue;
        };
        // A folder of the archive that is a link would lead the read outside it.
        let inside = source
            .parent()
            .and_then(|p| p.canonicalize().ok())
            .is_some_and(|p| p.starts_with(&real_root));
        let folder = target.parent().unwrap_or(&places.config);
        fs::create_dir_all(folder)?;
        // Removed before writing: a link at the target would make the copy go through to where it points.
        let remove = || match fs::remove_file(&target) {
            Err(e) if e.kind() != ErrorKind::NotFound => Err(e),
            _ => Ok(()),
        };
        if inside && meta.is_symlink() {
            let link = fs::read_link(&source)?;
            let leads = resolved(folder, &link);
            if !leads.starts_with(&places.config) || leads == places.config {
                log.push(format!(
                    "  lewati (symlink keluar dari {}): {file} \u{2192} {}",
                    places.config.display(),
                    link.display()
                ));
                continue;
            }
            remove()?;
            std::os::unix::fs::symlink(&link, &target)?;
            log.push(format!("\u{2714} {file} \u{2192} {}", link.display()));
        } else if inside && meta.is_file() {
            let local = LOCAL
                .iter()
                .find(|(name, _)| *name == file)
                .filter(|_| keep && target.symlink_metadata().is_ok_and(|m| !m.is_symlink()));
            if let Some((_, keys)) = local {
                let content = String::from_utf8_lossy(&fs::read(&source)?).into_owned();
                let current = String::from_utf8_lossy(&fs::read(&target)?).into_owned();
                let content = keep_local(content, &current, keys, file, log);
                remove()?;
                fs::write(&target, content)?;
            } else {
                remove()?;
                fs::copy(&source, &target)?;
            }
            log.push(format!("\u{2714} {file}"));
        } else {
            log.push(format!("  lewati (bukan file): {file}"));
            continue;
        }
        restored += 1;
    }
    Ok(restored)
}

/// `freeradius -C`: nothing when the configuration loads, else the end of its output.
fn check() -> Option<String> {
    for program in ["freeradius", "radiusd"] {
        let ran = run(program, &["-Cxm", "-lstdout"], 30);
        if ran.ok {
            return None;
        }
        if !ran.missing {
            return Some(last_lines(&ran.said, 12, "\n"));
        }
    }
    Some("Program freeradius tidak ditemukan, config tidak bisa diperiksa.".to_owned())
}

/// Not fatal: files left to root can still be read by FreeRADIUS.
fn own(places: &Places) {
    if let Some(folder) = places.config.to_str() {
        run("chown", &["-R", "freerad:freerad", folder], 30);
    }
}

fn restart(log: &mut Vec<String>) {
    // A reload leaves `clients.conf` and the sites as they were.
    let restarted = run("systemctl", &["restart", "freeradius"], 30);
    let failed = if restarted.ok {
        let state = run("systemctl", &["is-active", "freeradius"], 10);
        if state.ok {
            let state = state.stdout.trim();
            log.push(if state == "active" {
                "\u{2714} FreeRADIUS di-restart".to_owned()
            } else {
                format!("\u{26a0} FreeRADIUS berstatus {state} setelah restart")
            });
            return;
        }
        state.said
    } else {
        restarted.said
    };
    log.push(format!(
        "\u{26a0} Restart FreeRADIUS gagal: {}",
        last_lines(&failed, 3, " ")
    ));
}

struct Restored {
    ok: bool,
    restored: usize,
    log: Vec<String>,
    error: Option<String>,
    safety: Option<String>,
}

impl Restored {
    fn body(self) -> Value {
        let mut body =
            json!({ "success": self.ok, "restored": self.restored, "log": self.log.join("\n") });
        if let Some(error) = self.error {
            body["error"] = json!(error);
        }
        if let Some(safety) = self.safety {
            body["safetyBackup"] = json!(safety);
        }
        body
    }
}

fn restore(places: &Places, file: &str, keep: bool) -> Restored {
    let mut done = Restored {
        ok: false,
        restored: 0,
        log: Vec::new(),
        error: None,
        safety: None,
    };
    let Some(archive) = places.archive(file).filter(|p| p.exists()) else {
        done.error = Some("File backup tidak ditemukan.".to_owned());
        return done;
    };
    if let Some(reason) = invalid(&archive) {
        done.log.push(format!("\u{2718} {reason}"));
        done.error = Some(reason.to_owned());
        return done;
    }
    let mut attempt = || -> Result<(), String> {
        let unpacked = unpack(&archive)?;
        done.log.push("\u{2714} Arsip dibuka".to_owned());
        let safety = create(places, "sebelum-restore")?;
        done.safety = Some(safety.clone());
        done.log
            .push(format!("\u{2714} Config saat ini disimpan dulu: {safety}"));
        let copied = copy(&unpacked.root, places, keep, &mut done.log);
        own(places);
        let problem = match &copied {
            Ok(_) => check(),
            Err(error) => Some(error.to_string()),
        };
        let Some(problem) = problem else {
            done.restored = copied.unwrap_or_default();
            done.log
                .push("\u{2714} Config lolos pemeriksaan freeradius -C".to_owned());
            restart(&mut done.log);
            done.ok = true;
            return Ok(());
        };
        done.log
            .push("\u{2718} Config hasil restore ditolak FreeRADIUS:".to_owned());
        done.log.push(problem);
        let back = unpack(&places.backups.join(&safety))?;
        copy(&back.root, places, false, &mut Vec::new()).map_err(|e| e.to_string())?;
        own(places);
        done.log.push(
            "\u{21ba} Config sebelumnya dikembalikan. FreeRADIUS tidak di-restart.".to_owned(),
        );
        done.error = Some("Config hasil restore tidak valid, dibatalkan.".to_owned());
        Ok(())
    };
    if let Err(message) = attempt() {
        done.log.push(format!("\u{2718} ERROR: {message}"));
        done.error = Some(message);
    }
    done
}

/// A backup and the log the page shows for it.
fn back_up(places: &Places) -> (Option<String>, String) {
    let mut lines = vec![
        "=== FreeRADIUS Backup ===".to_owned(),
        format!(
            "Waktu: {}",
            Utc::now()
                .with_timezone(&places.zone)
                .format("%-d/%-m/%Y, %H.%M.%S")
        ),
        format!("Sumber: {}", places.config.display()),
        format!("Tujuan: {}", places.backups.display()),
        String::new(),
    ];
    let made = create(places, "").and_then(|name| {
        let size = fs::metadata(places.backups.join(&name))
            .map_err(|e| e.to_string())?
            .len();
        Ok((name, size))
    });
    let file = match made {
        Ok((name, size)) => {
            #[allow(clippy::cast_precision_loss)] // archives of a configuration folder are small
            let kilobytes = size as f64 / 1024.0;
            lines.extend([
                "\u{2714} Backup selesai".to_owned(),
                format!("\u{2714} Ukuran: {kilobytes:.1} KB"),
                String::new(),
                format!("BACKUP_FILE: {name}"),
            ]);
            Some(name)
        }
        Err(message) => {
            lines.push(format!("\u{2718} ERROR: {message}"));
            None
        }
    };
    let log = lines.join("\n");
    // The page also gets the log in the response.
    let _ = fs::write(LOG_FILE, &log);
    (file, log)
}

/// Runs file and program work off the async threads, one request at a time.
async fn alone<T: Send + 'static>(
    work: impl FnOnce() -> T + Send + 'static,
) -> Result<T, ApiError> {
    // The turn goes with the work: a request that is given up does not let the next one in too early.
    let turn = BUSY.lock().await;
    let work = move || {
        let _turn = turn;
        work()
    };
    tokio::task::spawn_blocking(work).await.map_err(|error| {
        tracing::error!(%error, "FreeRADIUS backup task failed");
        ApiError::Failed("Internal server error")
    })
}

fn refused(status: StatusCode, body: Value) -> Response {
    (status, Json(body)).into_response()
}

/// `settings.view` or `settings.edit`, and for all but the list a super admin.
async fn allowed(
    state: &AppState,
    headers: &HeaderMap,
    permission: &str,
) -> Result<bool, ApiError> {
    let (admin, _) = require_admin(state, headers, &[permission]).await?;
    Ok(admin.role == "SUPER_ADMIN")
}

pub async fn show(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require_admin(&state, &headers, &["settings.view"]).await?;
    let places = Places::new(&state);
    let (log, backups) = alone(move || {
        let backups: Vec<Value> = list(&places)
            .into_iter()
            .map(|b| json!({ "name": b.name, "size": b.size, "createdAt": b.created }))
            .collect();
        (fs::read_to_string(LOG_FILE).unwrap_or_default(), backups)
    })
    .await?;
    Ok(Json(json!({ "log": log, "backups": backups })))
}

pub async fn make(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    if !allowed(&state, &headers, "settings.edit").await? {
        let error = json!({ "error": "Hanya Super Admin yang bisa membuat backup FreeRADIUS." });
        return Ok(refused(StatusCode::FORBIDDEN, error));
    }
    let places = Places::new(&state);
    let (file, log) = alone(move || back_up(&places)).await?;
    let mut body = json!({ "started": true, "success": file.is_some() });
    let status = if let Some(file) = file {
        body["file"] = json!(file);
        StatusCode::OK
    } else {
        StatusCode::INTERNAL_SERVER_ERROR
    };
    body["log"] = json!(log);
    Ok((status, Json(body)).into_response())
}

pub async fn download(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(query): RawQuery,
) -> Result<Response, ApiError> {
    if !allowed(&state, &headers, "settings.view").await? {
        return Ok(refused(
            StatusCode::FORBIDDEN,
            json!({ "error": "Forbidden" }),
        ));
    }
    let file = Params::parse(query.as_deref())
        .get("file")
        .unwrap_or_default()
        .to_owned();
    let Some(path) = Places::new(&state).archive(&file) else {
        let error = json!({ "error": "Invalid filename" });
        return Ok(refused(StatusCode::BAD_REQUEST, error));
    };
    let Ok(bytes) = tokio::fs::read(path).await else {
        let error = json!({ "error": "File not found" });
        return Ok(refused(StatusCode::NOT_FOUND, error));
    };
    let headers = [
        (header::CONTENT_TYPE, "application/gzip".to_owned()),
        (
            header::CONTENT_DISPOSITION,
            format!("attachment; filename=\"{file}\""),
        ),
    ];
    Ok((headers, bytes).into_response())
}

pub async fn put_back(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let failed = |error: &str| json!({ "success": false, "error": error });
    if !allowed(&state, &headers, "settings.edit").await? {
        let error = failed("Hanya Super Admin yang bisa me-restore FreeRADIUS.");
        return Ok(refused(StatusCode::FORBIDDEN, error));
    }
    let body = serde_json::from_slice::<Value>(&bytes).unwrap_or_default();
    let Some(file) = body
        .get("file")
        .and_then(Value::as_str)
        .filter(|f| safe_name(f))
        .map(str::to_owned)
    else {
        return Ok(refused(
            StatusCode::BAD_REQUEST,
            failed("Nama file tidak valid."),
        ));
    };
    let keep = body.get("keepLocal") != Some(&Value::Bool(false));
    let places = Places::new(&state);
    let name = file.clone();
    let done = alone(move || restore(&places, &name, keep)).await?;
    tracing::info!(file, ok = done.ok, "FreeRADIUS configuration restore");
    let status = if done.ok {
        StatusCode::OK
    } else {
        StatusCode::BAD_REQUEST
    };
    Ok(refused(status, done.body()))
}

/// The file name an uploaded archive is kept under, without the time.
fn kept_name(original: &str) -> String {
    let lower = original.to_ascii_lowercase();
    let stem = lower
        .strip_suffix(".tar.gz")
        .map_or(original, |s| &original[..s.len()]);
    let cleaned: String = stem
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || "_-.".contains(c) {
                c
            } else {
                '_'
            }
        })
        .skip_while(|c| !c.is_ascii_alphanumeric())
        .take(80)
        .collect();
    if cleaned.is_empty() {
        "backup".to_owned()
    } else {
        cleaned
    }
}

pub async fn upload(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Response, ApiError> {
    let failed = |error: &str| json!({ "error": error });
    if !allowed(&state, &headers, "settings.edit").await? {
        let error = failed("Hanya Super Admin yang bisa mengunggah backup FreeRADIUS.");
        return Ok(refused(StatusCode::FORBIDDEN, error));
    }
    let mut file = None;
    if let Ok(mut form) = form {
        while let Ok(Some(field)) = form.next_field().await {
            if field.name() != Some("file") {
                continue;
            }
            let name = field.file_name().map(str::to_owned);
            if let (Some(name), Ok(bytes)) = (name, field.bytes().await) {
                file = Some((name, bytes));
            }
            break;
        }
    }
    let bad = |error: &str| Ok(refused(StatusCode::BAD_REQUEST, failed(error)));
    let Some((name, bytes)) = file.filter(|(_, bytes)| !bytes.is_empty()) else {
        return bad("File belum dipilih.");
    };
    if !name.to_ascii_lowercase().ends_with(".tar.gz") {
        return bad("File harus berekstensi .tar.gz.");
    }
    if bytes.len() > MAX_UPLOAD {
        return bad("File terlalu besar (maks 10 MB).");
    }
    let places = Places::new(&state);
    let saved = alone(move || {
        let saved = format!("{}_upload-{}.tar.gz", kept_name(&name), places.stamp());
        let target = places.backups.join(&saved);
        fs::create_dir_all(&places.backups)
            .and_then(|()| fs::write(&target, &bytes))
            .map_err(|error| {
                tracing::warn!(%error, "uploaded backup not written");
                "Gagal menyimpan file."
            })?;
        match invalid(&target) {
            None => Ok(saved),
            Some(reason) => {
                let _ = fs::remove_file(&target);
                Err(reason)
            }
        }
    })
    .await?;
    match saved {
        Ok(saved) => Ok(Json(json!({ "success": true, "savedAs": saved })).into_response()),
        Err(reason) => bad(reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_and_settings_are_read_like_the_legacy_service() {
        assert!(safe_name("a.tar.gz"));
        assert!(!safe_name("../a.tar.gz"));
        assert!(!safe_name(".a.tar.gz"));
        assert!(!safe_name("a.zip"));
        assert_eq!(kept_name("__dari server lain.TAR.GZ"), "dari_server_lain");
        assert_eq!(kept_name("....tar.gz"), "backup");
        let mut log = Vec::new();
        let kept = keep_local(
            "sql {\n\tserver = \"lain\"\n}".to_owned(),
            "  server   = \"sini\"",
            &["server", "port"],
            "mods-available/sql",
            &mut log,
        );
        assert_eq!(kept, "sql {\n\tserver = \"sini\"\n}");
        assert_eq!(log.len(), 1);
        assert_eq!(
            resolved(Path::new("/etc/fr/mods-enabled"), Path::new("../../passwd")),
            Path::new("/etc/passwd")
        );
    }
}

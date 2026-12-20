//! `GET /api/public/apk-releases` and the APK reading behind it
//! (`services/apk-release.service.ts`, `services/apk-meta.ts`).
//!
//! Only the upload source is served. When the GitHub source is switched on,
//! the legacy route asks GitHub first and falls back to the uploaded APK when
//! GitHub cannot be reached; this one always takes the fallback.

use std::{
    collections::HashMap,
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::{Mutex, OnceLock},
    time::UNIX_EPOCH,
};

use axum::{Json, http::StatusCode, response::IntoResponse, response::Response};
use chrono::{DateTime, SecondsFormat, Utc};
use serde::Deserialize;
use serde_json::{Map, Value, json};
use sha2::{Digest, Sha256};

const TARGETS: [(&str, &str); 5] = [
    ("customer", "salfanet-customer.apk"),
    ("admin", "salfanet-admin.apk"),
    ("collector", "salfanet-collector.apk"),
    ("agent", "salfanet-agent.apk"),
    ("technician", "salfanet-technician.apk"),
];

/// Read cap for the manifest inside the archive.
const MANIFEST_MAX: u64 = 16 * 1024 * 1024;

// android:versionCode / android:versionName resource ids.
const ATTR_VERSION_CODE: u32 = 0x0101_021b;
const ATTR_VERSION_NAME: u32 = 0x0101_021c;

#[derive(Debug, PartialEq, Eq, Clone)]
pub struct Meta {
    pub version_code: i64,
    pub version_name: Option<String>,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}

/// `AndroidManifest.xml` out of the APK (a ZIP archive).
fn manifest_bytes(apk: &[u8]) -> Option<Vec<u8>> {
    let first = apk.len().checked_sub(22)?;
    let last = first.saturating_sub(0xffff);
    let eocd = (last..=first)
        .rev()
        .find(|&p| u32_at(apk, p) == Some(0x0605_4b50))?;
    let entries = usize::from(u16_at(apk, eocd + 10)?);
    let mut at = usize::try_from(u32_at(apk, eocd + 16)?).ok()?;
    for _ in 0..entries {
        if u32_at(apk, at)? != 0x0201_4b50 {
            return None;
        }
        let method = u16_at(apk, at + 10)?;
        let compressed = usize::try_from(u32_at(apk, at + 20)?).ok()?;
        let name_len = usize::from(u16_at(apk, at + 28)?);
        let extra_len = usize::from(u16_at(apk, at + 30)?);
        let comment_len = usize::from(u16_at(apk, at + 32)?);
        let local = usize::try_from(u32_at(apk, at + 42)?).ok()?;
        let name = apk.get(at + 46..at + 46 + name_len)?;
        if name == b"AndroidManifest.xml" {
            if u32_at(apk, local)? != 0x0403_4b50 {
                return None;
            }
            let data = local
                + 30
                + usize::from(u16_at(apk, local + 26)?)
                + usize::from(u16_at(apk, local + 28)?);
            let raw = apk.get(data..data.checked_add(compressed)?)?;
            return match method {
                0 => Some(raw.to_vec()),
                8 => {
                    let mut out = Vec::new();
                    flate2::read::DeflateDecoder::new(raw)
                        .take(MANIFEST_MAX)
                        .read_to_end(&mut out)
                        .ok()?;
                    Some(out)
                }
                _ => None,
            };
        }
        at += 46 + name_len + extra_len + comment_len;
    }
    None
}

fn string_pool(b: &[u8], chunk: usize) -> Option<Vec<String>> {
    let count = usize::try_from(u32_at(b, chunk + 8)?).ok()?;
    let utf8 = u32_at(b, chunk + 16)? & 0x100 != 0;
    let strings_start = chunk + usize::try_from(u32_at(b, chunk + 20)?).ok()?;
    let offsets = chunk + usize::from(u16_at(b, chunk + 2)?);
    let mut out = Vec::new();
    for i in 0..count.min(1 << 20) {
        let mut p = strings_start + usize::try_from(u32_at(b, offsets + i * 4)?).ok()?;
        if utf8 {
            // Character count, then byte count; each one or two bytes.
            p += if *b.get(p)? & 0x80 != 0 { 2 } else { 1 };
            let mut len = usize::from(*b.get(p)?);
            if len & 0x80 != 0 {
                len = ((len & 0x7f) << 8) | usize::from(*b.get(p + 1)?);
                p += 2;
            } else {
                p += 1;
            }
            out.push(String::from_utf8_lossy(b.get(p..p + len)?).into_owned());
        } else {
            let mut len = usize::from(u16_at(b, p)?);
            if len & 0x8000 != 0 {
                len = ((len & 0x7fff) << 16) | usize::from(u16_at(b, p + 2)?);
                p += 4;
            } else {
                p += 2;
            }
            let units: Vec<u16> = b
                .get(p..p + len * 2)?
                .as_chunks::<2>()
                .0
                .iter()
                .map(|c| u16::from_le_bytes(*c))
                .collect();
            out.push(String::from_utf16_lossy(&units));
        }
    }
    Some(out)
}

/// The `<manifest>` element's package, versionCode and versionName from
/// compiled (binary) XML.
fn parse_manifest(b: &[u8]) -> Option<Meta> {
    if u16_at(b, 0)? != 0x0003 {
        return None;
    }
    let mut strings: Vec<String> = Vec::new();
    let mut res_ids: Vec<u32> = Vec::new();
    let mut off = usize::from(u16_at(b, 2)?);
    while off + 8 <= b.len() {
        let kind = u16_at(b, off)?;
        let header = usize::from(u16_at(b, off + 2)?);
        let size = usize::try_from(u32_at(b, off + 4)?).ok()?;
        if size < 8 {
            return None;
        }
        match kind {
            0x0001 => strings = string_pool(b, off)?,
            0x0180 => {
                res_ids = (off + header..off + size)
                    .step_by(4)
                    .map_while(|p| u32_at(b, p))
                    .collect();
            }
            0x0102 => {
                let attr_start = off + header + usize::from(u16_at(b, off + 24)?);
                let attr_size = usize::from(u16_at(b, off + 26)?);
                let attr_count = usize::from(u16_at(b, off + 28)?);
                let mut package = String::new();
                let mut code: Option<i64> = None;
                let mut name: Option<String> = None;
                for i in 0..attr_count {
                    let a = attr_start + i * attr_size;
                    let name_idx = usize::try_from(u32_at(b, a + 4)?).ok()?;
                    let raw = u32_at(b, a + 8)?;
                    let data_type = *b.get(a + 15)?;
                    let data = u32_at(b, a + 16)?;
                    let attr = strings.get(name_idx).map_or("", String::as_str);
                    let res_id = res_ids.get(name_idx).copied();
                    let text = if raw != 0xffff_ffff {
                        strings.get(usize::try_from(raw).ok()?).cloned()
                    } else if data_type == 0x03 {
                        strings.get(usize::try_from(data).ok()?).cloned()
                    } else {
                        None
                    };
                    if attr == "package" {
                        package = text.unwrap_or_default();
                    } else if attr == "versionCode" || res_id == Some(ATTR_VERSION_CODE) {
                        code = if data_type == 0x03 {
                            text.and_then(|t| t.trim().parse().ok())
                        } else {
                            Some(i64::from(data))
                        };
                    } else if attr == "versionName" || res_id == Some(ATTR_VERSION_NAME) {
                        name = text;
                    }
                }
                if package.is_empty() {
                    return None;
                }
                return Some(Meta {
                    version_code: code?,
                    version_name: name,
                });
            }
            _ => {}
        }
        off += size;
    }
    None
}

/// Version of an APK, or `None` when it is not a readable one.
pub fn read_meta(apk: &[u8]) -> Option<Meta> {
    parse_manifest(&manifest_bytes(apk)?)
}

type MetaCache = Mutex<HashMap<String, (String, Option<Meta>)>>;

/// Reading the APK means loading the whole file; keep the result until it changes.
fn cached_meta(path: &Path, size: u64, mtime_ms: f64) -> Option<Meta> {
    static CACHE: OnceLock<MetaCache> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let id = path.to_string_lossy().into_owned();
    let key = format!("{size}:{mtime_ms}");
    if let Ok(map) = cache.lock()
        && let Some((k, meta)) = map.get(&id)
        && *k == key
    {
        return meta.clone();
    }
    let meta = fs::read(path).ok().and_then(|bytes| read_meta(&bytes));
    if let Ok(mut map) = cache.lock() {
        map.insert(id, (key, meta.clone()));
    }
    meta
}

#[derive(Deserialize)]
struct Entry {
    sha256: String,
    size: u64,
    #[serde(rename = "uploadedAt")]
    uploaded_at: String,
    note: Option<String>,
    #[serde(rename = "minVersionCode")]
    min_version_code: Option<i64>,
}

fn data_dir() -> PathBuf {
    std::env::var("SALFANET_APK_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .map_or_else(|| PathBuf::from("/var/data/salfanet/apk"), PathBuf::from)
}

fn downloads_dir() -> PathBuf {
    let app = std::env::var("SALFANET_APP_DIR")
        .ok()
        .filter(|v| !v.is_empty())
        .unwrap_or_else(|| "/var/www/salfanet-radius".to_owned());
    PathBuf::from(app).join("frontend/public/downloads")
}

fn read_manifest(dir: &Path) -> HashMap<String, Entry> {
    fs::read(dir.join("releases.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// What `/api/public/apk-releases` says about one target.
fn release(target: &str, file: &str, downloads: &Path, manifest: &HashMap<String, Entry>) -> Value {
    let path = downloads.join(file);
    let Ok(st) = fs::metadata(&path) else {
        return json!({ "available": false });
    };
    let mtime = st.modified().ok();
    let mtime_ms = mtime
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0.0, |d| d.as_secs_f64() * 1000.0);
    let entry = manifest.get(target).filter(|e| e.size == st.len());
    let version: String = entry.map_or_else(
        || {
            let digest = Sha256::digest(format!("{}:{mtime_ms}", st.len()));
            digest.iter().take(6).map(|b| format!("{b:02x}")).collect()
        },
        |e| e.sha256.chars().take(12).collect(),
    );
    let updated_at = entry.map_or_else(
        || mtime.map(|t| DateTime::<Utc>::from(t).to_rfc3339_opts(SecondsFormat::Millis, true)),
        |e| Some(e.uploaded_at.clone()),
    );
    let meta = cached_meta(&path, st.len(), mtime_ms);
    let mut out = Map::new();
    out.insert("available".into(), json!(true));
    out.insert(
        "url".into(),
        json!(format!("/downloads/{file}?v={version}")),
    );
    out.insert("size".into(), json!(st.len()));
    if let Some(at) = updated_at {
        out.insert("updatedAt".into(), json!(at));
    }
    if let Some(meta) = meta {
        out.insert("versionCode".into(), json!(meta.version_code));
        if let Some(name) = meta.version_name {
            out.insert("versionName".into(), json!(name));
        }
    }
    if let Some(min) = entry.and_then(|e| e.min_version_code) {
        out.insert("minVersionCode".into(), json!(min));
    }
    if let Some(note) = entry
        .and_then(|e| e.note.as_deref())
        .filter(|n| !n.is_empty())
    {
        out.insert("note".into(), json!(note));
    }
    Value::Object(out)
}

fn releases(downloads: &Path, data: &Path) -> Value {
    let manifest = read_manifest(data);
    let mut map = Map::new();
    for (target, file) in TARGETS {
        map.insert(
            target.to_owned(),
            release(target, file, downloads, &manifest),
        );
    }
    json!({ "success": true, "releases": map, "source": "upload" })
}

/// `GET /api/public/apk-releases`
pub async fn apk_releases() -> Response {
    match tokio::task::spawn_blocking(|| releases(&downloads_dir(), &data_dir())).await {
        Ok(body) => Json(body).into_response(),
        Err(error) => {
            tracing::error!(%error, "apk releases failed");
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": "Internal server error" })),
            )
                .into_response()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::DeflateEncoder};
    use std::io::Write;

    fn le16(v: u16) -> [u8; 2] {
        v.to_le_bytes()
    }
    fn le32(v: u32) -> [u8; 4] {
        v.to_le_bytes()
    }

    /// Binary XML for `<manifest package="com.x" versionCode=N versionName="V">`,
    /// with the version attributes known only by resource id, as aapt writes them.
    fn axml(code: u32, name: &str) -> Vec<u8> {
        let strings = ["package", "versionCode", "versionName", "com.x", name];
        let mut pool_data = Vec::new();
        let mut offsets = Vec::new();
        for s in strings {
            offsets.push(u32::try_from(pool_data.len()).unwrap_or(0));
            pool_data.extend_from_slice(&le16(u16::try_from(s.len()).unwrap_or(0)));
            for u in s.encode_utf16() {
                pool_data.extend_from_slice(&le16(u));
            }
            pool_data.extend_from_slice(&le16(0));
        }
        let header = 28usize;
        let offs_len = offsets.len() * 4;
        let pool_size = header + offs_len + pool_data.len();
        let mut pool = Vec::new();
        pool.extend_from_slice(&le16(0x0001));
        pool.extend_from_slice(&le16(28));
        pool.extend_from_slice(&le32(u32::try_from(pool_size).unwrap_or(0)));
        pool.extend_from_slice(&le32(u32::try_from(strings.len()).unwrap_or(0)));
        pool.extend_from_slice(&le32(0));
        pool.extend_from_slice(&le32(0)); // UTF-16
        pool.extend_from_slice(&le32(u32::try_from(header + offs_len).unwrap_or(0)));
        pool.extend_from_slice(&le32(0));
        for o in &offsets {
            pool.extend_from_slice(&le32(*o));
        }
        pool.extend_from_slice(&pool_data);
        // resource map: package=0, versionCode, versionName by id
        let mut res = Vec::new();
        res.extend_from_slice(&le16(0x0180));
        res.extend_from_slice(&le16(8));
        res.extend_from_slice(&le32(8 + 12));
        res.extend_from_slice(&le32(0));
        res.extend_from_slice(&le32(ATTR_VERSION_CODE));
        res.extend_from_slice(&le32(ATTR_VERSION_NAME));
        // start element with 3 attributes
        let attr = |name: u32, raw: u32, ty: u8, data: u32| {
            let mut a = Vec::new();
            a.extend_from_slice(&le32(0));
            a.extend_from_slice(&le32(name));
            a.extend_from_slice(&le32(raw));
            a.extend_from_slice(&le16(8));
            a.push(0);
            a.push(ty);
            a.extend_from_slice(&le32(data));
            a
        };
        let mut attrs = Vec::new();
        attrs.extend(attr(0, 3, 0x03, 3));
        attrs.extend(attr(1, 0xffff_ffff, 0x10, code));
        attrs.extend(attr(2, 4, 0x03, 4));
        let mut el = Vec::new();
        el.extend_from_slice(&le16(0x0102));
        el.extend_from_slice(&le16(16));
        el.extend_from_slice(&le32(u32::try_from(36 + attrs.len()).unwrap_or(0)));
        el.extend_from_slice(&le32(0));
        el.extend_from_slice(&le32(0xffff_ffff));
        el.extend_from_slice(&le32(0xffff_ffff));
        el.extend_from_slice(&le32(0xffff_ffff));
        // attributeStart(2) attributeSize(2) attributeCount(2) ... = 20 bytes after the 16 header
        el.extend_from_slice(&le16(20));
        el.extend_from_slice(&le16(20));
        el.extend_from_slice(&le16(3));
        el.extend_from_slice(&le16(0));
        el.extend_from_slice(&le16(0));
        el.extend_from_slice(&le16(0));
        el.extend_from_slice(&attrs);
        let mut out = Vec::new();
        out.extend_from_slice(&le16(0x0003));
        out.extend_from_slice(&le16(8));
        out.extend_from_slice(&le32(
            u32::try_from(8 + pool.len() + res.len() + el.len()).unwrap_or(0),
        ));
        out.extend_from_slice(&pool);
        out.extend_from_slice(&res);
        out.extend_from_slice(&el);
        out
    }

    fn zip(name: &str, data: &[u8], deflate: bool) -> Vec<u8> {
        let stored: Vec<u8> = if deflate {
            let mut e = DeflateEncoder::new(Vec::new(), Compression::default());
            e.write_all(data).unwrap_or(());
            e.finish().unwrap_or_default()
        } else {
            data.to_vec()
        };
        let method = if deflate { 8u16 } else { 0 };
        let mut out = Vec::new();
        out.extend_from_slice(&le32(0x0403_4b50));
        out.extend_from_slice(&[20, 0, 0, 0]);
        out.extend_from_slice(&le16(method));
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&le32(u32::try_from(stored.len()).unwrap_or(0)));
        out.extend_from_slice(&le32(u32::try_from(data.len()).unwrap_or(0)));
        out.extend_from_slice(&le16(u16::try_from(name.len()).unwrap_or(0)));
        out.extend_from_slice(&le16(0));
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(&stored);
        let cd = out.len();
        out.extend_from_slice(&le32(0x0201_4b50));
        out.extend_from_slice(&[20, 0, 20, 0, 0, 0]);
        out.extend_from_slice(&le16(method));
        out.extend_from_slice(&[0; 8]);
        out.extend_from_slice(&le32(u32::try_from(stored.len()).unwrap_or(0)));
        out.extend_from_slice(&le32(u32::try_from(data.len()).unwrap_or(0)));
        out.extend_from_slice(&le16(u16::try_from(name.len()).unwrap_or(0)));
        out.extend_from_slice(&[0; 12]);
        out.extend_from_slice(&le32(0));
        out.extend_from_slice(name.as_bytes());
        let cd_len = out.len() - cd;
        out.extend_from_slice(&le32(0x0605_4b50));
        out.extend_from_slice(&[0; 4]);
        out.extend_from_slice(&le16(1));
        out.extend_from_slice(&le16(1));
        out.extend_from_slice(&le32(u32::try_from(cd_len).unwrap_or(0)));
        out.extend_from_slice(&le32(u32::try_from(cd).unwrap_or(0)));
        out.extend_from_slice(&le16(0));
        out
    }

    #[test]
    fn reads_version_from_a_deflated_and_a_stored_manifest() {
        let xml = axml(42, "1.2.3");
        for deflate in [true, false] {
            let apk = zip("AndroidManifest.xml", &xml, deflate);
            assert_eq!(
                read_meta(&apk),
                Some(Meta {
                    version_code: 42,
                    version_name: Some("1.2.3".to_owned())
                })
            );
        }
    }

    #[test]
    fn a_file_that_is_not_an_apk_has_no_version() {
        assert_eq!(read_meta(b"hello"), None);
        assert_eq!(read_meta(&zip("other.txt", b"x", false)), None);
        assert_eq!(read_meta(&[]), None);
    }

    #[test]
    fn lists_every_target_and_marks_missing_files() {
        let dir = std::env::temp_dir().join(format!("apk-test-{}", std::process::id()));
        let downloads = dir.join("d");
        let data = dir.join("data");
        fs::create_dir_all(&downloads).unwrap_or(());
        fs::create_dir_all(&data).unwrap_or(());
        let apk = zip("AndroidManifest.xml", &axml(7, "0.7"), true);
        fs::write(downloads.join("salfanet-admin.apk"), &apk).unwrap_or(());
        let body = serde_json::to_string(&json!({ "admin": {
            "sha256": "abcdef0123456789ff", "size": apk.len(),
            "uploadedAt": "2026-01-02T03:04:05.000Z", "note": "uji", "minVersionCode": 5 } }))
        .unwrap_or_default();
        fs::write(data.join("releases.json"), body).unwrap_or(());
        let out = releases(&downloads, &data);
        assert_eq!(out["source"], "upload");
        assert_eq!(out["releases"]["customer"], json!({ "available": false }));
        assert_eq!(
            out["releases"]["admin"],
            json!({
                "available": true,
                "url": "/downloads/salfanet-admin.apk?v=abcdef012345",
                "size": apk.len(),
                "updatedAt": "2026-01-02T03:04:05.000Z",
                "versionCode": 7,
                "versionName": "0.7",
                "minVersionCode": 5,
                "note": "uji"
            })
        );
        fs::remove_dir_all(&dir).unwrap_or(());
    }
}

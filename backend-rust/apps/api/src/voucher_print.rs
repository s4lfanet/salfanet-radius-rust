//! Voucher print templates (`/api/voucher-templates`) and `POST /api/hotspot/voucher/print-html`, which fills one in.
//! The templates keep the Smarty-style marks of `lib/utils/templateRenderer.ts`.

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode},
};
use salfanet_domain::json;
use serde::Serialize;
use serde_json::{Value, json};
use sqlx::{FromRow, MySqlPool, QueryBuilder};

use crate::{
    AppState,
    admin::require,
    body::{Body, truthy},
    collector_pay::text,
    collector_setoran::now_ms,
    error::ApiError,
    pppoe_update::{given, shown},
};

/// `VOUCHER_TEMPLATE_PRESETS`, written out as JSON.
const PRESETS: &str = include_str!("voucher_presets.json");

#[derive(Serialize, FromRow)]
#[serde(rename_all = "camelCase")]
#[sqlx(rename_all = "camelCase")]
struct Template {
    id: String,
    name: String,
    html_template: String,
    is_default: bool,
    is_active: bool,
    #[serde(serialize_with = "json::utc")]
    created_at: chrono::NaiveDateTime,
    #[serde(serialize_with = "json::utc")]
    updated_at: chrono::NaiveDateTime,
}

const SELECT: &str = "SELECT id, name, htmlTemplate, isDefault, isActive, createdAt, updatedAt FROM voucher_templates ";

async fn find(
    pool: &MySqlPool,
    rest: &'static str,
    value: Option<&str>,
) -> Result<Option<Template>, sqlx::Error> {
    let sql = sqlx::AssertSqlSafe(format!("{SELECT}{rest}"));
    let mut query = sqlx::query_as(sql);
    if let Some(value) = value {
        query = query.bind(value.to_owned());
    }
    query.fetch_optional(pool).await
}

fn missing() -> ApiError {
    ApiError::Rejected(StatusCode::NOT_FOUND, "Template not found".to_owned())
}

/// Logs the reason and answers the route's own failure.
fn failed(message: &'static str) -> impl Fn(sqlx::Error) -> ApiError {
    move |error| ApiError::Query { error, message }
}

pub async fn list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.view"]).await?;
    let sql = sqlx::AssertSqlSafe(format!("{SELECT}ORDER BY isDefault DESC, createdAt DESC"));
    let templates: Vec<Template> = sqlx::query_as(sql)
        .fetch_all(&state.pool)
        .await
        .map_err(failed("Failed to fetch templates"))?;
    Ok(Json(json!(templates)))
}

pub async fn one(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.view"]).await?;
    let template = find(&state.pool, "WHERE id = ?", Some(&id))
        .await
        .map_err(failed("Failed to fetch template"))?;
    template.map(|t| Json(json!(t))).ok_or_else(missing)
}

pub async fn create(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<(StatusCode, Json<Value>), ApiError> {
    const MESSAGE: &str = "Failed to create template";
    const FAILED: ApiError = ApiError::Failed(MESSAGE);
    require(&state, &headers, &["hotspot.manage"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    if !body.has("name") || !body.has("htmlTemplate") {
        return Err(ApiError::BadRequest("Name and htmlTemplate are required"));
    }
    let wanted = |name: &str| given(&body, name).map_err(|_| FAILED);
    let (name, html) = (wanted("name")?, wanted("htmlTemplate")?);
    let default = match body.get("isDefault") {
        Some(value) if truthy(value) => value.as_bool().ok_or(FAILED)?,
        _ => false,
    };
    let active = match body.get("isActive") {
        Some(value) => value.as_bool().ok_or(FAILED)?,
        None => true,
    };
    let id = uuid::Uuid::new_v4().to_string();
    let run = async {
        let mut tx = state.pool.begin().await?;
        if default {
            sqlx::query(
                "UPDATE voucher_templates SET isDefault = 0, updatedAt = ? WHERE isDefault = 1",
            )
            .bind(now_ms())
            .execute(&mut *tx)
            .await?;
        }
        let now = now_ms();
        sqlx::query(INSERT)
            .bind(&id)
            .bind(name)
            .bind(html)
            .bind(default)
            .bind(active)
            .bind(now)
            .bind(now)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        find(&state.pool, "WHERE id = ?", Some(&id)).await
    };
    let template = run.await.map_err(failed(MESSAGE))?.ok_or(FAILED)?;
    Ok((StatusCode::CREATED, Json(json!(template))))
}

const INSERT: &str = "INSERT INTO voucher_templates (id, name, htmlTemplate, isDefault, isActive, createdAt, updatedAt) VALUES (?, ?, ?, ?, ?, ?, ?)";

pub async fn update(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    const MESSAGE: &str = "Failed to update template";
    const FAILED: ApiError = ApiError::Failed(MESSAGE);
    require(&state, &headers, &["hotspot.manage"]).await?;
    let body = Body::parse(&bytes).ok_or(FAILED)?;
    let wanted = |name: &str| given(&body, name).map_err(|_| FAILED);
    let flag = |name: &str| match body.get(name) {
        Some(value) => value.as_bool().map(Some).ok_or(FAILED),
        None => Ok(None),
    };
    let (name, html) = (wanted("name")?, wanted("htmlTemplate")?);
    let (default, active) = (flag("isDefault")?, flag("isActive")?);
    let run = async {
        // One transaction, so that an unknown id does not take the default away from another template.
        let mut tx = state.pool.begin().await?;
        let done = sqlx::query(
            "UPDATE voucher_templates SET name = COALESCE(?, name), htmlTemplate = COALESCE(?, htmlTemplate),
                    isDefault = COALESCE(?, isDefault), isActive = COALESCE(?, isActive), updatedAt = ? WHERE id = ?",
        )
        .bind(name)
        .bind(html)
        .bind(default)
        .bind(active)
        .bind(now_ms())
        .bind(&id)
        .execute(&mut *tx)
        .await?;
        if done.rows_affected() == 0 {
            return Ok(None);
        }
        if default == Some(true) {
            sqlx::query(
                "UPDATE voucher_templates SET isDefault = 0, updatedAt = ? WHERE isDefault = 1 AND id <> ?",
            )
            .bind(now_ms())
            .bind(&id)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        find(&state.pool, "WHERE id = ?", Some(&id)).await
    };
    let template = run.await.map_err(failed(MESSAGE))?.ok_or_else(missing)?;
    Ok(Json(json!(template)))
}

pub async fn remove(
    State(state): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.delete"]).await?;
    let done = sqlx::query("DELETE FROM voucher_templates WHERE id = ?")
        .bind(&id)
        .execute(&state.pool)
        .await
        .map_err(failed("Failed to delete template"))?;
    if done.rows_affected() == 0 {
        return Err(missing());
    }
    Ok(Json(json!({ "success": true })))
}

fn presets() -> Vec<Value> {
    serde_json::from_str(PRESETS).unwrap_or_default()
}

pub async fn preset_list(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Json<Value>, ApiError> {
    require(&state, &headers, &["vouchers.view"]).await?;
    Ok(Json(json!({ "success": true, "presets": presets() })))
}

/// Adds the built-in templates that are not there yet, by name.
pub async fn preset_install(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    const MESSAGE: &str = "Gagal memasang template bawaan";
    require(&state, &headers, &["hotspot.manage"]).await?;
    let body: Value = serde_json::from_slice(&bytes).unwrap_or_default();
    let keys = body.get("keys").and_then(Value::as_array);
    let (mut installed, mut skipped) = (Vec::new(), Vec::new());
    let run = async {
        let mut tx = state.pool.begin().await?;
        let known: Vec<(String, bool)> =
            sqlx::query_as("SELECT name, isDefault FROM voucher_templates")
                .fetch_all(&mut *tx)
                .await?;
        let mut has_default = known.iter().any(|(_, default)| *default);
        for preset in presets() {
            if keys.is_some_and(|keys| !keys.contains(&preset["key"])) {
                continue;
            }
            let part = |name: &str| preset[name].as_str().unwrap_or_default().to_owned();
            let name = part("name");
            if known.iter().any(|(known, _)| *known == name) {
                skipped.push(name);
                continue;
            }
            let now = now_ms();
            sqlx::query(INSERT)
                .bind(uuid::Uuid::new_v4().to_string())
                .bind(&name)
                .bind(part("htmlTemplate"))
                // Printing then works without another step.
                .bind(!has_default)
                .bind(true)
                .bind(now)
                .bind(now)
                .execute(&mut *tx)
                .await?;
            has_default = true;
            installed.push(name);
        }
        tx.commit().await
    };
    run.await.map_err(failed(MESSAGE))?;
    let message = if installed.is_empty() {
        "Semua template bawaan sudah ada.".to_owned()
    } else {
        format!("{} template bawaan ditambahkan.", installed.len())
    };
    Ok(Json(json!({
        "success": true, "installed": installed, "skipped": skipped, "message": message,
    })))
}

// ── Filling a template in ──

#[derive(Default)]
struct Card {
    code: String,
    secret: String,
    total: i64,
    profile: String,
    validity: (i32, String),
    quota: i64,
    duration: (i32, String),
    router: String,
    router_short: String,
}

/// The text between the first `start` that has an `end` after it and that `end`.
fn between<'a>(text: &'a str, start: &str, end: &str) -> Option<&'a str> {
    let rest = &text[text.find(start)? + start.len()..];
    rest.find(end).map(|at| rest[..at].trim())
}

fn validity(value: i32, unit: &str) -> String {
    if value == 0 || unit.is_empty() {
        return String::new();
    }
    let unit = match unit {
        "MINUTES" => "Menit",
        "HOURS" => "Jam",
        "DAYS" => "Hari",
        "MONTHS" => "Bulan",
        other => other,
    };
    format!("{value} {unit}")
}

fn quota(bytes: i64) -> String {
    const MB: i64 = 1024 * 1024;
    if bytes == 0 {
        return "Unlimited".to_owned();
    }
    let (size, name) = if bytes >= 1024 * MB {
        (1024 * MB, "GB")
    } else {
        (MB, "MB")
    };
    // Hundredths, half up.
    let part = (i128::from(bytes) * 200 + i128::from(size)) / (i128::from(size) * 2);
    format!("{}.{:02} {name}", part / 100, part % 100)
}

fn duration(value: i32, unit: &str) -> String {
    match unit.to_uppercase().as_str() {
        _ if value == 0 => "Unlimited".to_owned(),
        "DAYS" => format!("{value} Hari"),
        "HOURS" => format!("{value} Jam"),
        _ if value >= 60 && value % 60 > 0 => format!("{}j {}m", value / 60, value % 60),
        _ if value >= 60 => format!("{} Jam", value / 60),
        _ => format!("{value} Menit"),
    }
}

/// `number_format`: `total` with `decimals` zeros behind the point.
fn grouped(total: i64, decimals: usize, point: &str, separator: &str) -> String {
    let digits = total.unsigned_abs().to_string();
    let mut out = String::from(if total < 0 { "-" } else { "" });
    for (at, digit) in digits.chars().enumerate() {
        if at > 0 && (digits.len() - at).is_multiple_of(3) {
            out.push_str(separator);
        }
        out.push(digit);
    }
    if decimals > 0 {
        out.push_str(point);
        out.push_str(&"0".repeat(decimals));
    }
    out
}

/// `{if $vs['code'] eq $vs['secret']}same{else}different{/if}`
fn choose(html: &str, same: bool) -> String {
    const IF: &str = "{if $vs['code'] eq $vs['secret']}";
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(IF) {
        let inside = &rest[at + IF.len()..];
        let blocks = inside.split_once("{else}").and_then(|(first, after)| {
            let (second, after) = after.split_once("{/if}")?;
            Some((first, second, after))
        });
        let Some((first, second, after)) = blocks else {
            break;
        };
        out.push_str(&rest[..at]);
        out.push_str(if same { first } else { second });
        rest = after;
    }
    out + rest
}

/// `{number_format($vs['total'], 0, ',', '.')}`
fn numbers(html: &str, total: i64) -> String {
    const CALL: &str = "{number_format($vs['total'],";
    let mut out = String::with_capacity(html.len());
    let mut rest = html;
    while let Some(at) = rest.find(CALL) {
        out.push_str(&rest[..at]);
        let inside = &rest[at + CALL.len()..];
        let read = || {
            let (decimals, after) = inside.split_once(',')?;
            let decimals: usize = decimals.trim_start().parse().ok()?;
            let (point, after) = after.trim_start().strip_prefix('\'')?.split_once('\'')?;
            let after = after.strip_prefix(',')?.trim_start().strip_prefix('\'')?;
            let (separator, after) = after.split_once('\'')?;
            let after = after.strip_prefix(")}")?;
            Some((grouped(total, decimals.min(100), point, separator), after))
        };
        match read() {
            Some((number, after)) => {
                out.push_str(&number);
                rest = after;
            }
            None => {
                out.push_str(CALL);
                rest = inside;
            }
        }
    }
    out + rest
}

fn render(template: &str, cards: &[Card], company: &str) -> String {
    const HEADER: &str = "{include file=\"rad-template-header.tpl\"}";
    const FOOTER: &str = "{include file=\"rad-template-footer.tpl\"}";
    let header = between(template, HEADER, "{foreach").unwrap_or_default();
    let body = between(template, "{foreach $v as $vs}", "{/foreach}").unwrap_or(template);
    let footer = between(template, "{/foreach}", FOOTER).unwrap_or_default();
    let cards: Vec<String> = cards
        .iter()
        .map(|card| {
            let router = Some(card.router.as_str())
                .filter(|r| !r.is_empty())
                .unwrap_or(company);
            let mut html = body.to_owned();
            for (mark, value) in [
                ("code", card.code.as_str()),
                ("secret", &card.secret),
                ("total", &card.total.to_string()),
                ("profile_name", &card.profile),
                ("validity", &validity(card.validity.0, &card.validity.1)),
                ("quota", &quota(card.quota)),
                ("duration", &duration(card.duration.0, &card.duration.1)),
                ("router_name", router),
                ("router_shortname", &card.router_short),
            ] {
                html = html.replace(&format!("{{$vs['{mark}']}}"), value);
            }
            let html = choose(&html, card.secret.is_empty() || card.code == card.secret);
            numbers(&html, card.total)
                .replace("{$_c['currency_code']}", "Rp")
                .replace("{company_name}", company)
        })
        .collect();
    format!("{header}\n{}\n{footer}", cards.join("\n"))
}

/// `getPrintableHtml`
fn page(rendered: &str) -> String {
    include_str!("voucher_page.html")
        .trim()
        .replace("%VOUCHERS%", rendered)
}

/// Fits a page into a thermal roll: one voucher per page, scaled down when it is wider.
fn on_roll(html: &str, mm: u32, px: u32) -> String {
    let style = format!(
        "<style>
  @page {{ size: {mm}mm auto; margin: 0; }}
  html, body {{ width: {mm}mm !important; height: auto !important; margin: 0 !important; padding: 0 !important; }}
  .voucher-container {{ display: block !important; min-height: 0 !important; width: {mm}mm !important; }}
  .voucher-container > * {{ page-break-after: always; break-after: page; }}
</style>
<script>
window.addEventListener('load', function () {{
  var maxW = {px};
  document.querySelectorAll('.voucher-container > *').forEach(function (el) {{
    var w = el.scrollWidth || el.offsetWidth;
    if (w > maxW) {{ el.style.zoom = String(maxW / w); }}
  }});
}});
</script></head>"
    );
    html.replacen("</head>", &style, 1)
}

/// `{ codes, templateId?, paper? }`
pub async fn print(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Json<Value>, ApiError> {
    const MESSAGE: &str = "Internal server error";
    require(&state, &headers, &["vouchers.view"]).await?;
    let body = Body::parse(&bytes).ok_or(ApiError::Failed(MESSAGE))?;
    let codes: Vec<&str> = body
        .get("codes")
        .and_then(Value::as_array)
        .map(|codes| codes.iter().filter_map(Value::as_str).take(500).collect())
        .unwrap_or_default();
    if codes.is_empty() {
        return Err(ApiError::BadRequest("codes is required"));
    }
    let pool = &state.pool;
    let failed = failed(MESSAGE);
    let template = match body.get("templateId").filter(|v| truthy(v)) {
        Some(id) => find(pool, "WHERE id = ? AND isActive = 1", Some(&shown(id))).await,
        None => {
            find(
                pool,
                "WHERE isActive = 1 ORDER BY isDefault DESC, createdAt DESC LIMIT 1",
                None,
            )
            .await
        }
    }
    .map_err(&failed)?
    .ok_or_else(|| {
        ApiError::Rejected(
            StatusCode::NOT_FOUND,
            "Belum ada template voucher aktif. Buat template di menu Template cetak.".to_owned(),
        )
    })?;

    let mut query = QueryBuilder::new(
        "SELECT v.code, v.password, p.name AS profile, p.sellingPrice, p.validityValue,
                CAST(p.validityUnit AS CHAR) AS validityUnit, p.usageQuota, p.usageDuration,
                CAST(p.usageDurationUnit AS CHAR) AS usageDurationUnit, n.name AS router, n.shortname
           FROM hotspot_vouchers v JOIN hotspot_profiles p ON p.id = v.profileId
           LEFT JOIN nas n ON n.id = v.routerId WHERE v.code IN (",
    );
    let mut list = query.separated(", ");
    for code in &codes {
        list.push_bind(*code);
    }
    query.push(")");
    let rows = query.build().fetch_all(pool).await.map_err(&failed)?;
    if rows.is_empty() {
        return Err(ApiError::Rejected(
            StatusCode::NOT_FOUND,
            "Voucher tidak ditemukan".to_owned(),
        ));
    }
    let read = |row| {
        use sqlx::Row;
        let row: &sqlx::mysql::MySqlRow = row;
        let plain = |name: &str| text(row, name).unwrap_or_default();
        let code = plain("code");
        Ok(Card {
            secret: Some(plain("password"))
                .filter(|p| !p.is_empty())
                .unwrap_or_else(|| code.clone()),
            code,
            total: row.try_get::<i32, _>("sellingPrice")?.into(),
            profile: plain("profile"),
            validity: (row.try_get("validityValue")?, plain("validityUnit")),
            quota: row
                .try_get::<Option<i64>, _>("usageQuota")?
                .unwrap_or_default(),
            duration: (
                row.try_get::<Option<i32>, _>("usageDuration")?
                    .unwrap_or_default(),
                plain("usageDurationUnit"),
            ),
            router: plain("router"),
            router_short: plain("shortname"),
        })
    };
    let mut cards: Vec<Card> = rows
        .iter()
        .map(read)
        .collect::<Result<_, _>>()
        .map_err(&failed)?;
    // In the order asked; a code asked twice counts where it stands last.
    let order: HashMap<&str, usize> = codes.iter().enumerate().map(|(i, c)| (*c, i)).collect();
    cards.sort_by_key(|card| order.get(card.code.as_str()).copied().unwrap_or(0));

    let company: Option<Option<String>> = sqlx::query_scalar("SELECT name FROM companies LIMIT 1")
        .fetch_optional(pool)
        .await
        .map_err(&failed)?;
    let sender = cards
        .iter()
        .map(|card| card.router.clone())
        .find(|name| !name.is_empty())
        .or_else(|| company.flatten().filter(|name| !name.is_empty()))
        .unwrap_or_else(|| "SALFANET".to_owned());
    let html = page(&render(&template.html_template, &cards, &sender));
    let html = match body.get("paper").and_then(Value::as_str) {
        Some("58") => on_roll(&html, 58, 219),
        Some("80") => on_roll(&html, 80, 302),
        _ => html,
    };
    Ok(Json(json!({
        "success": true, "html": html, "template": { "id": template.id, "name": template.name },
        "count": cards.len(),
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_and_times_read_as_on_the_printed_card() {
        assert_eq!(quota(0), "Unlimited");
        assert_eq!(quota(1_610_612_736), "1.50 GB");
        assert_eq!(quota(1_207_959_552), "1.13 GB");
        assert_eq!(quota(5 * 1024 * 1024), "5.00 MB");
        assert_eq!(duration(90, "MINUTES"), "1j 30m");
        assert_eq!(duration(120, ""), "2 Jam");
        assert_eq!(duration(8, "HOURS"), "8 Jam");
        assert_eq!(validity(30, "DAYS"), "30 Hari");
        assert_eq!(grouped(1_250_000, 0, ",", "."), "1.250.000");
        assert_eq!(grouped(5000, 2, ",", "."), "5.000,00");
    }

    #[test]
    fn fills_a_template_in() {
        let template = "{include file=\"rad-template-header.tpl\"}<b>{foreach $v as $vs}{$vs['code']}:{if $vs['code'] eq $vs['secret']}satu{else}{$vs['secret']}{/if} {number_format($vs['total'], 0, ',', '.')} {company_name}{/foreach}</b>{include file=\"rad-template-footer.tpl\"}";
        let card = |secret: &str| Card {
            code: "A1".to_owned(),
            secret: secret.to_owned(),
            total: 5000,
            ..Card::default()
        };
        assert_eq!(
            render(template, &[card("A1"), card("zz")], "ISP"),
            "<b>\nA1:satu 5.000 ISP\nA1:zz 5.000 ISP\n</b>"
        );
    }

    #[test]
    fn the_built_in_templates_are_readable() {
        let presets = presets();
        assert_eq!(presets.len(), 4);
        assert!(presets.iter().all(|p| p["htmlTemplate"].is_string()));
    }
}

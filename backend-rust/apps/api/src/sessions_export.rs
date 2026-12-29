//! `GET /api/sessions/export`: the accounting rows as an Excel file, or as the table the browser turns into a PDF.
//! `mode=active` lists open sessions; anything else lists history. As in the legacy route, `type` is not used.
//!
//! Two differences from the legacy route, both asked for by the owner. `radacct` holds the company's wall clock
//! (FreeRADIUS writes it), so days are shown and filtered as stored. And `routerId` is the router's ID, as the admin
//! page sends it; an address still works.

use std::{collections::HashMap, sync::Arc};

use axum::{
    Json,
    extract::{RawQuery, State},
    http::{HeaderMap, header},
    response::{IntoResponse, Response},
};
use chrono::{NaiveDate, NaiveDateTime, Utc};
use rust_xlsxwriter::{Workbook, XlsxError};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySqlPool, QueryBuilder, Row};

use crate::{
    AppState, admin,
    error::ApiError,
    query::Params,
    sessions_list::{bytes_text, like},
};

const FAILED: ApiError = ApiError::Failed("Export failed");
const HISTORY_LIMIT: u32 = 10_000;
const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
/// As `date-fns` writes them in Indonesian.
pub(crate) const MONTHS: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "Mei", "Jun", "Jul", "Agt", "Sep", "Okt", "Nov", "Des",
];

struct Session {
    username: String,
    session: String,
    nas: String,
    framed: String,
    mac: String,
    start: Option<NaiveDateTime>,
    stop: Option<NaiveDateTime>,
    seconds: i64,
    upload: i64,
    download: i64,
    cause: String,
}

/// `formatBytes` of the export: no trailing zeros.
pub(crate) fn size(bytes: i64) -> String {
    let text = bytes_text(bytes);
    let Some((number, unit)) = text.split_once(' ') else {
        return text;
    };
    let number = if number.contains('.') {
        number.trim_end_matches('0').trim_end_matches('.')
    } else {
        number
    };
    format!("{number} {unit}")
}

/// `formatDuration` of the export.
pub(crate) fn length(seconds: i64) -> String {
    let (hours, minutes, rest) = (seconds / 3600, seconds % 3600 / 60, seconds % 60);
    if hours > 0 {
        format!("{hours}h {minutes}m")
    } else if minutes > 0 {
        format!("{minutes}m {rest}s")
    } else {
        format!("{rest}s")
    }
}

/// `dd/mm/yyyy` of a stored accounting time, which is already local.
fn day(value: NaiveDateTime) -> String {
    value.format("%d/%m/%Y").to_string()
}

struct Filter<'a> {
    active: bool,
    username: Option<&'a str>,
    /// The addresses accounting rows of the chosen router can carry.
    nas: Option<Vec<String>>,
    between: Option<(NaiveDateTime, NaiveDateTime)>,
}

async fn sessions(pool: &MySqlPool, filter: &Filter<'_>) -> Result<Vec<Session>, sqlx::Error> {
    let mut query = QueryBuilder::new(
        "SELECT username, acctsessionid, nasipaddress, framedipaddress, callingstationid, acctstarttime,
                acctstoptime, acctterminatecause, CAST(acctsessiontime AS SIGNED) AS acctsessiontime,
                CAST(acctinputoctets AS SIGNED) AS acctinputoctets,
                CAST(acctoutputoctets AS SIGNED) AS acctoutputoctets
           FROM radacct WHERE 1 = 1",
    );
    if filter.active {
        query.push(" AND acctstoptime IS NULL");
    }
    if let Some(name) = filter.username {
        query.push(" AND username LIKE ").push_bind(like(name));
    }
    if let Some(addresses) = &filter.nas {
        query.push(" AND nasipaddress IN (");
        let mut list = query.separated(", ");
        for address in addresses {
            list.push_bind(address.clone());
        }
        list.push_unseparated(")");
    }
    if let Some((from, to)) = filter.between {
        query.push(" AND acctstarttime >= ").push_bind(from);
        query.push(" AND acctstarttime <= ").push_bind(to);
    }
    query.push(" ORDER BY acctstarttime DESC");
    if !filter.active {
        query.push(" LIMIT ").push(HISTORY_LIMIT);
    }
    query
        .build()
        .fetch_all(pool)
        .await?
        .iter()
        .map(|row| {
            let text = |name: &str| {
                row.try_get::<Option<String>, _>(name)
                    .map(Option::unwrap_or_default)
            };
            let number = |name: &str| {
                row.try_get::<Option<i64>, _>(name)
                    .map(Option::unwrap_or_default)
            };
            Ok(Session {
                username: text("username")?,
                session: text("acctsessionid")?,
                nas: text("nasipaddress")?,
                framed: text("framedipaddress")?,
                mac: text("callingstationid")?,
                start: row.try_get("acctstarttime")?,
                stop: row.try_get("acctstoptime")?,
                seconds: number("acctsessiontime")?,
                upload: number("acctinputoctets")?,
                download: number("acctoutputoctets")?,
                cause: text("acctterminatecause")?,
            })
        })
        .collect()
}

/// A router's two addresses for its ID; anything else is taken as an address itself.
async fn addresses(pool: &MySqlPool, router: &str) -> Result<Vec<String>, sqlx::Error> {
    let found: Option<(String, Option<String>)> =
        sqlx::query_as("SELECT nasname, ipAddress FROM nas WHERE id = ?")
            .bind(router)
            .fetch_optional(pool)
            .await?;
    let Some((nas, ip)) = found else {
        return Ok(vec![router.to_owned()]);
    };
    let mut list: Vec<String> = [Some(nas), ip]
        .into_iter()
        .flatten()
        .filter(|address| !address.is_empty())
        .collect();
    if list.is_empty() {
        // A router without any address has no sessions to list.
        list.push(router.to_owned());
    }
    Ok(list)
}

/// Title, width.
type Column = (&'static str, f64);

const ACTIVE_COLUMNS: [Column; 12] = [
    ("No", 6.0),
    ("Username", 20.0),
    ("Session ID", 25.0),
    ("Router", 18.0),
    ("NAS IP", 15.0),
    ("Framed IP", 15.0),
    ("MAC Address", 18.0),
    ("Start Time", 18.0),
    ("Duration", 12.0),
    ("Upload", 12.0),
    ("Download", 12.0),
    ("Total", 12.0),
];
const HISTORY_COLUMNS: [Column; 14] = [
    ("No", 6.0),
    ("Username", 20.0),
    ("Session ID", 25.0),
    ("Router", 18.0),
    ("NAS IP", 15.0),
    ("Framed IP", 15.0),
    ("MAC Address", 18.0),
    ("Start Time", 18.0),
    ("Stop Time", 18.0),
    ("Duration", 12.0),
    ("Upload", 12.0),
    ("Download", 12.0),
    ("Total", 12.0),
    ("Terminate Cause", 18.0),
];

/// The texts of a row, in column order after `No`.
struct Line {
    session: Session,
    router: String,
    start: String,
    stop: String,
    duration: String,
}

impl Line {
    fn cells(&self, active: bool) -> Vec<String> {
        let s = &self.session;
        let mut cells = vec![
            s.username.clone(),
            s.session.clone(),
            self.router.clone(),
            s.nas.clone(),
            s.framed.clone(),
            s.mac.clone(),
            self.start.clone(),
        ];
        if !active {
            cells.push(self.stop.clone());
        }
        cells.extend([
            self.duration.clone(),
            size(s.upload),
            size(s.download),
            size(s.upload.saturating_add(s.download)),
        ]);
        if !active {
            cells.push(s.cause.clone());
        }
        cells
    }
}

fn workbook(lines: &[Line], active: bool) -> Result<Vec<u8>, XlsxError> {
    let columns: &[Column] = if active {
        &ACTIVE_COLUMNS
    } else {
        &HISTORY_COLUMNS
    };
    let mut book = Workbook::new();
    let sheet = book.add_worksheet();
    sheet.set_name(if active {
        "Active Sessions"
    } else {
        "Session History"
    })?;
    for (at, (title, width)) in (0u16..).zip(columns) {
        sheet.set_column_width(at, *width)?;
        sheet.write_string(0, at, *title)?;
    }
    for (row, line) in (1u32..).zip(lines) {
        sheet.write_number(row, 0, f64::from(row))?;
        for (at, cell) in (1u16..).zip(line.cells(active)) {
            sheet.write_string(row, at, cell)?;
        }
    }
    book.save_to_buffer()
}

fn table(lines: &[Line], active: bool, clock: &CompanyClock) -> Value {
    let headers: &[&str] = if active {
        &[
            "No", "Username", "Router", "IP", "Duration", "Upload", "Download", "Total",
        ]
    } else {
        &[
            "No", "Username", "Router", "Start", "Stop", "Duration", "Total",
        ]
    };
    let rows: Vec<Value> = (1usize..)
        .zip(lines)
        .map(|(no, line)| {
            let s = &line.session;
            let total = size(s.upload.saturating_add(s.download));
            if active {
                json!([
                    no,
                    s.username,
                    line.router,
                    s.framed,
                    line.duration,
                    size(s.upload),
                    size(s.download),
                    total
                ])
            } else {
                json!([
                    no,
                    s.username,
                    line.router,
                    line.start,
                    line.stop,
                    line.duration,
                    total
                ])
            }
        })
        .collect();
    let sum = |value: fn(&Session) -> i64| {
        lines
            .iter()
            .map(|l| value(&l.session))
            .fold(0i64, i64::saturating_add)
    };
    let mut summary = vec![
        json!({ "label": "Total Sessions", "value": lines.len().to_string() }),
        json!({ "label": "Total Upload", "value": size(sum(|s| s.upload)) }),
        json!({ "label": "Total Download", "value": size(sum(|s| s.download)) }),
    ];
    // Only history adds the time up.
    let seconds = sum(|s| s.seconds);
    if !active && seconds != 0 {
        summary.push(json!({ "label": "Total Duration", "value": length(seconds) }));
    }
    let now = clock.local(Utc::now());
    let month = MONTHS
        .get(chrono::Datelike::month0(&now) as usize)
        .copied()
        .unwrap_or_default();
    json!({ "pdfData": {
        "title": if active { "Active Sessions - SALFANET RADIUS" } else { "Session History - SALFANET RADIUS" },
        "headers": headers,
        "rows": rows,
        "summary": summary,
        "generatedAt": format!("{} {month} {}", now.format("%d"), now.format("%Y %H:%M")),
    } })
}

pub async fn export(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    admin::require(&state, &headers, &["sessions.view"]).await?;
    let params = Params::parse(raw.as_deref());
    let given = |name: &str| params.get(name).filter(|v| !v.is_empty());
    let mode = given("mode").unwrap_or("history");
    let active = mode == "active";
    let failed = |error: sqlx::Error| {
        tracing::error!(%error, "session export failed");
        FAILED
    };
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(failed)?;

    let between = match (given("startDate"), given("endDate")) {
        (Some(from), Some(to)) if !active => {
            let date = |text: &str| text.parse::<NaiveDate>().map_err(|_| FAILED);
            let from = date(from)?.and_hms_opt(0, 0, 0).ok_or(FAILED)?;
            let to = date(to)?.and_hms_opt(23, 59, 59).ok_or(FAILED)?;
            Some((from, to))
        }
        _ => None,
    };
    let nas = match given("routerId") {
        Some(router) => Some(addresses(&state.pool, router).await.map_err(failed)?),
        None => None,
    };
    let filter = Filter {
        active,
        username: given("username"),
        nas,
        between,
    };
    let found = sessions(&state.pool, &filter).await.map_err(failed)?;
    let mut routers: HashMap<String, String> = HashMap::new();
    for (nas, ip, name) in sqlx::query_as::<_, (String, Option<String>, String)>(
        "SELECT nasname, ipAddress, name FROM nas",
    )
    .fetch_all(&state.pool)
    .await
    .map_err(failed)?
    {
        if let Some(ip) = ip {
            routers.entry(ip).or_insert_with(|| name.clone());
        }
        routers.insert(nas, name);
    }
    let lines: Vec<Line> = found
        .into_iter()
        .map(|session| Line {
            router: routers
                .get(&session.nas)
                .filter(|name| !name.is_empty())
                .unwrap_or(&session.nas)
                .clone(),
            start: session.start.map(day).unwrap_or_default(),
            stop: session.stop.map_or_else(|| "Active".to_owned(), day),
            duration: if session.seconds == 0 {
                "N/A".to_owned()
            } else {
                length(session.seconds)
            },
            session,
        })
        .collect();

    if params.get("format").filter(|v| !v.is_empty()) == Some("pdf") {
        return Ok(Json(table(&lines, active, &clock)).into_response());
    }
    let name = format!("Sessions-{mode}-{}.xlsx", Utc::now().format("%Y-%m-%d"));
    // Building the file takes a while for a long history.
    let file = tokio::task::spawn_blocking(move || workbook(&lines, active))
        .await
        .map_err(|_| FAILED)?
        .map_err(|error| {
            tracing::error!(%error, "session export file not built");
            FAILED
        })?;
    // `mode` is whatever the caller sent; anything that cannot go in a header fails as it does in the legacy route.
    let disposition = header::HeaderValue::from_str(&format!("attachment; filename=\"{name}\""))
        .map_err(|_| FAILED)?;
    Ok((
        [
            (header::CONTENT_TYPE, header::HeaderValue::from_static(XLSX)),
            (header::CONTENT_DISPOSITION, disposition),
        ],
        file,
    )
        .into_response())
}

#[cfg(test)]
mod tests {
    use super::{length, size};

    #[test]
    fn sizes_and_lengths_are_written_as_the_legacy_export_does() {
        assert_eq!(size(0), "0 B");
        assert_eq!(size(1024), "1 KB");
        assert_eq!(size(1536), "1.5 KB");
        assert_eq!(size(10 * 1024), "10 KB");
        assert_eq!(size(1152), "1.13 KB");
        assert_eq!(length(59), "59s");
        assert_eq!(length(61), "1m 1s");
        assert_eq!(length(90_000), "25h 0m");
    }
}

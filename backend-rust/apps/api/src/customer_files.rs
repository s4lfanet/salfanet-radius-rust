//! Customer data in and out as files: `GET /api/pppoe/customers/export`, and
//! `GET`/`POST /api/pppoe/customers/bulk` for the import template and the import itself.

use std::{collections::HashMap, io::Cursor, net::SocketAddr, sync::Arc};

use axum::{
    Json,
    extract::{ConnectInfo, Multipart, RawQuery, State, multipart::MultipartRejection},
    http::{HeaderMap, StatusCode, Uri, header},
    response::{IntoResponse, Response},
};
use calamine::{Data, Reader, Xlsx};
use chrono::{DateTime, Datelike, NaiveDateTime, Utc};
use rust_xlsxwriter::{Workbook, XlsxError};
use salfanet_domain::period::CompanyClock;
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row};
use uuid::Uuid;

use crate::{
    AppState, admin,
    collector_setoran::now_ms,
    error::ApiError,
    pppoe_customers::unused_number,
    pppoe_update::leading,
    query::Params,
    rate_limit::{self, Preset},
    sessions_export::MONTHS,
};

const XLSX: &str = "application/vnd.openxmlformats-officedocument.spreadsheetml.sheet";
const EXPORT_FAILED: ApiError = ApiError::Failed("Export failed");
const IMPORT_FAILED: ApiError = ApiError::Failed("Gagal mengimport data");
/// `RateLimitPresets.strict`
const STRICT: Preset = Preset {
    max: 5,
    window_ms: 60_000,
};
const MAX_PAGE_SIZE: i64 = 5000;
const TEMPLATE_CSV: &str =
    "ID Customer (kosongkan = auto),Nama Lengkap *,No. HP *,Email,Alamat,No. KTP (16 digit)
,Budi Santoso,08123456789,budi@example.com,\"Jl. Merdeka No. 10, Jakarta\",3171234567890001
,Siti Rahayu,08987654321,,,";

enum Cell {
    Text(String),
    Number(i64),
}

fn book(
    sheet_name: &str,
    columns: &[(&str, f64)],
    rows: &[Vec<Cell>],
) -> Result<Vec<u8>, XlsxError> {
    let mut book = Workbook::new();
    let sheet = book.add_worksheet();
    sheet.set_name(sheet_name)?;
    for (at, (title, width)) in (0u16..).zip(columns) {
        sheet.set_column_width(at, *width)?;
        sheet.write_string(0, at, *title)?;
    }
    for (row, cells) in (1u32..).zip(rows) {
        for (at, cell) in (0u16..).zip(cells) {
            match cell {
                Cell::Text(text) => sheet.write_string(row, at, text)?,
                #[allow(clippy::cast_precision_loss)]
                Cell::Number(number) => sheet.write_number(row, at, *number as f64)?,
            };
        }
    }
    book.save_to_buffer()
}

fn attachment(kind: &str, name: &str, body: Vec<u8>) -> Response {
    (
        [
            (header::CONTENT_TYPE, kind.to_owned()),
            (
                header::CONTENT_DISPOSITION,
                format!("attachment; filename=\"{name}\""),
            ),
        ],
        body,
    )
        .into_response()
}

async fn page_of(
    pool: &MySqlPool,
    skip: i64,
    limit: i64,
    clock: &CompanyClock,
) -> Result<Vec<Vec<Cell>>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT c.customerId, c.name, c.phone, c.email, c.address, c.idCardNumber, c.isActive, c.createdAt,
                (SELECT COUNT(*) FROM pppoe_users u WHERE u.pppoe_customer_id = c.id) AS subscriptions
           FROM pppoe_customers c ORDER BY c.createdAt DESC LIMIT ? OFFSET ?",
    )
    .bind(limit)
    .bind(skip)
    .fetch_all(pool)
    .await?;
    let mut number = skip;
    rows.iter()
        .map(|row| {
            number += 1;
            let optional = |column: &str| {
                row.try_get::<Option<String>, _>(column)
                    .map(|v| Cell::Text(v.unwrap_or_default()))
            };
            let created: NaiveDateTime = row.try_get("createdAt")?;
            let at = clock.local(DateTime::<Utc>::from_naive_utc_and_offset(created, Utc));
            let month = MONTHS
                .get(at.month0() as usize)
                .copied()
                .unwrap_or_default();
            let active: bool = row.try_get("isActive")?;
            Ok(vec![
                Cell::Number(number),
                Cell::Text(row.try_get("customerId")?),
                Cell::Text(row.try_get("name")?),
                Cell::Text(row.try_get("phone")?),
                optional("email")?,
                optional("address")?,
                optional("idCardNumber")?,
                Cell::Number(row.try_get("subscriptions")?),
                Cell::Text(if active { "Aktif" } else { "Tidak Aktif" }.to_owned()),
                Cell::Text(format!(
                    "{} {month} {}",
                    at.format("%d"),
                    at.format("%Y %H:%M")
                )),
            ])
        })
        .collect()
}

pub async fn export(
    State(state): State<Arc<AppState>>,
    ConnectInfo(peer): ConnectInfo<SocketAddr>,
    headers: HeaderMap,
    uri: Uri,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    // As in the legacy route, any signed-in admin may export.
    admin::admin_session(&state, &headers).await?;
    if state.limiter.limited(
        &headers,
        Some(peer.ip()),
        uri.path(),
        STRICT,
        rate_limit::now_ms(),
    ) {
        return Ok((
            StatusCode::TOO_MANY_REQUESTS,
            Json(json!({ "error": "Too many export requests" })),
        )
            .into_response());
    }
    let params = Params::parse(raw.as_deref());
    let whole = |name: &str, fallback: f64| {
        let text = params.get(name).filter(|v| !v.is_empty());
        #[allow(clippy::cast_possible_truncation)]
        let number = match text {
            Some(text) => leading(text, false).map(|n| n as i64),
            None => Some(fallback as i64),
        };
        number.map(|n| n.max(1)).ok_or(EXPORT_FAILED)
    };
    let page = whole("page", 1.0)?;
    let limit = whole("limit", 5000.0)?.min(MAX_PAGE_SIZE);
    let skip = (page - 1).checked_mul(limit).ok_or(EXPORT_FAILED)?;
    let failed = |error: sqlx::Error| {
        tracing::error!(%error, "customer data export failed");
        EXPORT_FAILED
    };
    let clock = CompanyClock::load(&state.pool, state.fallback_timezone)
        .await
        .map_err(failed)?;
    let rows = page_of(&state.pool, skip, limit, &clock)
        .await
        .map_err(failed)?;
    let columns = [
        ("No", 6.0),
        ("ID Customer", 14.0),
        ("Nama", 28.0),
        ("Telepon", 18.0),
        ("Email", 28.0),
        ("Alamat", 36.0),
        ("No. KTP", 20.0),
        ("Jumlah PPPoE", 14.0),
        ("Status", 12.0),
        ("Terdaftar", 18.0),
    ];
    let file = book("Data Pelanggan", &columns, &rows).map_err(|_| EXPORT_FAILED)?;
    let name = format!("Data-Pelanggan-{}.xlsx", Utc::now().format("%Y-%m-%d"));
    let mut response = attachment(XLSX, &name, file);
    for (header, value) in [
        ("x-export-page", page),
        ("x-export-limit", limit),
        (
            "x-export-count",
            i64::try_from(rows.len()).unwrap_or(i64::MAX),
        ),
    ] {
        response.headers_mut().insert(header, value.into());
    }
    Ok(response)
}

pub async fn template(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    RawQuery(raw): RawQuery,
) -> Result<Response, ApiError> {
    admin::require(&state, &headers, &["customers.view"]).await?;
    let params = Params::parse(raw.as_deref());
    if params.get("type") != Some("template") {
        return Err(ApiError::Rejected(
            StatusCode::BAD_REQUEST,
            "Invalid request".to_owned(),
        ));
    }
    if params.get("format") != Some("xlsx") {
        return Ok(attachment(
            "text/csv",
            "template-customer.csv",
            TEMPLATE_CSV.as_bytes().to_vec(),
        ));
    }
    let columns = [
        ("ID Customer (kosongkan = auto)", 28.0),
        ("Nama Lengkap *", 28.0),
        ("No. HP *", 18.0),
        ("Email", 28.0),
        ("Alamat", 36.0),
        ("No. KTP (16 digit)", 22.0),
    ];
    let samples = [
        [
            "",
            "Budi Santoso",
            "08123456789",
            "budi@example.com",
            "Jl. Merdeka No. 10, Jakarta",
            "3171234567890001",
        ],
        ["", "Siti Rahayu", "08987654321", "", "", ""],
    ];
    let rows: Vec<Vec<Cell>> = samples
        .iter()
        .map(|row| row.iter().map(|v| Cell::Text((*v).to_owned())).collect())
        .collect();
    let file = book("Template Pelanggan", &columns, &rows)
        .map_err(|_| ApiError::Failed("Internal server error"))?;
    Ok(attachment(XLSX, "template-customer.xlsx", file))
}

/// The file as its header names and, per data row, value by header name.
struct Sheet {
    headers: Vec<String>,
    rows: Vec<HashMap<String, String>>,
}

/// The column a header stands for; other headers keep their own name.
fn column(header: String) -> String {
    let known = match header.as_str() {
        "nama lengkap *" | "nama lengkap" | "nama" => "name",
        "no. hp *" | "no. hp" | "no hp" | "telepon" => "phone",
        "alamat" => "address",
        "no. ktp (16 digit)" | "no. ktp" | "no ktp" | "ktp" => "idcardnumber",
        "id customer" | "id pelanggan" | "customer id" => "customerid",
        // Columns of the export that are not imported.
        "no" => "_no",
        "jumlah pppoe" => "_pppoecount",
        "status" => "_status",
        "terdaftar" => "_createdat",
        _ => return header,
    };
    known.to_owned()
}

fn unquoted(text: &str) -> &str {
    let text = text.strip_prefix('"').unwrap_or(text);
    text.strip_suffix('"').unwrap_or(text)
}

/// Lines split at every comma, as the legacy route does: a quoted comma splits too.
fn read_csv(text: &str) -> Option<Sheet> {
    let mut lines = text
        .split('\n')
        .map(|line| line.strip_suffix('\r').unwrap_or(line))
        .filter(|line| !line.trim().is_empty());
    let headers: Vec<String> = lines
        .next()?
        .split(',')
        .map(|h| column(unquoted(h.to_lowercase().trim()).to_owned()))
        .collect();
    let rows: Vec<HashMap<String, String>> = lines
        .map(|line| {
            let mut values = line.split(',').map(|v| unquoted(v.trim()));
            headers
                .iter()
                .map(|h| (h.clone(), values.next().unwrap_or_default().to_owned()))
                .collect()
        })
        .collect();
    (!rows.is_empty()).then_some(Sheet { headers, rows })
}

fn shown(cell: &Data) -> String {
    match cell {
        Data::Empty => String::new(),
        other => other.to_string().trim().to_owned(),
    }
}

/// The first sheet, header names from its first row. `None` for a workbook without sheets.
fn read_xlsx(bytes: &[u8]) -> Result<Option<Sheet>, calamine::XlsxError> {
    let mut book = Xlsx::new(Cursor::new(bytes))?;
    let Some(range) = book.worksheet_range_at(0).transpose()? else {
        return Ok(None);
    };
    let (first_row, first_column) = range.start().unwrap_or((0, 0));
    let pad = first_column as usize;
    let mut lines = range.rows();
    let headers: Vec<String> = if first_row == 0 {
        let mut names = vec![String::new(); pad];
        if let Some(line) = lines.next() {
            names.extend(line.iter().map(|c| column(shown(c).to_lowercase())));
        }
        names
    } else {
        Vec::new()
    };
    let rows = lines
        .filter_map(|line| {
            let values: HashMap<String, String> = headers
                .iter()
                .skip(pad)
                .zip(line)
                .map(|(h, c)| (h.clone(), shown(c)))
                .collect();
            values.values().any(|v| !v.is_empty()).then_some(values)
        })
        .collect();
    Ok(Some(Sheet { headers, rows }))
}

/// Saves one row; `Ok(Err(..))` is a row the file got wrong.
async fn import_row(
    pool: &MySqlPool,
    row: &HashMap<String, String>,
) -> Result<Result<(), String>, sqlx::Error> {
    let value = |name: &str| row.get(name).map(String::as_str).filter(|v| !v.is_empty());
    let (Some(name), Some(phone)) = (value("name"), value("phone")) else {
        return Ok(Err("Nama dan No. HP wajib diisi".to_owned()));
    };
    let id_card = value("idcardnumber");
    if id_card.is_some_and(|n| n.len() != 16 || !n.bytes().all(|b| b.is_ascii_digit())) {
        return Ok(Err("No. KTP harus 16 digit angka".to_owned()));
    }
    let taken: bool =
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM pppoe_customers WHERE phone = ?)")
            .bind(phone)
            .fetch_one(pool)
            .await?;
    if taken {
        return Ok(Err(format!("No. HP {phone} sudah terdaftar")));
    }
    let number = unused_number(pool, value("customerid").map(str::to_owned)).await?;
    let now = now_ms();
    sqlx::query(
        "INSERT INTO pppoe_customers
           (id, customerId, name, phone, email, address, idCardNumber, isActive, createdAt, updatedAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, 1, ?, ?)",
    )
    .bind(Uuid::new_v4().to_string())
    .bind(number)
    .bind(name)
    .bind(phone)
    .bind(value("email"))
    .bind(value("address"))
    .bind(id_card)
    .bind(now)
    .bind(now)
    .execute(pool)
    .await?;
    Ok(Ok(()))
}

fn bad(message: impl Into<String>) -> ApiError {
    ApiError::Rejected(StatusCode::BAD_REQUEST, message.into())
}

pub async fn import(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    form: Result<Multipart, MultipartRejection>,
) -> Result<Json<Value>, ApiError> {
    admin::require(&state, &headers, &["customers.edit"]).await?;
    let mut form = form.map_err(|_| IMPORT_FAILED)?;
    let mut file = None;
    while let Some(field) = form.next_field().await.map_err(|_| IMPORT_FAILED)? {
        if field.name() != Some("file") || file.is_some() {
            continue;
        }
        let name = field.file_name().unwrap_or_default().to_lowercase();
        let bytes = field.bytes().await.map_err(|_| IMPORT_FAILED)?;
        file = Some((name, bytes));
    }
    let (name, bytes) = file.ok_or_else(|| bad("No file provided"))?;
    let sheet = if name.ends_with(".xlsx") || name.ends_with(".xls") {
        read_xlsx(&bytes)
            .map_err(|_| IMPORT_FAILED)?
            .ok_or_else(|| bad("Empty workbook"))?
    } else if name.ends_with(".csv") {
        read_csv(&String::from_utf8_lossy(&bytes)).ok_or_else(|| bad("File CSV kosong"))?
    } else {
        return Err(bad("Format file tidak didukung. Gunakan CSV atau XLSX."));
    };
    if sheet.rows.is_empty() {
        return Err(bad("Tidak ada data dalam file"));
    }
    let missing: Vec<&str> = ["name", "phone"]
        .into_iter()
        .filter(|wanted| !sheet.headers.iter().any(|h| h == wanted))
        .collect();
    if !missing.is_empty() {
        return Err(bad(format!(
            "Kolom wajib tidak ditemukan: {}",
            missing.join(", ")
        )));
    }
    let mut success = 0;
    let mut errors = Vec::new();
    for (line, row) in (2..).zip(&sheet.rows) {
        match import_row(&state.pool, row).await {
            Ok(Ok(())) => success += 1,
            Ok(Err(message)) => errors.push(json!({ "line": line, "error": message })),
            Err(error) => {
                tracing::error!(%error, "customer not imported");
                errors.push(json!({ "line": line, "error": "Data tidak dapat disimpan" }));
            }
        }
    }
    Ok(Json(json!({
        "success": true,
        "results": { "success": success, "failed": errors.len(), "errors": errors },
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_csv_like_the_legacy_route() {
        let sheet = read_csv("\"Nama\",No HP,Alamat\r\n\r\nBudi,0812,\"Jl. A, B\"\r\n");
        assert!(
            sheet.is_some_and(|s| s.headers == ["name", "phone", "address"]
                && s.rows.len() == 1
                && s.rows[0]["address"] == "Jl. A")
        );
        assert!(read_csv("name,phone\n").is_none());
        let template = read_csv(TEMPLATE_CSV);
        // The template's own first header is not one the import knows.
        assert!(template.is_some_and(|s| !s.headers.iter().any(|h| h == "customerid")));
    }

    #[test]
    fn reads_back_a_workbook() {
        let rows = vec![vec![Cell::Text("Budi".to_owned()), Cell::Number(812)]];
        let file = book("x", &[("Nama", 9.0), ("No. HP", 9.0)], &rows);
        let sheet = file.ok().and_then(|f| read_xlsx(&f).ok().flatten());
        assert!(sheet.is_some_and(|s| s.rows.len() == 1 && s.rows[0]["phone"] == "812"));
    }
}

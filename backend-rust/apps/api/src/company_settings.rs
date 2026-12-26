//! `GET`/`POST /api/company`: the company row the settings pages edit. The pages read all of it and send all of it
//! back, so fields the route does not write are ignored.
//!
//! Meant to differ from the legacy route:
//! - the QRIS listener key and secret are never answered (legacy answers them after a save, to anyone who may edit
//!   settings), and the QRIS fields are written only with `settings.payment`;
//! - a value of the wrong kind is refused;
//! - a new time zone is only stored. The legacy route also rewrites the server's files and clock.

use std::sync::Arc;

use axum::{
    Json,
    body::Bytes,
    extract::State,
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use serde_json::{Map, Value, json};
use sqlx::{MySql, QueryBuilder, Row, mysql::MySqlRow};

use crate::{
    AppState,
    admin::{require, require_admin},
    collector::iso,
    collector_pay::{text, when},
    collector_setoran::now_ms,
    error::ApiError,
    qris_settings::truthy,
};

#[derive(Clone, Copy)]
enum Kind {
    Text,
    Long,
    Int,
    Flag,
    Time,
    Json,
}

/// Every column, in the order the legacy database layer returns them.
const COLUMNS: [(&str, Kind); 50] = [
    ("id", Kind::Text),
    ("name", Kind::Text),
    ("address", Kind::Text),
    ("phone", Kind::Text),
    ("email", Kind::Text),
    ("logo", Kind::Text),
    ("createdAt", Kind::Time),
    ("updatedAt", Kind::Time),
    ("adminPhone", Kind::Text),
    ("baseUrl", Kind::Text),
    ("timezone", Kind::Text),
    ("bankAccounts", Kind::Json),
    ("poweredBy", Kind::Text),
    ("customerIdPrefix", Kind::Text),
    ("speedtestUrl", Kind::Text),
    ("footerAdmin", Kind::Long),
    ("footerCustomer", Kind::Long),
    ("footerTechnician", Kind::Long),
    ("footerAgent", Kind::Long),
    ("footerCollector", Kind::Long),
    ("invoiceGenerateDays", Kind::Int),
    ("gracePeriodDays", Kind::Int),
    ("postpaidIsolirMode", Kind::Long),
    ("isolationEnabled", Kind::Flag),
    ("isolationIpPool", Kind::Text),
    ("isolationServerIp", Kind::Text),
    ("isolationRateLimit", Kind::Text),
    ("isolationRedirectUrl", Kind::Long),
    ("isolationMessage", Kind::Long),
    ("isolationAllowDns", Kind::Flag),
    ("isolationAllowPayment", Kind::Flag),
    ("isolationNotifyWhatsapp", Kind::Flag),
    ("isolationNotifyEmail", Kind::Flag),
    ("isolationWhatsappTemplateId", Kind::Text),
    ("isolationEmailTemplateId", Kind::Text),
    ("isolationHtmlTemplateId", Kind::Text),
    ("pppoeRenewalAnytime", Kind::Flag),
    ("pppoeRenewalDaysBefore", Kind::Int),
    ("referralEnabled", Kind::Flag),
    ("referralRewardAmount", Kind::Int),
    ("referralRewardType", Kind::Text),
    ("referralRewardBoth", Kind::Flag),
    ("referralReferredAmount", Kind::Int),
    ("qrisStaticCode", Kind::Long),
    ("qrisMerchantName", Kind::Text),
    ("qrisEnabled", Kind::Flag),
    ("qrisDeviceKey", Kind::Text),
    ("qrisDeviceSecret", Kind::Text),
    ("qrisUniqueMin", Kind::Int),
    ("qrisUniqueMax", Kind::Int),
];

/// Text fields written as sent; `null` empties them.
const PLAIN: [&str; 11] = [
    "address",
    "phone",
    "email",
    "logo",
    "adminPhone",
    "baseUrl",
    "timezone",
    "poweredBy",
    "footerAdmin",
    "footerCustomer",
    "footerTechnician",
];
const QRIS_TEXT: [&str; 4] = [
    "qrisStaticCode",
    "qrisMerchantName",
    "qrisDeviceKey",
    "qrisDeviceSecret",
];
const FOOTERS: [&str; 4] = [
    "footerAdmin",
    "footerCustomer",
    "footerTechnician",
    "footerAgent",
];
const FOOTER: &str = "Powered by SALFANET RADIUS";

fn refused(status: StatusCode, message: &str) -> Response {
    (status, Json(json!({ "error": message }))).into_response()
}

pub(crate) async fn stored(state: &AppState) -> Result<Option<Map<String, Value>>, sqlx::Error> {
    let list: Vec<String> = COLUMNS
        .iter()
        .map(|(name, kind)| match kind {
            // Enums, long text and JSON are read as text.
            Kind::Long | Kind::Json => format!("CAST({name} AS CHAR) AS {name}"),
            _ => (*name).to_owned(),
        })
        .collect();
    // Only this module's column names go into the statement.
    let row = sqlx::query(sqlx::AssertSqlSafe(format!(
        "SELECT {} FROM companies LIMIT 1",
        list.join(", ")
    )))
    .fetch_optional(&state.pool)
    .await?;
    row.as_ref().map(read_row).transpose()
}

fn read_row(row: &MySqlRow) -> Result<Map<String, Value>, sqlx::Error> {
    COLUMNS
        .iter()
        .map(|&(name, kind)| {
            let value = match kind {
                Kind::Text | Kind::Long => json!(text(row, name)),
                Kind::Int => json!(row.try_get::<Option<i32>, _>(name)?),
                Kind::Flag => json!(row.try_get::<Option<bool>, _>(name)?),
                Kind::Time => iso(when(row, name)),
                Kind::Json => text(row, name)
                    .and_then(|t| serde_json::from_str(&t).ok())
                    .unwrap_or(Value::Null),
            };
            Ok((name.to_owned(), value))
        })
        .collect()
}

/// The row without the listener credentials.
fn without_secrets(mut company: Map<String, Value>) -> Map<String, Value> {
    company.shift_remove("qrisDeviceKey");
    company.shift_remove("qrisDeviceSecret");
    company
}

pub async fn read(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
) -> Result<Response, ApiError> {
    require(&state, &headers, &["settings.view"]).await?;
    Ok(match stored(&state).await {
        Ok(Some(company)) => {
            let set = truthy(company.get("qrisDeviceKey"));
            let mut safe = without_secrets(company);
            safe.insert("qrisDeviceKeySet".to_owned(), json!(set));
            Json(safe).into_response()
        }
        Ok(None) => Json(json!({
            "name": "SALFANET RADIUS",
            "email": "admin@salfanet.com",
            "phone": "+62 812-3456-7890",
            "address": "Jakarta, Indonesia",
            "baseUrl": "http://localhost:3000",
            "adminPhone": "+62 812-3456-7890",
            "timezone": "Asia/Jakarta",
            "logo": null,
            "poweredBy": "SALFANET RADIUS",
            "footerAdmin": FOOTER,
            "footerCustomer": FOOTER,
            "footerTechnician": FOOTER,
            "footerAgent": FOOTER,
            "qrisStaticCode": null,
            "qrisMerchantName": null,
            "qrisEnabled": false,
            "qrisDeviceKey": null,
            "qrisDeviceSecret": null,
        }))
        .into_response(),
        Err(error) => {
            tracing::error!(%error, "company not read");
            refused(
                StatusCode::INTERNAL_SERVER_ERROR,
                "Failed to fetch company settings",
            )
        }
    })
}

enum Set {
    Text(Option<String>),
    Int(i32),
    Flag(Option<bool>),
}

/// A sent text: `Err` for another kind of value.
fn word(value: &Value) -> Result<Option<String>, ()> {
    match value {
        Value::Null => Ok(None),
        Value::String(s) => Ok(Some(s.clone())),
        _ => Err(()),
    }
}

/// JavaScript `parseInt` of a truthy value.
pub(crate) fn days(value: &Value) -> Result<i32, ()> {
    let text = match value {
        Value::Number(n) => n.to_string(),
        Value::String(s) => s.trim_start().to_owned(),
        _ => return Err(()),
    };
    let sign = usize::from(text.starts_with(['+', '-']));
    let digits = text
        .bytes()
        .skip(sign)
        .take_while(u8::is_ascii_digit)
        .count();
    text.get(..sign + digits)
        .and_then(|t| t.parse().ok())
        .ok_or(())
}

/// Only `http(s)` addresses; anything else empties the field.
fn web_address(sent: &str) -> Option<&str> {
    let sent = sent.trim();
    let lower = sent.to_ascii_lowercase();
    let rest = lower
        .strip_prefix("http://")
        .or_else(|| lower.strip_prefix("https://"))?;
    (!rest.is_empty() && !rest.contains(char::is_whitespace)).then_some(sent)
}

/// What a request writes. `creating` adds the legacy defaults of a first save.
fn changes(body: &Value, creating: bool, may_pay: bool) -> Result<Vec<(&'static str, Set)>, ()> {
    let mut set: Vec<(&'static str, Set)> = Vec::new();
    match body.get("name") {
        Some(Value::String(name)) => set.push(("name", Set::Text(Some(name.clone())))),
        None if !creating => {}
        _ => return Err(()),
    }
    for name in PLAIN {
        if creating && FOOTERS.contains(&name) {
            continue;
        }
        if let Some(value) = body.get(name) {
            set.push((name, Set::Text(word(value)?)));
        }
    }
    if creating {
        for name in FOOTERS {
            let value = match body.get(name) {
                Some(Value::String(s)) if !s.is_empty() => s.clone(),
                other if !truthy(other) => FOOTER.to_owned(),
                _ => return Err(()),
            };
            set.push((name, Set::Text(Some(value))));
        }
    } else if let Some(value) = body.get("footerAgent") {
        set.push(("footerAgent", Set::Text(word(value)?)));
    }
    // Emptied when not sent, as legacy does.
    let prefix = body.get("customerIdPrefix").map_or(Ok(None), word)?;
    set.push(("customerIdPrefix", Set::Text(prefix)));
    if let Some(Value::String(url)) = body.get("speedtestUrl") {
        let url = web_address(url).map(str::to_owned);
        set.push(("speedtestUrl", Set::Text(url)));
    }
    // A list, or the list written out as text. `null` leaves what is stored.
    match body.get("bankAccounts") {
        None | Some(Value::Null) => {}
        Some(Value::String(s)) if !s.is_empty() => {
            let list = serde_json::from_str::<Value>(s).unwrap_or_else(|_| json!([]));
            if !list.is_null() {
                set.push(("bankAccounts", Set::Text(Some(list.to_string()))));
            }
        }
        Some(value) => set.push(("bankAccounts", Set::Text(Some(value.to_string())))),
    }
    match body.get("invoiceGenerateDays") {
        value if truthy(value) => {
            let value = value.ok_or(())?;
            set.push(("invoiceGenerateDays", Set::Int(days(value)?)));
        }
        _ => {}
    }
    if may_pay {
        for name in QRIS_TEXT {
            match body.get(name) {
                None | Some(Value::Null) => {}
                Some(value) => set.push((name, Set::Text(word(value)?))),
            }
        }
        match body.get("qrisEnabled") {
            None | Some(Value::Null) => {}
            Some(Value::Bool(flag)) => set.push(("qrisEnabled", Set::Flag(Some(*flag)))),
            Some(_) => return Err(()),
        }
    }
    Ok(set)
}

pub async fn save(
    State(state): State<Arc<AppState>>,
    headers: HeaderMap,
    bytes: Bytes,
) -> Result<Response, ApiError> {
    let (_, permissions) = require_admin(&state, &headers, &["settings.edit"]).await?;
    let failed = || {
        refused(
            StatusCode::INTERNAL_SERVER_ERROR,
            "Failed to save company settings",
        )
    };
    let body = match serde_json::from_slice::<Value>(&bytes) {
        Ok(body @ Value::Object(_)) => body,
        _ => return Ok(failed()),
    };
    Ok(
        match store(&state, &body, permissions.allows("settings.payment")).await {
            Ok(Some(company)) => Json(without_secrets(company)).into_response(),
            Ok(None) => failed(),
            Err(error) => {
                tracing::error!(%error, "company not saved");
                failed()
            }
        },
    )
}

/// `None` when the request holds a value the row cannot take.
async fn store(
    state: &AppState,
    body: &Value,
    may_pay: bool,
) -> Result<Option<Map<String, Value>>, sqlx::Error> {
    let existing: Option<String> = sqlx::query_scalar("SELECT id FROM companies LIMIT 1")
        .fetch_optional(&state.pool)
        .await?;
    let Ok(set) = changes(body, existing.is_none(), may_pay) else {
        return Ok(None);
    };
    let now = now_ms();
    // Column names come from this module, never from the request.
    let mut query = if let Some(id) = &existing {
        let mut update = QueryBuilder::<MySql>::new("UPDATE companies SET updatedAt = ");
        update.push_bind(now);
        for (column, value) in set {
            update.push(", ").push(column).push(" = ");
            match value {
                Set::Text(v) => update.push_bind(v),
                Set::Int(v) => update.push_bind(v),
                Set::Flag(v) => update.push_bind(v),
            };
        }
        update.push(" WHERE id = ").push_bind(id.clone());
        update
    } else {
        let mut insert =
            QueryBuilder::<MySql>::new("INSERT INTO companies (id, createdAt, updatedAt");
        for (column, _) in &set {
            insert.push(", ").push(*column);
        }
        insert.push(") VALUES (");
        let mut values = insert.separated(", ");
        values
            .push_bind(uuid::Uuid::new_v4().to_string())
            .push_bind(now)
            .push_bind(now);
        for (_, value) in set {
            match value {
                Set::Text(v) => values.push_bind(v),
                Set::Int(v) => values.push_bind(v),
                Set::Flag(v) => values.push_bind(v),
            };
        }
        insert.push(")");
        insert
    };
    query.build().execute(&state.pool).await?;
    stored(state).await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn written(body: &Value, may_pay: bool) -> Vec<&'static str> {
        changes(body, false, may_pay)
            .map(|set| set.into_iter().map(|(name, _)| name).collect())
            .unwrap_or_default()
    }

    #[test]
    fn qris_fields_need_the_payment_permission() {
        let body = json!({ "qrisDeviceSecret": "x", "qrisEnabled": true, "gracePeriodDays": 3 });
        assert_eq!(written(&body, false), ["customerIdPrefix"]);
        assert_eq!(
            written(&body, true),
            ["customerIdPrefix", "qrisDeviceSecret", "qrisEnabled"]
        );
    }

    #[test]
    fn values_are_read_like_legacy() {
        assert_eq!(days(&json!("14 hari")), Ok(14));
        assert_eq!(days(&json!(7.9)), Ok(7));
        assert_eq!(days(&json!("x")), Err(()));
        assert_eq!(web_address(" HTTPS://a.test/x "), Some("HTTPS://a.test/x"));
        assert_eq!(web_address("ftp://a.test"), None);
        assert_eq!(web_address("http://a b"), None);
        assert!(changes(&json!({ "name": null }), false, false).is_err());
        assert!(changes(&json!({}), true, false).is_err());
    }
}

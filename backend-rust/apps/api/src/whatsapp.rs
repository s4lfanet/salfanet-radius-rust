//! `WhatsAppService.sendMessage`: one message through the active providers in order of priority, the next one when
//! one fails, and a `whatsapp_history` row for every attempt.

use salfanet_integrations::whatsapp::{Client, Provider, clean_phone};
use serde_json::json;
use sqlx::{MySqlPool, Row};

use crate::{collector_pay::text, collector_setoran::now_ms, collector_users::render};

/// The error is the text the legacy code throws, which some routes pass on to the client.
pub(crate) async fn send_message(
    pool: &MySqlPool,
    client: &Client,
    phone: &str,
    message: &str,
) -> Result<(), String> {
    let rows = sqlx::query(
        "SELECT name, type, apiKey, apiUrl, senderNumber, templateName, templateLang
           FROM whatsapp_providers WHERE isActive = 1 ORDER BY priority ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::error!(%error, "could not read the WhatsApp providers");
        "Internal server error".to_owned()
    })?;
    if rows.is_empty() {
        return Err("No active WhatsApp providers configured".to_owned());
    }
    let phone = clean_phone(phone);
    let mut last = String::new();
    for row in &rows {
        let field = |name: &str| row.try_get::<String, _>(name).unwrap_or_default();
        let provider = Provider {
            name: field("name"),
            kind: field("type"),
            api_key: field("apiKey"),
            api_url: field("apiUrl"),
            sender: text(row, "senderNumber"),
            template_name: text(row, "templateName"),
            template_lang: text(row, "templateLang"),
        };
        let result = client.send(&provider, &phone, message).await;
        let (status, response) = match &result {
            Ok(answer) => ("sent", answer.to_string()),
            Err(error) => ("failed", json!({ "error": error }).to_string()),
        };
        log(pool, &phone, message, status, &response, &provider).await;
        match result {
            Ok(_) => return Ok(()),
            Err(error) => {
                tracing::warn!(provider = %provider.name, kind = %provider.kind, "WhatsApp provider failed");
                last = error;
            }
        }
    }
    Err(format!("All WhatsApp providers failed. Last error: {last}"))
}

/// `sendOtpMessage`: the admin's "otp-login" template, signed with the company's own name.
pub(crate) async fn send_otp(
    pool: &MySqlPool,
    client: &Client,
    phone: &str,
    code: &str,
    minutes: i64,
) -> Result<(), String> {
    const DEFAULT: &str = "Kode OTP Anda: {{otpCode}}\n\nBerlaku {{expiryMinutes}} menit.\nJangan bagikan kode ini kepada siapapun.\n\n- {{companyName}}";
    let template = template(pool, "otp-login").await;
    let company: Option<Option<String>> = sqlx::query_scalar("SELECT name FROM companies LIMIT 1")
        .fetch_optional(pool)
        .await
        .map_err(|error| {
            tracing::error!(%error, "could not read the company name");
            "Internal server error".to_owned()
        })?;
    let company = company
        .flatten()
        .map(|n| n.trim().to_owned())
        .filter(|n| !n.is_empty())
        .unwrap_or_else(|| "Layanan Internet".to_owned());
    let message = render(
        template.as_deref().unwrap_or(DEFAULT),
        &[
            ("otpCode", code.to_owned()),
            ("expiryMinutes", minutes.to_string()),
            ("companyName", company),
        ],
    );
    send_message(pool, client, phone, &message).await
}

/// `getTemplate`: an unreadable or empty template counts as none.
pub(crate) async fn template(pool: &MySqlPool, kind: &str) -> Option<String> {
    sqlx::query_scalar::<_, String>(
        "SELECT message FROM whatsapp_templates WHERE type = ? AND isActive = 1 LIMIT 1",
    )
    .bind(kind)
    .fetch_optional(pool)
    .await
    .ok()
    .flatten()
    .filter(|m| !m.is_empty())
}

/// A row that cannot be written never stops the sending.
async fn log(
    pool: &MySqlPool,
    phone: &str,
    message: &str,
    status: &str,
    response: &str,
    provider: &Provider,
) {
    let stored = sqlx::query(
        "INSERT INTO whatsapp_history (id, phone, message, status, response, providerName, providerType, sentAt)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?)",
    )
    .bind(uuid::Uuid::new_v4().to_string())
    .bind(phone)
    .bind(message)
    .bind(status)
    .bind(response)
    .bind(&provider.name)
    .bind(&provider.kind)
    .bind(now_ms())
    .execute(pool)
    .await;
    if let Err(error) = stored {
        tracing::warn!(%error, "could not store the WhatsApp history row");
    }
}

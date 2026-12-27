//! `WhatsAppService.sendMessage`: one message through the active providers in order of priority, the next one when
//! one certainly fails, and a `whatsapp_history` row for every attempt.

use salfanet_integrations::whatsapp::{Client, Provider, clean_phone};
use serde_json::{Value, json};
use sqlx::{MySqlPool, Row, mysql::MySqlRow};

use crate::{collector_pay::text, collector_setoran::now_ms, collector_users::render};

/// The error is the text the legacy code throws, which some routes pass on to the client.
pub(crate) async fn send_message(
    pool: &MySqlPool,
    client: &Client,
    phone: &str,
    message: &str,
) -> Result<(), String> {
    send_reported(pool, client, phone, message)
        .await
        .map(|_| ())
        .map_err(|failure| failure.message)
}

/// The provider that delivered, its answer and every attempt made.
pub(crate) struct Delivered {
    pub provider: String,
    pub response: Value,
    pub attempts: Vec<Value>,
}

/// `attempts` is empty when no provider was tried.
pub(crate) struct Failed {
    pub message: String,
    pub attempts: Vec<Value>,
}

/// `send_message` with what the legacy service answers about each attempt.
pub(crate) async fn send_reported(
    pool: &MySqlPool,
    client: &Client,
    phone: &str,
    message: &str,
) -> Result<Delivered, Failed> {
    let none = |message: &str| Failed {
        message: message.to_owned(),
        attempts: Vec::new(),
    };
    let rows = sqlx::query(
        "SELECT name, type, apiKey, apiUrl, senderNumber, templateName, templateLang
           FROM whatsapp_providers WHERE isActive = 1 ORDER BY priority ASC",
    )
    .fetch_all(pool)
    .await
    .map_err(|error| {
        tracing::error!(%error, "could not read the WhatsApp providers");
        none("Internal server error")
    })?;
    if rows.is_empty() {
        return Err(none("No active WhatsApp providers configured"));
    }
    let phone = clean_phone(phone);
    let mut last = String::new();
    let mut attempts = Vec::new();
    for row in &rows {
        let provider = provider_of(row);
        let result = client.send(&provider, &phone, message).await;
        let result = result.map_err(|error| {
            let message = if error.uncertain {
                format!(
                    "Belum pasti terkirim, cek ponsel tujuan sebelum kirim ulang. {}",
                    error.message
                )
            } else {
                error.message
            };
            (message, error.uncertain)
        });
        let (status, response) = match &result {
            Ok(answer) => ("sent", answer.to_string()),
            Err((error, _)) => ("failed", json!({ "error": error }).to_string()),
        };
        log(pool, &phone, message, status, &response, &provider).await;
        match result {
            Ok(response) => {
                attempts.push(json!({
                    "provider": provider.name, "type": provider.kind, "success": true, "response": response,
                }));
                return Ok(Delivered {
                    provider: provider.name,
                    response,
                    attempts,
                });
            }
            Err((error, uncertain)) => {
                tracing::warn!(provider = %provider.name, kind = %provider.kind, "WhatsApp provider failed");
                attempts.push(json!({
                    "provider": provider.name, "type": provider.kind, "success": false, "error": error,
                }));
                // The next provider is not tried when this one may have delivered.
                if uncertain {
                    return Err(Failed {
                        message: error,
                        attempts,
                    });
                }
                last = error;
            }
        }
    }
    Err(Failed {
        message: format!("All WhatsApp providers failed. Last error: {last}"),
        attempts,
    })
}

/// A provider from a row with the columns of `whatsapp_providers`.
pub(crate) fn provider_of(row: &MySqlRow) -> Provider {
    let field = |name: &str| row.try_get::<String, _>(name).unwrap_or_default();
    Provider {
        name: field("name"),
        kind: field("type"),
        api_key: field("apiKey"),
        api_url: field("apiUrl"),
        sender: text(row, "senderNumber"),
        template_name: text(row, "templateName"),
        template_lang: text(row, "templateLang"),
    }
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

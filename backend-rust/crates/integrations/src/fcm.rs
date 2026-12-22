//! Firebase Cloud Messaging for the phone apps: one message to many device tokens, as `firebase-admin` sends it for
//! the legacy `fcm-push.service.ts` (HTTP v1 API, one request per token).
//!
//! Tokens and the service account never appear in a log line.

use std::{
    path::PathBuf,
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use jsonwebtoken::{Algorithm, EncodingKey, Header};
use secrecy::{ExposeSecret, SecretString};
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use tokio::{sync::Semaphore, task::JoinSet};

const TOKEN_URL: &str = "https://oauth2.googleapis.com/token";
const SEND_HOST: &str = "https://fcm.googleapis.com";
const SCOPE: &str = "https://www.googleapis.com/auth/firebase.messaging";
const TIMEOUT: Duration = Duration::from_secs(15);
const MAX_CONCURRENT: usize = 20;
/// Tries per message when Google is busy or the line drops.
const TRIES: u32 = 4;
/// An access token is renewed this long before it ends.
const MARGIN: Duration = Duration::from_secs(300);

/// Where the service account comes from.
pub enum Source {
    Json(SecretString),
    /// A directory with `service-account.json`; an upload there takes effect without a restart.
    Directory(PathBuf),
}

#[derive(Deserialize)]
struct Account {
    #[serde(rename = "type")]
    kind: String,
    project_id: String,
    client_email: String,
    private_key: SecretString,
}

impl Account {
    fn parse(text: &str) -> Option<Self> {
        let account: Self = serde_json::from_str(text).ok()?;
        // The project id goes into the address of the request.
        let clean = !account.project_id.is_empty()
            && account
                .project_id
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b':' | b'_'));
        (account.kind == "service_account"
            && clean
            && !account.client_email.is_empty()
            && !account.private_key.expose_secret().is_empty())
        .then_some(account)
    }
}

#[derive(Serialize)]
struct Claims<'a> {
    iss: &'a str,
    scope: &'a str,
    aud: &'a str,
    iat: u64,
    exp: u64,
}

struct Access {
    /// Which account it belongs to.
    email: String,
    token: SecretString,
    until: Instant,
}

/// What every device gets.
pub struct Message {
    pub title: String,
    pub body: String,
    /// The Android notification channel of the app.
    pub channel: String,
    pub data: Vec<(String, String)>,
}

/// A device: the id of its row, and its token.
pub struct Device {
    pub id: String,
    pub token: String,
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub sent: usize,
    pub failed: usize,
    /// Rows whose token no longer exists: the app was removed or got a new one.
    pub stale: Vec<String>,
}

#[derive(Debug, PartialEq, Eq)]
enum Delivery {
    Sent,
    Stale,
    Failed,
}

#[derive(Debug, thiserror::Error)]
enum Error {
    #[error("the service account key cannot sign")]
    Key,
    #[error("Google refused the service account (HTTP {0})")]
    Refused(u16),
    #[error("Google could not be reached")]
    Unreachable,
}

pub struct Client {
    http: reqwest::Client,
    source: Source,
    token_url: String,
    send_host: String,
    access: tokio::sync::Mutex<Option<Access>>,
}

fn message_json(message: &Message, token: &str) -> Value {
    let data: Map<String, Value> = message
        .data
        .iter()
        .map(|(k, v)| (k.clone(), json!(v)))
        .collect();
    json!({
        "validate_only": false,
        "message": {
            "token": token,
            "notification": { "title": message.title, "body": message.body },
            "data": data,
            "android": {
                "priority": "high",
                "notification": { "channel_id": message.channel, "sound": "notif_simple" },
            },
        },
    })
}

/// Whether Google says the token is gone, in the same terms as `firebase-admin`.
fn is_stale(answer: &Value) -> bool {
    let error = &answer["error"];
    let detail = error["details"]
        .as_array()
        .into_iter()
        .flatten()
        .find_map(|d| d["errorCode"].as_str());
    matches!(
        detail.or_else(|| error["status"].as_str()),
        Some("UNREGISTERED" | "NOT_FOUND")
    )
}

impl Client {
    /// `test_url` replaces Google by a stand-in; the caller makes sure it is on this machine.
    pub fn new(source: Source, test_url: Option<String>) -> Result<Self, reqwest::Error> {
        let (token_url, send_host) = match test_url {
            Some(url) => (format!("{url}/token"), url),
            None => (TOKEN_URL.to_owned(), SEND_HOST.to_owned()),
        };
        Ok(Self {
            http: reqwest::Client::builder()
                .no_proxy()
                .redirect(reqwest::redirect::Policy::none())
                .timeout(TIMEOUT)
                .build()?,
            source,
            token_url,
            send_host,
            access: tokio::sync::Mutex::new(None),
        })
    }

    /// `None` when no usable service account is set up, which is normal: the apps then poll.
    async fn account(&self) -> Option<Account> {
        match &self.source {
            Source::Json(text) => Account::parse(text.expose_secret()),
            Source::Directory(directory) => {
                let text = tokio::fs::read_to_string(directory.join("service-account.json"))
                    .await
                    .ok()?;
                let account = Account::parse(&text);
                if account.is_none() {
                    tracing::warn!("service-account.json is not a Firebase service account");
                }
                account
            }
        }
    }

    async fn access_token(&self, account: &Account) -> Result<SecretString, Error> {
        let mut kept = self.access.lock().await;
        if let Some(access) = kept.as_ref()
            && access.email == account.client_email
            && access.until > Instant::now()
        {
            return Ok(access.token.clone());
        }
        *kept = None;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0, |d| d.as_secs());
        let key = EncodingKey::from_rsa_pem(account.private_key.expose_secret().as_bytes())
            .map_err(|_| Error::Key)?;
        let assertion = jsonwebtoken::encode(
            &Header::new(Algorithm::RS256),
            &Claims {
                iss: &account.client_email,
                scope: SCOPE,
                aud: TOKEN_URL,
                iat: now,
                exp: now + 3600,
            },
            &key,
        )
        .map_err(|_| Error::Key)?;
        let body = url::form_urlencoded::Serializer::new(String::new())
            .append_pair("grant_type", "urn:ietf:params:oauth:grant-type:jwt-bearer")
            .append_pair("assertion", &assertion)
            .finish();
        let response = self
            .http
            .post(&self.token_url)
            .header("Content-Type", "application/x-www-form-urlencoded")
            .body(body)
            .send()
            .await
            .map_err(|_| Error::Unreachable)?;
        let status = response.status().as_u16();
        let text = response.text().await.map_err(|_| Error::Unreachable)?;
        let answer: Value = serde_json::from_str(&text).unwrap_or(Value::Null);
        let Some(token) = answer["access_token"].as_str().filter(|_| status == 200) else {
            return Err(Error::Refused(status));
        };
        let token = SecretString::from(token.to_owned());
        let life = Duration::from_secs(answer["expires_in"].as_u64().unwrap_or(3600));
        *kept = Some(Access {
            email: account.client_email.clone(),
            token: token.clone(),
            until: Instant::now() + life.saturating_sub(MARGIN),
        });
        Ok(token)
    }

    async fn deliver(&self, url: &str, access: &SecretString, body: String) -> Delivery {
        for attempt in 0..TRIES {
            if attempt > 0 {
                tokio::time::sleep(Duration::from_millis(500 << (attempt - 1))).await;
            }
            let answer = self
                .http
                .post(url)
                .bearer_auth(access.expose_secret())
                .header("Content-Type", "application/json")
                .body(body.clone())
                .send()
                .await;
            let Ok(response) = answer else {
                continue;
            };
            let status = response.status().as_u16();
            if status == 503 {
                continue;
            }
            if (200..300).contains(&status) {
                return Delivery::Sent;
            }
            let answer: Value = response
                .text()
                .await
                .ok()
                .and_then(|t| serde_json::from_str(&t).ok())
                .unwrap_or(Value::Null);
            if is_stale(&answer) {
                return Delivery::Stale;
            }
            if status == 401 {
                *self.access.lock().await = None;
            }
            tracing::warn!(status, reason = ?answer["error"]["status"].as_str(), "FCM refused a message");
            return Delivery::Failed;
        }
        tracing::warn!("FCM could not be reached");
        Delivery::Failed
    }

    /// Sends to every device. Never an error: a push that fails must not undo what it tells about.
    pub async fn send(self: &Arc<Self>, devices: Vec<Device>, message: &Message) -> Outcome {
        if devices.is_empty() {
            return Outcome::default();
        }
        let Some(account) = self.account().await else {
            return Outcome::default();
        };
        let access = match self.access_token(&account).await {
            Ok(access) => access,
            Err(error) => {
                tracing::error!(%error, "FCM sign-in failed");
                return Outcome {
                    failed: devices.len(),
                    ..Outcome::default()
                };
            }
        };
        let url: Arc<str> = format!(
            "{}/v1/projects/{}/messages:send",
            self.send_host, account.project_id
        )
        .into();
        let permits = Arc::new(Semaphore::new(MAX_CONCURRENT));
        let mut tasks = JoinSet::new();
        for device in devices {
            let body = message_json(message, &device.token).to_string();
            let (client, url, access, permits) = (
                Arc::clone(self),
                Arc::clone(&url),
                access.clone(),
                Arc::clone(&permits),
            );
            tasks.spawn(async move {
                // The semaphore is never closed.
                let _permit = permits.acquire_owned().await;
                (device.id, client.deliver(&url, &access, body).await)
            });
        }
        let mut outcome = Outcome::default();
        while let Some(result) = tasks.join_next().await {
            match result {
                Ok((_, Delivery::Sent)) => outcome.sent += 1,
                Ok((id, Delivery::Stale)) => {
                    outcome.failed += 1;
                    outcome.stale.push(id);
                }
                Ok((_, Delivery::Failed)) | Err(_) => outcome.failed += 1,
            }
        }
        outcome
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn only_a_service_account_with_a_plain_project_is_accepted() {
        let account = |kind: &str, project: &str| {
            json!({ "type": kind, "project_id": project, "client_email": "a@b", "private_key": "k" })
                .to_string()
        };
        assert!(Account::parse(&account("service_account", "salfa-1")).is_some());
        assert!(Account::parse(&account("authorized_user", "salfa-1")).is_none());
        assert!(Account::parse(&account("service_account", "../x")).is_none());
        assert!(Account::parse(&account("service_account", "")).is_none());
        assert!(Account::parse("{").is_none());
    }

    #[test]
    fn the_message_has_the_shape_of_firebase_admin() {
        let message = Message {
            title: "T".into(),
            body: "B".into(),
            channel: "salfanet_admin_v2".into(),
            data: vec![("url".into(), "/admin".into())],
        };
        assert_eq!(
            message_json(&message, "tok").to_string(),
            r#"{"validate_only":false,"message":{"token":"tok","notification":{"title":"T","body":"B"},"data":{"url":"/admin"},"android":{"priority":"high","notification":{"channel_id":"salfanet_admin_v2","sound":"notif_simple"}}}}"#
        );
    }

    #[test]
    fn only_a_missing_token_counts_as_stale() {
        let error = |status: &str, detail: Option<&str>| {
            let details = detail.map(|d| json!([{ "@type": "x" }, { "errorCode": d }]));
            json!({ "error": { "status": status, "details": details } })
        };
        assert!(is_stale(&error("NOT_FOUND", Some("UNREGISTERED"))));
        assert!(is_stale(&error("NOT_FOUND", None)));
        assert!(!is_stale(&error(
            "INVALID_ARGUMENT",
            Some("INVALID_ARGUMENT")
        )));
        assert!(!is_stale(&error(
            "PERMISSION_DENIED",
            Some("SENDER_ID_MISMATCH")
        )));
        assert!(!is_stale(&Value::Null));
    }

    #[tokio::test]
    async fn nothing_is_sent_without_an_account_and_a_bad_key_fails() {
        let device = || {
            vec![Device {
                id: "1".into(),
                token: "t".into(),
            }]
        };
        let message = Message {
            title: String::new(),
            body: String::new(),
            channel: "c".into(),
            data: Vec::new(),
        };
        let none = Client::new(Source::Directory("/nonexistent".into()), None).unwrap();
        assert_eq!(
            Arc::new(none).send(device(), &message).await,
            Outcome::default()
        );
        let account = json!({ "type": "service_account", "project_id": "p", "client_email": "a@b", "private_key": "x" });
        let bad = Client::new(
            Source::Json(SecretString::from(account.to_string())),
            Some("http://127.0.0.1:1".into()),
        )
        .unwrap();
        let outcome = Arc::new(bad).send(device(), &message).await;
        assert_eq!((outcome.sent, outcome.failed), (0, 1));
    }
}

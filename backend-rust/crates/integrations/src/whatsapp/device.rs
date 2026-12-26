//! The QR code to link a device and the restart of its session: the `qr` and `restart` routes of the legacy backend.

use std::time::Duration;

use reqwest::{Method, RequestBuilder};
use serde_json::{Map, Value, json};
use url::Url;

use super::{Client, Provider, truthy_text};

const BAILEYS_WAIT: Duration = Duration::from_secs(10);
const LINKED: &str = "✅ Device sudah tersambung! Session status:";

/// What the QR page gets: the picture itself, or a status and a JSON body.
pub enum Qr {
    Png(Vec<u8>),
    Json(u16, Value),
}

struct Raw {
    status: u16,
    body: Vec<u8>,
}

impl Raw {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// The body as JSON, as text when it is not JSON.
    fn data(&self) -> Value {
        serde_json::from_slice(&self.body)
            .unwrap_or_else(|_| Value::String(String::from_utf8_lossy(&self.body).into_owned()))
    }

    /// The legacy route asks for a picture as bytes, so it never sees the message of a refusal.
    fn picture(self) -> Result<Qr, String> {
        if self.ok() {
            return Ok(Qr::Png(self.body));
        }
        Err(format!("Request failed with status code {}", self.status))
    }

    fn accepted(self) -> Result<Self, String> {
        if self.ok() {
            return Ok(self);
        }
        Err(truthy_text(self.data().get("message"))
            .unwrap_or_else(|| format!("Request failed with status code {}", self.status)))
    }
}

/// An object without the fields that have no value.
fn present<const N: usize>(fields: [(&str, Option<Value>); N]) -> Value {
    let map: Map<String, Value> = fields
        .into_iter()
        .filter_map(|(name, value)| value.map(|v| (name.to_owned(), v)))
        .collect();
    Value::Object(map)
}

impl Client {
    /// `Err` is the detail of a gateway that could not be asked.
    pub async fn qr(&self, p: &Provider) -> Result<Qr, String> {
        match p.kind.as_str() {
            "mpwa" => self.mpwa_qr(p).await,
            "waha" => self.waha_qr(p).await,
            "gowa" => self.gowa_qr(p).await,
            "baileys" => self.baileys_qr().await,
            other => Ok(Qr::Json(
                400,
                json!({ "error": format!("QR code not supported for {other}") }),
            )),
        }
    }

    /// Ends the session and starts a new one. Only for `waha`, `gowa` and `baileys`.
    pub async fn restart(&self, p: &Provider) -> Result<(), String> {
        match p.kind.as_str() {
            "waha" => {
                let post = |action: &str| {
                    self.post_json(
                        &format!("{}/api/sessions/default/{action}", p.api_url),
                        &json!({}),
                    )
                    .map(|r| r.header("X-Api-Key", &p.api_key))
                };
                // A session that was never linked cannot be logged out.
                if let Ok(request) = post("logout") {
                    let _ = self.raw(request).await.and_then(Raw::accepted);
                }
                tokio::time::sleep(Duration::from_secs(1)).await;
                self.raw(post("restart")?).await?.accepted()?;
                tokio::time::sleep(Duration::from_secs(3)).await;
            }
            "gowa" => {
                let get = |path: &str| self.gowa_get(p, &format!("{}{path}", p.api_url));
                if let Ok(request) = get("/app/logout") {
                    let _ = self.raw(request).await.and_then(Raw::accepted);
                }
                tokio::time::sleep(Duration::from_secs(2)).await;
                self.raw(get("/app/reconnect")?).await?.accepted()?;
                tokio::time::sleep(Duration::from_secs(2)).await;
            }
            "baileys" => {
                let url = format!("http://127.0.0.1:{}/restart", self.baileys_port);
                let request = self.request(Method::POST, &url)?.timeout(BAILEYS_WAIT);
                let answer = self.raw(request).await?;
                if !answer.ok() {
                    return Err(format!(
                        "Baileys restart error: {}",
                        String::from_utf8_lossy(&answer.body)
                    ));
                }
                tokio::time::sleep(Duration::from_millis(2500)).await;
            }
            other => return Err(format!("Unsupported provider type: {other}")),
        }
        Ok(())
    }

    async fn raw(&self, request: RequestBuilder) -> Result<Raw, String> {
        let text_of = |error: reqwest::Error| {
            let timed_out = error.is_timeout();
            tracing::warn!(error = %error.without_url(), "WhatsApp gateway call failed");
            if timed_out {
                "The operation was aborted due to timeout".to_owned()
            } else {
                "fetch failed".to_owned()
            }
        };
        let response = request.send().await.map_err(text_of)?;
        let status = response.status().as_u16();
        let body = response.bytes().await.map_err(text_of)?.to_vec();
        Ok(Raw { status, body })
    }

    fn gowa_get(&self, p: &Provider, url: &str) -> Result<RequestBuilder, String> {
        let request = self.request(Method::GET, url)?;
        Ok(match p.api_key.split_once(':') {
            Some((user, password)) => request.basic_auth(user, Some(password)),
            None => request,
        })
    }

    async fn mpwa_qr(&self, p: &Provider) -> Result<Qr, String> {
        let url = format!(
            "{}/generate-qr?api_key={}&device={}&force=1",
            p.api_url,
            p.api_key,
            p.sender.as_deref().unwrap_or("null")
        );
        // The address holds the key, so a bad one is not echoed.
        let url = Url::parse(&url).map_err(|_| "Invalid URL".to_owned())?;
        let data = self.raw(self.http.get(url)).await?.accepted()?.data();
        if data.is_null() {
            return Err("Cannot read properties of null".to_owned());
        }
        if data["status"] == false || truthy_text(data.get("error")).is_some() {
            let error = ["msg", "message", "error"]
                .into_iter()
                .find_map(|name| data.get(name).filter(|v| truthy_text(Some(v)).is_some()))
                .cloned()
                .unwrap_or_else(|| json!("Unknown MPWA error"));
            return Ok(Qr::Json(
                400,
                json!({ "error": error, "mpwaResponse": data }),
            ));
        }
        Ok(Qr::Json(200, data))
    }

    /// Unlike the legacy route, which reads a refusal as bytes, the session state of a 422 is understood.
    async fn waha_qr(&self, p: &Provider) -> Result<Qr, String> {
        let request = self
            .request(Method::GET, &format!("{}/api/default/auth/qr", p.api_url))?
            .header("X-Api-Key", &p.api_key);
        let answer = self.raw(request).await?;
        if answer.status == 422 {
            let data = answer.data();
            let message = match data["status"].as_str() {
                Some("WORKING") => format!("{LINKED} WORKING"),
                Some("STOPPED") => {
                    "⚠️ Session stopped. Gunakan tombol \"Restart Session\" terlebih dahulu."
                        .to_owned()
                }
                _ => "Session tidak dalam status SCAN_QR_CODE.".to_owned(),
            };
            return Ok(Qr::Json(
                422,
                present([
                    ("error", Some(json!(message))),
                    ("status", data.get("status").cloned()),
                    ("details", Some(data.clone())),
                ]),
            ));
        }
        answer.picture()
    }

    async fn gowa_qr(&self, p: &Provider) -> Result<Qr, String> {
        let request = self.gowa_get(p, &format!("{}/app/login", p.api_url))?;
        let data = self.raw(request).await?.accepted()?.data();
        let link = data["results"]["qr_link"]
            .as_str()
            .filter(|l| !l.is_empty());
        if let (true, Some(link)) = (data["code"] == "SUCCESS", link) {
            // The login goes only to the gateway's own address, not to wherever the link points.
            let same = Url::parse(link)
                .ok()
                .zip(Url::parse(&p.api_url).ok())
                .is_some_and(|(a, b)| a.origin() == b.origin());
            let request = if same {
                self.gowa_get(p, link)?
            } else {
                self.request(Method::GET, link)?
            };
            return self.raw(request).await?.picture();
        }
        if data["code"] == "ALREADY_LOGGED_IN" {
            return Ok(Qr::Json(
                422,
                present([
                    ("error", Some(json!(format!("{LINKED} Connected")))),
                    ("alreadyConnected", Some(json!(true))),
                    ("message", data.get("message").cloned()),
                ]),
            ));
        }
        let message = data
            .get("message")
            .filter(|v| truthy_text(Some(v)).is_some())
            .cloned()
            .unwrap_or_else(|| json!("Failed to get QR code"));
        Ok(Qr::Json(400, json!({ "error": message })))
    }

    async fn baileys_qr(&self) -> Result<Qr, String> {
        let url = format!("http://127.0.0.1:{}/qr", self.baileys_port);
        let request = self.request(Method::GET, &url)?.timeout(BAILEYS_WAIT);
        let answer = self.raw(request).await?;
        let parsed = serde_json::from_slice::<Value>(&answer.body);
        let invalid = || "Gateway answer is not valid JSON".to_owned();
        if answer.status == 422 {
            let data = parsed.map_err(|_| invalid())?;
            return Ok(Qr::Json(
                422,
                present([
                    ("error", Some(json!("✅ Device sudah tersambung!"))),
                    ("alreadyConnected", Some(json!(true))),
                    ("status", data.get("status").cloned()),
                ]),
            ));
        }
        if !answer.ok() {
            let data = parsed.unwrap_or_else(|_| json!({}));
            let message = |fallback: &str| {
                data.get("message")
                    .filter(|v| truthy_text(Some(v)).is_some())
                    .cloned()
                    .unwrap_or_else(|| json!(fallback))
            };
            return Ok(if data["status"] == "WAITING" {
                Qr::Json(
                    202,
                    json!({ "waiting": true, "message": message("QR Code belum siap, coba lagi...") }),
                )
            } else {
                Qr::Json(400, json!({ "error": message("Baileys service error") }))
            });
        }
        Ok(Qr::Json(200, parsed.map_err(|_| invalid())?))
    }
}

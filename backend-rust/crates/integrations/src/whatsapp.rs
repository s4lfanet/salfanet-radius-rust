//! WhatsApp gateways: one text message through one provider, with the requests and the error texts of the legacy
//! `whatsapp.service.ts`, `meta-cloud.ts`, `wa-bsp.ts` and `gokachat.ts`. Failover and the history table are the
//! caller's work. Errors never carry a request URL: two gateways take their key in the query string.

use std::cell::Cell;
use std::time::Duration;

use reqwest::{Method, RequestBuilder};
use serde_json::{Map, Value, json};
use url::Url;

mod device;
pub use device::Qr;

/// The legacy code sets no limit for most gateways and so waits up to five minutes. A shorter wait risks a message
/// that was delivered but counted as failed, and then sent again by the next provider.
const LONG_TIMEOUT: Duration = Duration::from_secs(300);
const BAILEYS_TIMEOUT: Duration = Duration::from_secs(30);
const OFFICIAL_TIMEOUT: Duration = Duration::from_secs(20);

/// One row of `whatsapp_providers`.
pub struct Provider {
    pub name: String,
    pub kind: String,
    pub api_key: String,
    pub api_url: String,
    pub sender: Option<String>,
    pub template_name: Option<String>,
    pub template_lang: Option<String>,
}

impl Provider {
    fn sender(&self) -> &str {
        self.sender.as_deref().unwrap_or("").trim()
    }

    fn template(&self) -> Option<&str> {
        self.template_name
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
    }

    fn lang(&self) -> &str {
        self.template_lang
            .as_deref()
            .map(str::trim)
            .filter(|t| !t.is_empty())
            .unwrap_or("id")
    }

    /// The address without trailing slashes.
    fn base(&self) -> &str {
        self.api_url.trim_end_matches('/')
    }
}

/// The outcome of `Client::test`. `response` is absent when the gateway gave no answer to show.
pub struct Tested {
    pub success: bool,
    pub response: Option<Value>,
    pub error: Option<String>,
}

impl Tested {
    fn failed(error: String) -> Self {
        Self {
            success: false,
            response: None,
            error: Some(error),
        }
    }
}

/// Where the gateways with a fixed address live. The address is fixed so that a key never goes to another host;
/// only the tests replace it.
#[derive(Clone, Default)]
struct Hosts {
    test: Option<String>,
}

impl Hosts {
    fn pick(&self, official: &str) -> String {
        self.test.clone().unwrap_or_else(|| official.to_owned())
    }
}

#[derive(Clone)]
pub struct Client {
    http: reqwest::Client,
    baileys_port: u16,
    hosts: Hosts,
}

/// Status and body of an answer.
struct Answer {
    status: u16,
    text: String,
}

impl Answer {
    fn ok(&self) -> bool {
        (200..300).contains(&self.status)
    }

    /// `await res.json()` where a body that is not JSON is tolerated.
    fn lenient(&self) -> Value {
        serde_json::from_str(&self.text).unwrap_or(Value::Null)
    }

    /// `await res.json()` followed by a read of one of its fields.
    fn json(&self) -> Result<Value, String> {
        match serde_json::from_str(&self.text) {
            Ok(Value::Null) => Err("Cannot read properties of null".to_owned()),
            Ok(value) => Ok(value),
            Err(_) => {
                // A web page usually means a wrong address; anything else may follow a delivery.
                if !self.text.trim_start().starts_with('<') {
                    unsure();
                }
                Err("Gateway answer is not valid JSON".to_owned())
            }
        }
    }

    /// The first truthy of the named fields, else the raw body.
    fn detail(&self, fields: &[&str]) -> String {
        let json = self.lenient();
        fields
            .iter()
            .find_map(|f| truthy_text(json.get(f)))
            .unwrap_or_else(|| self.text.clone())
    }
}

/// `${value}` of a truthy JSON value.
fn truthy_text(value: Option<&Value>) -> Option<String> {
    match value? {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        Value::Number(n) if n.as_f64() != Some(0.0) => Some(n.to_string()),
        Value::Bool(true) => Some("true".to_owned()),
        Value::Array(list) => Some(
            list.iter()
                .map(|v| truthy_text(Some(v)).unwrap_or_default())
                .collect::<Vec<_>>()
                .join(","),
        ),
        Value::Object(_) => Some("[object Object]".to_owned()),
        _ => None,
    }
}

fn lower(status: &Value) -> Result<String, String> {
    status
        .as_str()
        .map(str::to_lowercase)
        .ok_or_else(|| "The device status is not text".to_owned())
}

fn mpwa_device(data: &Value, sender: Option<&str>) -> Result<Value, String> {
    let list = ["info", "data"].into_iter().find_map(|name| {
        data.get(name)
            .filter(|v| truthy_text(Some(v)).is_some() || v.is_array())
    });
    let device = match list {
        None => None,
        Some(list) => list
            .as_array()
            .ok_or("devices.find is not a function")?
            .iter()
            .find(|d| sender.is_some() && d["body"].as_str() == sender),
    };
    Ok(match device {
        Some(device) => json!({
            "status": lower(&device["status"])?,
            "connected": device["status"] == "Connected",
            "phone": device["body"],
            "name": null,
        }),
        None => json!({ "status": "not_found", "connected": false }),
    })
}

fn waha_device(data: &Value) -> Result<Value, String> {
    let session = data
        .as_array()
        .ok_or("sessions.find is not a function")?
        .iter()
        .find(|s| s["name"] == "default");
    let Some(session) = session else {
        return Ok(json!({ "status": "not_found", "connected": false }));
    };
    let me = |name: &str| match session["me"].get(name) {
        value if truthy_text(value).is_some() => value.cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    };
    Ok(json!({
        "status": lower(&session["status"])?,
        "connected": session["status"] == "WORKING",
        "phone": me("id"),
        "name": me("pushName"),
    }))
}

fn gowa_device(data: &Value) -> Value {
    let first = data["results"].as_array().and_then(|list| list.first());
    let Some(device) = first.filter(|_| data["code"] == "SUCCESS") else {
        return json!({ "status": "disconnected", "connected": false });
    };
    let text = |name: &str| match device.get(name) {
        value if truthy_text(value).is_some() => value.cloned().unwrap_or(Value::Null),
        _ => Value::Null,
    };
    json!({ "status": "connected", "connected": true, "phone": text("device"), "name": text("name") })
}

fn or_text(value: &Value, field: &str, fallback: &str) -> String {
    truthy_text(value.get(field)).unwrap_or_else(|| fallback.to_owned())
}

/// Digits only, starting with 62: `0812…` and `812…` both become `62812…`.
pub fn clean_phone(phone: &str) -> String {
    let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
    let digits = match digits.strip_prefix('0') {
        Some(rest) => format!("62{rest}"),
        None => digits,
    };
    if digits.starts_with("62") {
        digits
    } else {
        format!("62{digits}")
    }
}

/// A template parameter takes no line break, tab or run of spaces, and at most 1000 characters (UTF-16 units).
fn flatten(message: &str) -> String {
    let flat = message
        .replace('\r', "")
        .split('\n')
        .map(|line| {
            let mut out = String::new();
            for c in line.chars().map(|c| if c == '\t' { ' ' } else { c }) {
                if c != ' ' || !out.ends_with(' ') {
                    out.push(c);
                }
            }
            out.trim().to_owned()
        })
        .filter(|line| !line.is_empty())
        .collect::<Vec<_>>()
        .join(" | ");
    let units: Vec<u16> = flat.encode_utf16().collect();
    if units.len() > 1000 {
        format!("{}...", String::from_utf16_lossy(&units[..997]))
    } else {
        flat
    }
}

fn meta_text(to: &str, message: &str) -> Value {
    json!({
        "messaging_product": "whatsapp", "recipient_type": "individual", "to": to, "type": "text",
        "text": { "preview_url": false, "body": message },
    })
}

fn body_component(message: &str) -> Value {
    json!([{ "type": "body", "parameters": [{ "type": "text", "text": flatten(message) }] }])
}

fn meta_template(to: &str, name: &str, lang: &str, message: &str) -> Value {
    json!({
        "messaging_product": "whatsapp", "recipient_type": "individual", "to": to, "type": "template",
        "template": { "name": name, "language": { "code": lang }, "components": body_component(message) },
    })
}

/// `{ mode, messageId? }`: a missing id is left out, as `JSON.stringify` does.
fn sent(mode: &str, id: Option<&Value>) -> Value {
    let mut out = Map::new();
    out.insert("mode".to_owned(), json!(mode));
    if let Some(id) = id {
        out.insert("messageId".to_owned(), id.clone());
    }
    Value::Object(out)
}

fn meta_hint(code: i64) -> Option<&'static str> {
    Some(match code {
        190 => {
            "Access token tidak valid atau kedaluwarsa. Buat token permanen lewat System User di Meta Business."
        }
        10 => "Izin whatsapp_business_messaging belum diberikan pada token.",
        100 => "Parameter tidak valid. Periksa Phone Number ID dan nama template.",
        131_047 => {
            "Di luar jendela 24 jam dan template belum diisi. Isi nama template yang sudah disetujui Meta."
        }
        131_026 => {
            "Pesan tidak bisa dikirim: nomor tidak memakai WhatsApp atau belum menyetujui syarat WhatsApp."
        }
        131_030 => {
            "Nomor penerima belum ada di daftar uji. Tambahkan nomor di Meta, atau pakai nomor produksi."
        }
        131_042 => {
            "Masalah pembayaran di akun WhatsApp Business. Periksa metode pembayaran di Meta."
        }
        131_056 => "Terlalu banyak pesan ke nomor yang sama. Coba lagi nanti.",
        130_429 => "Batas kecepatan kirim tercapai. Kurangi ukuran batch atau perbesar jeda.",
        132_001 => {
            "Template tidak ditemukan. Periksa nama dan bahasa template (harus sama persis dan sudah disetujui)."
        }
        132_012 => {
            "Parameter template tidak cocok. Template harus punya tepat satu variabel {{1}} di body."
        }
        132_015 => "Template dijeda atau dinonaktifkan oleh Meta karena kualitas rendah.",
        132_016 => "Template dinonaktifkan oleh Meta.",
        _ => return None,
    })
}

fn meta_error(json: &Value, status: u16) -> String {
    let error = &json["error"];
    let code = error["code"].as_i64();
    let text = truthy_text(error.get("error_user_msg"))
        .or_else(|| truthy_text(error.get("message")))
        .unwrap_or_else(|| format!("HTTP {status}"));
    let hint = code.and_then(meta_hint).map_or(text, str::to_owned);
    let code = code.map_or_else(String::new, |c| format!(" (kode {c})"));
    let trace =
        truthy_text(error.get("fbtrace_id")).map_or_else(String::new, |t| format!(" [trace {t}]"));
    format!("Meta Cloud API{code}: {hint}{trace}")
}

/// The code and text of a 360dialog refusal.
fn dialog_error(json: &Value, status: u16) -> (Option<i64>, String) {
    let error = [&json["error"], &json["meta"]]
        .into_iter()
        .find(|v| truthy_text(Some(v)).is_some())
        .cloned()
        .unwrap_or(Value::Null);
    let text = truthy_text(error.get("message"))
        .or_else(|| truthy_text(error.get("developer_message")))
        .or_else(|| truthy_text(error["error_data"].get("details")))
        .or_else(|| truthy_text(json.get("detail")))
        .unwrap_or_else(|| format!("HTTP {status}"));
    (error["code"].as_i64(), text)
}

fn dialog_friendly(code: Option<i64>, text: &str, status: u16) -> String {
    match (code, status) {
        (_, 401 | 403) => {
            "360dialog menolak API key. Periksa D360-API-KEY di kolom API Key.".to_owned()
        }
        (Some(131_047), _) => {
            "360dialog: di luar jendela 24 jam. Isi nama template yang sudah disetujui.".to_owned()
        }
        (Some(131_030), _) => {
            "360dialog: nomor tujuan belum terdaftar sebagai nomor sandbox/tidak diizinkan."
                .to_owned()
        }
        (Some(131_026), _) => "360dialog: nomor tujuan tidak memakai WhatsApp.".to_owned(),
        (Some(130_429), _) | (_, 429) => {
            "360dialog: terlalu banyak pesan, coba lagi sebentar.".to_owned()
        }
        _ => format!("360dialog: {text}"),
    }
}

fn twilio_friendly(code: Option<i64>, text: &str, status: u16) -> String {
    match (code, status) {
        (_, 401) => "Twilio menolak kredensial. Format API Key: AccountSid:AuthToken.".to_owned(),
        (Some(63016), _) => {
            "Twilio: di luar jendela 24 jam. Isi Content SID template (HX...) yang sudah disetujui."
                .to_owned()
        }
        (Some(63007 | 63015), _) => {
            "Twilio: nomor pengirim tidak terdaftar untuk WhatsApp di akun ini.".to_owned()
        }
        (Some(63024 | 21211), _) => "Twilio: nomor tujuan tidak valid.".to_owned(),
        (Some(63018), _) | (_, 429) => {
            "Twilio: batas pengiriman tercapai, coba lagi sebentar.".to_owned()
        }
        _ => format!("Twilio: {text}"),
    }
}

/// The error text of Qiscus and Qontak, which use several shapes.
fn bsp_error(json: &Value, status: u16) -> String {
    let error = &json["error"];
    match error {
        Value::String(s) if !s.is_empty() => Some(s.clone()),
        _ => truthy_text(error.get("message")),
    }
    .or_else(|| truthy_text(json.get("message")))
    .or_else(|| truthy_text(json["errors"][0].get("message")))
    .or_else(|| truthy_text(json["errors"].get(0)))
    .unwrap_or_else(|| format!("HTTP {status}"))
}

fn is_word(text: &str) -> bool {
    !text.is_empty()
        && text
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn is_twilio_sid(sid: &str) -> bool {
    sid.len() == 34
        && sid.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("AC"))
        && sid.bytes().skip(2).all(|b| b.is_ascii_hexdigit())
}

/// `https://graph.facebook.com/vN.N`, or the default version for anything else.
fn meta_base(api_url: &str) -> &str {
    const DEFAULT: &str = "https://graph.facebook.com/v22.0";
    let url = api_url.trim().trim_end_matches('/');
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    let valid = url
        .strip_prefix("https://graph.facebook.com/v")
        .and_then(|v| v.split_once('.'))
        .is_some_and(|(major, minor)| digits(major) && digits(minor));
    if valid { url } else { DEFAULT }
}

tokio::task_local! {
    /// Set while a message is being sent when a call ends without telling whether the gateway took it.
    static UNSURE: Cell<bool>;
}

fn unsure() {
    let _ = UNSURE.try_with(|flag| flag.set(true));
}

fn sure() {
    let _ = UNSURE.try_with(|flag| flag.set(false));
}

/// A message that was not confirmed as delivered.
#[derive(Debug)]
pub struct SendError {
    pub message: String,
    /// The gateway may have the message: sending it again could deliver it twice.
    pub uncertain: bool,
}

/// A gateway's own "no answer in time": `error: 504`, or Baileys giving up while sending.
fn timed_out_behind(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    let gateway = ["error: 504", "error 504"].iter().any(|mark| {
        lower.match_indices(mark).any(|(at, _)| {
            !lower[at + mark.len()..].starts_with(|c: char| c.is_ascii_alphanumeric() || c == '_')
        })
    });
    gateway
        || lower
            .find("baileys api error: 500 ")
            .is_some_and(|at| lower[at..].contains("timed out"))
}

impl Client {
    /// `baileys_port`: where the legacy `wa-service.js` listens on this machine (`WA_SERVICE_PORT`).
    pub fn new(baileys_port: u16) -> Result<Self, reqwest::Error> {
        let http = reqwest::Client::builder()
            // Node's fetch ignores proxy variables and follows 20 redirects.
            .no_proxy()
            .redirect(reqwest::redirect::Policy::limited(20))
            .user_agent("salfanet-radius")
            .timeout(LONG_TIMEOUT)
            .build()?;
        Ok(Self {
            http,
            baileys_port,
            hosts: Hosts::default(),
        })
    }

    /// Sends `message` to `phone` (already cleaned). `Ok` is the gateway's answer, for the history table.
    pub async fn send(
        &self,
        provider: &Provider,
        phone: &str,
        message: &str,
    ) -> Result<Value, SendError> {
        UNSURE
            .scope(Cell::new(false), async {
                self.dispatch(provider, phone, message)
                    .await
                    .map_err(|message| SendError {
                        uncertain: UNSURE.with(Cell::get) || timed_out_behind(&message),
                        message,
                    })
            })
            .await
    }

    async fn dispatch(
        &self,
        provider: &Provider,
        phone: &str,
        message: &str,
    ) -> Result<Value, String> {
        match provider.kind.as_str() {
            "fonnte" => self.fonnte(provider, phone, message).await,
            "waha" => self.waha(provider, phone, message).await,
            "mpwa" => self.mpwa(provider, phone, message).await,
            "wablas" => self.wablas(provider, phone, message).await,
            "gowa" => self.gowa(provider, phone, message).await,
            "wablast" => self.wablast(provider, phone, message).await,
            "kirimi" => self.kirimi(provider, phone, message).await,
            "gokachat" => self.gokachat(provider, phone, message).await,
            "baileys" => self.baileys(phone, message).await,
            "meta" => self.meta(provider, phone, message).await,
            "360dialog" => self.dialog(provider, phone, message).await,
            "twilio" => self.twilio(provider, phone, message).await,
            "qiscus" => self.qiscus(provider, phone, message).await,
            "qontak" => self.qontak(provider, phone, message).await,
            other => Err(format!("Unsupported provider type: {other}")),
        }
    }

    /// Whether the device behind a provider is connected, as the providers page shows it. A gateway that cannot be
    /// asked is an answer too.
    pub async fn status(&self, provider: &Provider) -> Value {
        match provider.kind.as_str() {
            "mpwa" | "waha" | "gowa" => self.device(provider).await.unwrap_or_else(
                |error| json!({ "status": "error", "connected": false, "error": error }),
            ),
            "baileys" => self
                .baileys_status()
                .await
                .unwrap_or_else(|_| json!({ "status": "offline", "connected": false })),
            _ => json!({ "status": "unsupported", "connected": false }),
        }
    }

    async fn device(&self, p: &Provider) -> Result<Value, String> {
        let url = match p.kind.as_str() {
            "mpwa" => format!("{}/info-devices?api_key={}", p.api_url, p.api_key),
            "waha" => format!("{}/api/sessions", p.api_url),
            _ => format!("{}/app/devices", p.api_url),
        };
        // `mpwa` carries its key in the address, so a bad address is not echoed.
        let url = Url::parse(&url).map_err(|_| "Invalid URL".to_owned())?;
        let mut request = self.http.get(url);
        if p.kind == "waha" {
            request = request.header("X-Api-Key", &p.api_key);
        } else if p.kind == "gowa"
            && let Some((user, password)) = p.api_key.split_once(':')
        {
            request = request.basic_auth(user, Some(password));
        }
        let answer = self.call(request).await?;
        if !answer.ok() {
            return Err(truthy_text(answer.lenient().get("message"))
                .unwrap_or_else(|| format!("Request failed with status code {}", answer.status)));
        }
        let data = answer.lenient();
        match p.kind.as_str() {
            "mpwa" => mpwa_device(&data, p.sender.as_deref()),
            "waha" => waha_device(&data),
            _ => Ok(gowa_device(&data)),
        }
    }

    async fn baileys_status(&self) -> Result<Value, String> {
        let url = format!("http://127.0.0.1:{}/status", self.baileys_port);
        let request = self
            .request(Method::GET, &url)?
            .timeout(Duration::from_secs(5));
        let answer = self.call(request).await?;
        if !answer.ok() {
            return Err(format!("HTTP {}", answer.status));
        }
        let data = answer.json()?;
        let or = |name: &str, fallback: Value| match data.get(name) {
            value if truthy_text(value).is_some() => value.cloned().unwrap_or(fallback),
            _ => fallback,
        };
        Ok(json!({
            "status": or("status", json!("unknown")),
            "connected": data["connected"] == json!(true),
            "phone": or("phone", Value::Null),
            "name": null,
        }))
    }

    /// The test of the providers page, which asks some gateways differently from `send`: the number goes out as it
    /// was typed, WAHA is not asked about its session first, and each gateway has its own idea of success.
    pub async fn test(&self, provider: &Provider, phone: &str, message: &str) -> Tested {
        match provider.kind.as_str() {
            "fonnte" | "waha" | "mpwa" | "wablas" | "gowa" | "wablast" | "kirimi" => {
                match self.test_call(provider, phone, message).await {
                    Ok(tested) => tested,
                    Err(error) => Tested::failed(error),
                }
            }
            "meta" | "360dialog" | "twilio" | "qiscus" | "qontak" | "gokachat" => {
                match self.send(provider, phone, message).await {
                    Ok(answer) => Tested {
                        success: true,
                        response: Some(answer),
                        error: None,
                    },
                    Err(error) => Tested::failed(error.message),
                }
            }
            other => Tested {
                success: false,
                response: Some(Value::Null),
                error: Some(format!("Unknown provider type: {other}")),
            },
        }
    }

    async fn test_call(&self, p: &Provider, phone: &str, message: &str) -> Result<Tested, String> {
        let request = match p.kind.as_str() {
            "fonnte" => self
                .post_json(
                    &p.api_url,
                    &json!({ "target": phone, "message": message, "countryCode": "62" }),
                )?
                .header("Authorization", &p.api_key),
            "waha" => self
                .post_json(
                    &format!("{}/api/sendText", p.api_url),
                    &json!({ "chatId": format!("{phone}@c.us"), "text": message, "session": "default" }),
                )?
                .header("X-Api-Key", &p.api_key),
            "mpwa" => {
                let mut url = Url::parse(&format!("{}/send-message", p.api_url))
                    .map_err(|_| "Invalid URL".to_owned())?;
                url.query_pairs_mut()
                    .append_pair("api_key", &p.api_key)
                    .append_pair("sender", p.sender.as_deref().unwrap_or(""))
                    .append_pair("number", phone)
                    .append_pair("message", message);
                self.http.get(url)
            }
            "wablas" => {
                let mut url = Url::parse(&format!("{}/api/send-message", p.base()))
                    .map_err(|_| "Invalid URL".to_owned())?;
                url.query_pairs_mut()
                    .append_pair("token", &p.api_key)
                    .append_pair("phone", phone)
                    .append_pair("message", message)
                    .append_pair("flag", "instant");
                self.http.get(url)
            }
            "gowa" => {
                let digits: String = phone.chars().filter(char::is_ascii_digit).collect();
                let request = self.post_json(
                    &format!("{}/send/message", p.api_url),
                    &json!({ "phone": digits, "message": message }),
                )?;
                match p.api_key.split_once(':') {
                    Some((user, password)) => request.basic_auth(user, Some(password)),
                    None => request,
                }
            }
            "kirimi" => {
                let mut parts = p.api_key.split(':');
                let (user, secret) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
                if user.is_empty() || secret.is_empty() {
                    return Ok(Tested {
                        success: false,
                        response: Some(Value::Null),
                        error: Some(
                            "Kirimi.id API Key harus format \"user_code:secret\"".to_owned(),
                        ),
                    });
                }
                self.post_json(
                    &format!("{}/v1/send-message", p.base()),
                    &json!({
                        "user_code": user, "secret": secret,
                        "device_id": p.sender.as_deref().unwrap_or(""),
                        "receiver": phone, "message": message,
                    }),
                )?
            }
            _ => self
                .post_json(
                    &format!("{}/send-message", p.api_url),
                    &json!({ "phone": phone, "message": message }),
                )?
                .header("Authorization", &p.api_key),
        };
        let answer = self.call(request).await?;
        // A body that is not JSON is kept as text.
        let data = serde_json::from_str(&answer.text)
            .unwrap_or_else(|_| Value::String(answer.text.clone()));
        if !answer.ok() {
            let error = truthy_text(data.get("message"))
                .unwrap_or_else(|| format!("Request failed with status code {}", answer.status));
            return Ok(Tested {
                success: false,
                response: Some(data),
                error: Some(error),
            });
        }
        let (success, fallback) = match p.kind.as_str() {
            "fonnte" => (data["status"] == true || data["success"] == true, None),
            "waha" => (matches!(answer.status, 200 | 201), None),
            "mpwa" => (
                data["success"] == true || data["status"] == "success",
                Some("MPWA: failed to send"),
            ),
            "wablas" => (data["status"] == true, Some("Wablas: failed to send")),
            "gowa" => (data["code"] == "SUCCESS", Some("GOWA: failed to send")),
            "kirimi" => (data["success"] == true, Some("Kirimi.id: failed to send")),
            _ => (
                data["status"] != false && data["status"] != "error",
                Some("WABlast: failed to send"),
            ),
        };
        let error = fallback
            .filter(|_| !success)
            .map(|text| or_text(&data, "message", text));
        Ok(Tested {
            success,
            response: Some(data),
            error,
        })
    }

    /// Kirimi.id's own broadcast: one call for every number that gets the same text. The caller has checked that
    /// the key is `user_code:secret` and that there is a device.
    pub async fn kirimi_broadcast(
        &self,
        provider: &Provider,
        numbers: &[String],
        message: &str,
        label: &str,
    ) -> Result<(), String> {
        let mut parts = provider.api_key.split(':');
        let (user, secret) = (parts.next().unwrap_or(""), parts.next().unwrap_or(""));
        let body = json!({
            "user_code": user, "secret": secret, "device_id": provider.sender.as_deref().unwrap_or(""),
            "label": label, "numbers": numbers, "message": message,
            // Seconds between messages, as Kirimi.id recommends against a block.
            "delay": 30,
        });
        let url = format!("{}/v1/broadcast-message", provider.base());
        let answer = self.call(self.post_json(&url, &body)?).await?;
        if !answer.ok() {
            return Err(format!(
                "Kirimi.id API error: {} - {}",
                answer.status, answer.text
            ));
        }
        let result = answer.json()?;
        if result["success"] == false {
            return Err(format!(
                "Kirimi.id error: {}",
                or_text(&result, "message", "Broadcast failed")
            ));
        }
        Ok(())
    }

    fn request(&self, method: Method, url: &str) -> Result<RequestBuilder, String> {
        // The text of Node's error names the address; it is the admin's own setting, without a key.
        let url = Url::parse(url).map_err(|_| format!("Failed to parse URL from {url}"))?;
        Ok(self.http.request(method, url))
    }

    fn post_json(&self, url: &str, body: &Value) -> Result<RequestBuilder, String> {
        Ok(self
            .request(Method::POST, url)?
            .header("Content-Type", "application/json")
            .body(body.to_string()))
    }

    async fn call(&self, request: RequestBuilder) -> Result<Answer, String> {
        let text_of = |error: reqwest::Error| {
            // `without_url`: MPWA and Wablas carry the key in the query string.
            let timed_out = error.is_timeout();
            // A connection that was never made carried no message; one that broke later may have.
            if timed_out || !error.is_connect() && !error.is_builder() {
                unsure();
            }
            tracing::warn!(error = %error.without_url(), "WhatsApp gateway call failed");
            if timed_out {
                "The operation was aborted due to timeout".to_owned()
            } else {
                "fetch failed".to_owned()
            }
        };
        let response = request.send().await.map_err(text_of)?;
        let status = response.status().as_u16();
        let bytes = response.bytes().await.map_err(text_of)?;
        Ok(Answer {
            status,
            text: String::from_utf8_lossy(&bytes).into_owned(),
        })
    }

    async fn baileys(&self, phone: &str, message: &str) -> Result<Value, String> {
        let url = format!("http://127.0.0.1:{}/send", self.baileys_port);
        let request = self
            .post_json(&url, &json!({ "phone": phone, "message": message }))?
            .timeout(BAILEYS_TIMEOUT);
        let answer = self.call(request).await?;
        if !answer.ok() {
            return Err(format!(
                "Baileys API error: {} - {}",
                answer.status,
                answer.detail(&["message"])
            ));
        }
        let result = answer.json()?;
        if result["status"] == json!(false) {
            return Err(format!(
                "Baileys error: {}",
                or_text(&result, "message", "Failed to send message")
            ));
        }
        Ok(result)
    }

    async fn fonnte(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let body = json!({ "target": phone, "message": message, "countryCode": "62" });
        let request = self
            .post_json(&p.api_url, &body)?
            .header("Authorization", &p.api_key);
        let answer = self.call(request).await?;
        if !answer.ok() {
            return Err(format!(
                "Fonnte API error: {} - {}",
                answer.status, answer.text
            ));
        }
        let result = answer.json()?;
        if result["status"] == json!(false) {
            let reason = truthy_text(result.get("reason"))
                .unwrap_or_else(|| or_text(&result, "message", "Failed to send"));
            return Err(format!("Fonnte error: {reason}"));
        }
        Ok(result)
    }

    async fn waha(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let status = self
            .request(Method::GET, &format!("{}/api/sessions", p.api_url))?
            .header("X-Api-Key", &p.api_key);
        // Nothing has been sent yet, so a failure here is a certain one.
        let status = self.call(status).await.map_err(|error| {
            sure();
            format!("WAHA tidak menjawab: {error}")
        })?;
        if status.ok() {
            let sessions = status.json().inspect_err(|_| sure())?;
            let Some(sessions) = sessions.as_array() else {
                return Err("sessions.find is not a function".to_owned());
            };
            let state = sessions
                .iter()
                .find(|s| s["name"] == "default")
                .map(|s| &s["status"]);
            if state.is_none_or(|s| s != "WORKING") {
                return Err(format!(
                    "WAHA session not ready. Status: {}. Please scan QR code.",
                    truthy_text(state).unwrap_or_else(|| "NOT_FOUND".to_owned())
                ));
            }
        }
        let body =
            json!({ "session": "default", "chatId": format!("{phone}@c.us"), "text": message });
        let request = self
            .post_json(&format!("{}/api/sendText", p.api_url), &body)?
            .header("X-Api-Key", &p.api_key);
        let answer = self.call(request).await?;
        if !answer.ok() {
            return Err(format!(
                "WAHA API error: {} - {}",
                answer.status,
                answer.detail(&["message", "error"])
            ));
        }
        answer.json()
    }

    async fn gowa(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let mut request = self.post_json(
            &format!("{}/send/message", p.api_url),
            &json!({ "phone": phone, "message": message }),
        )?;
        if let Some((user, password)) = p.api_key.split_once(':') {
            request = request.basic_auth(user, Some(password));
        }
        let answer = self.call(request).await?;
        if !answer.ok() {
            return Err(format!(
                "GOWA API error: {} - {}",
                answer.status,
                or_text(&answer.lenient(), "message", "Unknown error")
            ));
        }
        let result = answer.json()?;
        if result["code"] != "SUCCESS" {
            return Err(format!(
                "GOWA error: {}",
                or_text(&result, "message", "Failed to send message")
            ));
        }
        Ok(result)
    }

    async fn mpwa(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let mut url = Url::parse(&format!("{}/send-message", p.api_url))
            .map_err(|_| "Invalid URL".to_owned())?;
        url.query_pairs_mut()
            .append_pair("api_key", &p.api_key)
            .append_pair("sender", p.sender.as_deref().unwrap_or(""))
            .append_pair("number", phone)
            .append_pair("message", message);
        let answer = self.call(self.http.get(url)).await?;
        if !answer.ok() {
            return Err(format!(
                "MPWA API error: {} - {}",
                answer.status, answer.text
            ));
        }
        serde_json::from_str(&answer.text)
            .map_err(|_| "Gateway answer is not valid JSON".to_owned())
    }

    async fn wablas(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let mut url = Url::parse(&format!("{}/api/send-message", p.base()))
            .map_err(|_| "Invalid URL".to_owned())?;
        url.query_pairs_mut()
            .append_pair("token", &p.api_key)
            .append_pair("phone", phone)
            .append_pair("message", message)
            .append_pair("flag", "instant");
        let answer = self.call(self.http.get(url)).await?;
        if !answer.ok() {
            return Err(format!(
                "Wablas API error: {} - {}",
                answer.status,
                answer.detail(&["message"])
            ));
        }
        let result = answer.json()?;
        if result["status"] == json!(false) {
            return Err(format!(
                "Wablas error: {}",
                or_text(&result, "message", "Failed to send message")
            ));
        }
        Ok(result)
    }

    async fn wablast(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let mut request = self.post_json(
            &format!("{}/send-message", p.base()),
            &json!({ "phone": phone, "message": message }),
        )?;
        if !p.api_key.is_empty() {
            request = request.header("Authorization", &p.api_key);
        }
        let answer = self.call(request).await?;
        if !answer.ok() {
            return Err(format!(
                "WABlast API error: {} - {}",
                answer.status,
                answer.detail(&["message", "error"])
            ));
        }
        let result = answer.json()?;
        if result["status"] == json!(false) || result["status"] == "error" {
            return Err(format!(
                "WABlast error: {}",
                or_text(&result, "message", "Failed to send")
            ));
        }
        Ok(result)
    }

    async fn kirimi(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let mut parts = p.api_key.split(':');
        let (user, secret) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        if user.is_empty() || secret.is_empty() {
            return Err("Kirimi.id API Key harus format \"user_code:secret\"".to_owned());
        }
        let device = p.sender.as_deref().unwrap_or("");
        if device.is_empty() {
            return Err("Kirimi.id membutuhkan Device ID (isi di field Sender Number)".to_owned());
        }
        let body = json!({
            "user_code": user, "secret": secret, "device_id": device, "receiver": phone, "message": message,
        });
        let request = self.post_json(&format!("{}/v1/send-message", p.base()), &body)?;
        let answer = self.call(request).await?;
        if !answer.ok() {
            return Err(format!(
                "Kirimi.id API error: {} - {}",
                answer.status, answer.text
            ));
        }
        let result = answer.json()?;
        if result["success"] == json!(false) {
            return Err(format!(
                "Kirimi.id error: {}",
                or_text(&result, "message", "Failed to send")
            ));
        }
        Ok(result)
    }

    /// Queued by the gateway: a success here means accepted, not delivered.
    async fn gokachat(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let token = p.api_key.trim();
        if token.is_empty() {
            return Err("GoKaChat membutuhkan API token (gkc_...)".to_owned());
        }
        let mut body = json!({ "to": phone, "text": message });
        if !p.sender().is_empty() {
            body["deviceId"] = json!(p.sender());
        }
        let base = self.hosts.pick("https://gokachat.com/api/v1/unofficial");
        let request = self
            .post_json(&format!("{base}/messages"), &body)?
            .header("Authorization", format!("Bearer {token}"))
            .timeout(OFFICIAL_TIMEOUT);
        let answer = self.call(request).await?;
        let json = answer.lenient();
        match answer.status {
            401 | 403 => return Err("GoKaChat: API token tidak valid atau ditolak".to_owned()),
            429 => {
                return Err(
                    "GoKaChat: batas 120 request per menit tercapai, coba lagi sebentar".to_owned(),
                );
            }
            _ => {}
        }
        if !answer.ok() {
            let detail = truthy_text(json["error"].get("message"))
                .or_else(|| truthy_text(json.get("message")))
                .or_else(|| json["error"].as_str().map(str::to_owned))
                .filter(|d| !d.is_empty())
                .map_or_else(String::new, |d| format!(": {d}"));
            return Err(format!("GoKaChat error {}{detail}", answer.status));
        }
        let mut out = Map::new();
        for field in ["id", "status", "queuePosition"] {
            if let Some(value) = json["data"].get(field) {
                out.insert(field.to_owned(), value.clone());
            }
        }
        Ok(Value::Object(out))
    }

    async fn meta(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let id = p.sender();
        if !(8..=20).contains(&id.len()) || !id.bytes().all(|b| b.is_ascii_digit()) {
            return Err(
                "Meta Cloud API membutuhkan Phone Number ID (angka) di kolom Nomor Pengirim."
                    .to_owned(),
            );
        }
        let token = p.api_key.trim();
        if token.is_empty() {
            return Err("Meta Cloud API membutuhkan access token.".to_owned());
        }
        let url = format!("{}/{id}/messages", self.hosts.pick(meta_base(&p.api_url)));
        let post = async |payload: Value| {
            let request = self
                .post_json(&url, &payload)?
                .header("Authorization", format!("Bearer {token}"))
                .timeout(OFFICIAL_TIMEOUT);
            self.call(request).await
        };
        let mut mode = "text";
        let mut answer = post(meta_text(phone, message)).await?;
        if !answer.ok()
            && answer.lenient()["error"]["code"] == 131_047
            && let Some(template) = p.template()
        {
            mode = "template";
            answer = post(meta_template(phone, template, p.lang(), message)).await?;
        }
        let json = answer.lenient();
        if !answer.ok() {
            return Err(meta_error(&json, answer.status));
        }
        let mut out = sent(mode, json["messages"][0].get("id"));
        if let Some(id) = json["contacts"][0].get("wa_id") {
            out["waId"] = id.clone();
        }
        Ok(out)
    }

    async fn dialog(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let key = p.api_key.trim();
        if key.is_empty() {
            return Err("360dialog membutuhkan API key.".to_owned());
        }
        let url = format!(
            "{}/messages",
            self.hosts.pick("https://waba-v2.360dialog.io")
        );
        let post = async |payload: Value| {
            let request = self
                .post_json(&url, &payload)?
                .header("D360-API-KEY", key)
                .timeout(OFFICIAL_TIMEOUT);
            self.call(request).await
        };
        let mut mode = "text";
        let mut answer = post(meta_text(phone, message)).await?;
        if !answer.ok()
            && dialog_error(&answer.lenient(), answer.status).0 == Some(131_047)
            && let Some(template) = p.template()
        {
            mode = "template";
            answer = post(meta_template(phone, template, p.lang(), message)).await?;
        }
        let json = answer.lenient();
        if !answer.ok() {
            let (code, text) = dialog_error(&json, answer.status);
            return Err(dialog_friendly(code, &text, answer.status));
        }
        Ok(sent(mode, json["messages"][0].get("id")))
    }

    async fn twilio(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let mut parts = p.api_key.split(':').map(str::trim);
        let (sid, token) = (
            parts.next().unwrap_or_default(),
            parts.next().unwrap_or_default(),
        );
        if !is_twilio_sid(sid) || token.is_empty() {
            return Err(
                "Twilio: API Key harus berformat \"AccountSid:AuthToken\" (AccountSid diawali AC)."
                    .to_owned(),
            );
        }
        let digits: String = p.sender().chars().filter(char::is_ascii_digit).collect();
        if digits.is_empty() {
            return Err(
                "Twilio membutuhkan nomor pengirim WhatsApp (mis. +14155238886).".to_owned(),
            );
        }
        let url = format!(
            "{}/2010-04-01/Accounts/{sid}/Messages.json",
            self.hosts.pick("https://api.twilio.com")
        );
        let from = format!("whatsapp:+{digits}");
        let to = format!("whatsapp:+{phone}");
        let post = async |extra: &[(&str, &str)]| {
            let body = url::form_urlencoded::Serializer::new(String::new())
                .append_pair("From", &from)
                .append_pair("To", &to)
                .extend_pairs(extra)
                .finish();
            let request = self
                .request(Method::POST, &url)?
                .header("Content-Type", "application/x-www-form-urlencoded")
                .basic_auth(sid, Some(token))
                .body(body)
                .timeout(OFFICIAL_TIMEOUT);
            self.call(request).await
        };
        let mut mode = "text";
        let mut answer = post(&[("Body", message)]).await?;
        if !answer.ok()
            && answer.lenient()["code"] == 63016
            && let Some(template) = p.template()
        {
            mode = "template";
            let variables = json!({ "1": flatten(message) }).to_string();
            answer = post(&[("ContentSid", template), ("ContentVariables", &variables)]).await?;
        }
        let json = answer.lenient();
        if !answer.ok() {
            let text = or_text(&json, "message", &format!("HTTP {}", answer.status));
            return Err(twilio_friendly(json["code"].as_i64(), &text, answer.status));
        }
        Ok(sent(mode, json.get("sid")))
    }

    async fn qiscus(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        const HOSTS: [&str; 2] = [
            "https://omnichannel.qiscus.com",
            "https://omnichannel-my.qiscus.com",
        ];
        let (app, secret) = p
            .api_key
            .split_once(':')
            .map_or(("", ""), |(a, s)| (a.trim(), s.trim()));
        if app.is_empty() || secret.is_empty() {
            return Err("Qiscus: API Key harus berformat \"AppID:SecretKey\".".to_owned());
        }
        let channel = p.sender();
        if !is_word(channel) || !is_word(app) {
            return Err("Qiscus membutuhkan Channel ID di kolom Nomor Pengirim.".to_owned());
        }
        let asked = p.api_url.trim().trim_end_matches('/');
        let host = HOSTS.into_iter().find(|h| *h == asked).unwrap_or(HOSTS[0]);
        let url = format!(
            "{}/whatsapp/v1/{app}/{channel}/messages",
            self.hosts.pick(host)
        );
        let post = async |payload: Value| {
            let request = self
                .post_json(&url, &payload)?
                .header("Qiscus-App-Id", app)
                .header("Qiscus-Secret-Key", secret)
                .timeout(OFFICIAL_TIMEOUT);
            self.call(request).await
        };
        let mut mode = "text";
        let mut answer = post(json!({
            "recipient_type": "individual", "to": phone, "type": "text", "text": { "body": message },
        }))
        .await?;
        let template = p.template().unwrap_or("");
        let mut names = template.split('/').map(str::trim);
        let (namespace, name) = (
            names.next().unwrap_or_default(),
            names.next().unwrap_or_default(),
        );
        // Qiscus documents no code for "outside the 24 hours", so every 4xx but these is tried as a template.
        let retryable =
            (400..500).contains(&answer.status) && ![401, 403, 429].contains(&answer.status);
        if retryable && !namespace.is_empty() && !name.is_empty() {
            mode = "template";
            answer = post(json!({
                "recipient_type": "individual", "to": phone, "type": "template",
                "template": {
                    "namespace": namespace, "name": name,
                    "language": { "policy": "deterministic", "code": p.lang() },
                    "components": body_component(message),
                },
            }))
            .await?;
        }
        let json = answer.lenient();
        if !answer.ok() {
            if matches!(answer.status, 401 | 403) {
                return Err("Qiscus menolak kredensial. Periksa AppID dan Secret Key.".to_owned());
            }
            let text = bsp_error(&json, answer.status);
            if template.contains('/') {
                return Err(format!("Qiscus: {text}"));
            }
            return Err(format!(
                "Qiscus: {text}. Bila pelanggan belum membalas dalam 24 jam, isi template dengan format namespace/nama_template."
            ));
        }
        Ok(sent(mode, json["messages"][0].get("id")))
    }

    /// Qontak sends templates only.
    async fn qontak(&self, p: &Provider, phone: &str, message: &str) -> Result<Value, String> {
        let token = p.api_key.trim();
        if token.is_empty() {
            return Err("Qontak membutuhkan access token di kolom API Key.".to_owned());
        }
        if p.sender().is_empty() {
            return Err(
                "Qontak membutuhkan Channel Integration ID di kolom Nomor Pengirim.".to_owned(),
            );
        }
        let Some(template) = p.template() else {
            return Err(
                "Qontak hanya mengirim lewat template. Isi Message Template ID yang sudah disetujui."
                    .to_owned(),
            );
        };
        let body = json!({
            "to_name": phone, "to_number": phone, "message_template_id": template,
            "channel_integration_id": p.sender(), "language": { "code": p.lang() },
            "parameters": { "body": [{ "key": "1", "value": "pesan", "value_text": flatten(message) }] },
        });
        let base = self.hosts.pick("https://service-chat.qontak.com");
        let request = self
            .post_json(
                &format!("{base}/api/open/v1/broadcasts/whatsapp/direct"),
                &body,
            )?
            .header("Authorization", format!("Bearer {token}"))
            .timeout(OFFICIAL_TIMEOUT);
        let answer = self.call(request).await?;
        let json = answer.lenient();
        if !answer.ok() {
            if matches!(answer.status, 401 | 403) {
                return Err(
                    "Qontak menolak access token. Periksa token di kolom API Key.".to_owned(),
                );
            }
            return Err(format!("Qontak: {}", bsp_error(&json, answer.status)));
        }
        let id = [json["data"].get("id"), json.get("id")]
            .into_iter()
            .flatten()
            .find(|v| truthy_text(Some(v)).is_some());
        Ok(sent("template", id))
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    #[tokio::test]
    async fn an_unreadable_answer_leaves_delivery_uncertain() {
        for (status, body, uncertain) in [
            (200, "OK", true),
            (200, "<html></html>", false),
            (500, "no", false),
        ] {
            let (client, base, task) = gateway(vec![(status, body)]).await;
            let mut p = provider("fonnte", "key", "", "");
            p.api_url = base;
            let failed = client.send(&p, "62812", "x").await.unwrap_err();
            assert_eq!(failed.uncertain, uncertain, "{status} {body}");
            task.await.unwrap();
        }
    }

    #[test]
    fn a_gateway_that_gave_up_waiting_may_have_the_message() {
        assert!(super::timed_out_behind("WAHA API error: 504 - "));
        assert!(super::timed_out_behind(
            "Baileys API error: 500 - Timed Out"
        ));
        assert!(!super::timed_out_behind("Fonnte API error: 503 - x"));
        assert!(!super::timed_out_behind("Fonnte API error: 5040 - x"));
    }

    use tokio::{
        io::{AsyncReadExt, AsyncWriteExt},
        net::TcpListener,
        task::JoinHandle,
    };

    use super::*;

    /// A gateway that gives the prepared answers in turn and returns the raw requests it got.
    async fn gateway(
        answers: Vec<(u16, &'static str)>,
    ) -> (Client, String, JoinHandle<Vec<String>>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let task = tokio::spawn(async move {
            let mut seen = Vec::new();
            for (status, body) in answers {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut raw = Vec::new();
                loop {
                    let mut chunk = [0; 4096];
                    let n = socket.read(&mut chunk).await.unwrap();
                    raw.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&raw).into_owned();
                    let length = text
                        .to_ascii_lowercase()
                        .lines()
                        .find_map(|l| l.strip_prefix("content-length: ").map(str::to_owned))
                        .and_then(|l| l.trim().parse::<usize>().ok())
                        .unwrap_or(0);
                    if n == 0
                        || text
                            .find("\r\n\r\n")
                            .is_some_and(|at| raw.len() >= at + 4 + length)
                    {
                        break;
                    }
                }
                seen.push(String::from_utf8_lossy(&raw).into_owned());
                let reply = format!(
                    "HTTP/1.1 {status} X\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(reply.as_bytes()).await.unwrap();
            }
            seen
        });
        let mut client = Client::new(1).unwrap();
        client.hosts.test = Some(base.clone());
        (client, base, task)
    }

    fn provider(kind: &str, key: &str, sender: &str, template: &str) -> Provider {
        Provider {
            name: kind.into(),
            kind: kind.into(),
            api_key: key.into(),
            api_url: String::new(),
            sender: Some(sender.into()),
            template_name: Some(template.into()),
            template_lang: None,
        }
    }

    fn body(raw: &str) -> &str {
        raw.split_once("\r\n\r\n").unwrap().1
    }

    #[test]
    fn phones() {
        for (raw, clean) in [
            ("0812-3456", "628123456"),
            ("+62 812", "62812"),
            ("812", "62812"),
            ("", "62"),
        ] {
            assert_eq!(clean_phone(raw), clean);
        }
    }

    #[test]
    fn template_text_is_one_line_of_at_most_1000() {
        assert_eq!(flatten("a\r\n\n b\t\tc   d \n"), "a | b c d");
        let long = flatten(&"x".repeat(1001));
        assert_eq!(long.len(), 1000);
        assert!(long.ends_with("x..."));
        assert_eq!(flatten(&"x".repeat(1000)).len(), 1000);
    }

    #[test]
    fn keys_only_go_to_the_official_meta_host() {
        assert_eq!(
            meta_base("https://graph.facebook.com/v19.0/"),
            "https://graph.facebook.com/v19.0"
        );
        for other in [
            "https://evil.example/v19.0",
            "https://graph.facebook.com/v19.0/x",
            "",
        ] {
            assert_eq!(meta_base(other), "https://graph.facebook.com/v22.0");
        }
    }

    #[tokio::test]
    async fn meta_falls_back_to_the_template_outside_the_window() {
        let (client, _, task) = gateway(vec![
            (400, r#"{"error":{"code":131047,"message":"x"}}"#),
            (
                200,
                r#"{"messages":[{"id":"wamid.1"}],"contacts":[{"wa_id":"62812"}]}"#,
            ),
        ])
        .await;
        let p = provider("meta", " tok ", "123456789", "tagihan");
        let result = client.send(&p, "62812", "a\nb").await.unwrap();
        assert_eq!(
            result.to_string(),
            r#"{"mode":"template","messageId":"wamid.1","waId":"62812"}"#
        );
        let seen = task.await.unwrap();
        assert!(seen[0].starts_with("POST /123456789/messages "));
        assert!(
            seen[0]
                .to_lowercase()
                .contains("authorization: bearer tok\r\n")
        );
        assert_eq!(
            body(&seen[0]),
            r#"{"messaging_product":"whatsapp","recipient_type":"individual","to":"62812","type":"text","text":{"preview_url":false,"body":"a\nb"}}"#
        );
        assert_eq!(
            body(&seen[1]),
            r#"{"messaging_product":"whatsapp","recipient_type":"individual","to":"62812","type":"template","template":{"name":"tagihan","language":{"code":"id"},"components":[{"type":"body","parameters":[{"type":"text","text":"a | b"}]}]}}"#
        );
    }

    #[tokio::test]
    async fn official_gateways_explain_a_refusal() {
        let sid = format!("AC{}", "0".repeat(32));
        let twilio = format!("{sid}:tok");
        for (p, status, answer, expected) in [
            (
                provider("meta", "t", "123456789", ""),
                401,
                r#"{"error":{"code":190,"fbtrace_id":"T1"}}"#,
                "Meta Cloud API (kode 190): Access token tidak valid atau kedaluwarsa. Buat token permanen lewat System User di Meta Business. [trace T1]",
            ),
            (
                provider("meta", "t", "123456789", ""),
                500,
                "oops",
                "Meta Cloud API: HTTP 500",
            ),
            (
                provider("360dialog", "k", "", ""),
                400,
                r#"{"meta":{"developer_message":"bad"}}"#,
                "360dialog: bad",
            ),
            (
                provider("twilio", &twilio, "+1415", ""),
                400,
                r#"{"code":63016}"#,
                "Twilio: di luar jendela 24 jam. Isi Content SID template (HX...) yang sudah disetujui.",
            ),
            (
                provider("qiscus", "app:s", "chan", ""),
                422,
                r#"{"errors":[{"message":"no"}]}"#,
                "Qiscus: no. Bila pelanggan belum membalas dalam 24 jam, isi template dengan format namespace/nama_template.",
            ),
            (
                provider("qontak", "t", "chan", "tpl"),
                422,
                r#"{"error":"nope"}"#,
                "Qontak: nope",
            ),
            (
                provider("gokachat", "gkc_x", "", ""),
                422,
                r#"{"error":{"message":"nomor salah"}}"#,
                "GoKaChat error 422: nomor salah",
            ),
        ] {
            let (client, _, _task) = gateway(vec![(status, answer)]).await;
            assert_eq!(
                client.send(&p, "62812", "x").await.unwrap_err().message,
                expected
            );
        }
    }

    #[tokio::test]
    async fn twilio_and_gokachat_requests() {
        let (client, _, task) = gateway(vec![
            (201, r#"{"sid":"SM1"}"#),
            (202, r#"{"data":{"id":"m1","status":"queued"}}"#),
        ])
        .await;
        let sid = format!("AC{}", "0".repeat(32));
        let p = provider("twilio", &format!("{sid}:tok"), "whatsapp:+1415", "");
        let result = client.send(&p, "62812", "a b&c").await.unwrap();
        assert_eq!(result.to_string(), r#"{"mode":"text","messageId":"SM1"}"#);
        let p = provider("gokachat", "gkc_x", " dev1 ", "");
        let result = client.send(&p, "62812", "halo").await.unwrap();
        assert_eq!(result.to_string(), r#"{"id":"m1","status":"queued"}"#);
        let seen = task.await.unwrap();
        assert_eq!(
            body(&seen[0]),
            "From=whatsapp%3A%2B1415&To=whatsapp%3A%2B62812&Body=a+b%26c"
        );
        assert_eq!(
            body(&seen[1]),
            r#"{"to":"62812","text":"halo","deviceId":"dev1"}"#
        );
    }

    #[tokio::test]
    async fn bad_settings_are_refused_before_any_request() {
        let client = Client::new(1).unwrap();
        for p in [
            provider("meta", "t", "abc", ""),
            provider("360dialog", " ", "", ""),
            provider("twilio", "AC1:t", "1", ""),
            provider("qiscus", "app", "c", ""),
            provider("qiscus", "a/b:s", "c", ""),
            provider("qontak", "t", "c", " "),
            provider("kirimi", "u", "d", ""),
            provider("gokachat", "", "", ""),
            provider("lain", "", "", ""),
        ] {
            assert!(client.send(&p, "62812", "x").await.is_err(), "{}", p.kind);
        }
    }

    #[tokio::test]
    async fn an_unreachable_gateway_does_not_leak_the_key() {
        let mut p = provider("mpwa", "KUNCI", "1", "");
        p.api_url = "http://127.0.0.1:1".into();
        let client = Client::new(1).unwrap();
        assert_eq!(
            client.send(&p, "62812", "x").await.unwrap_err().message,
            "fetch failed"
        );
    }
}

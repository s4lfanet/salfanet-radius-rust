//! What a payment gateway's callback says, and whether the gateway said it (`/api/payment/webhook`): Midtrans, Xendit
//! (payment session, invoice, fixed virtual account), Duitku and Tripay. No database here: the caller looks up the
//! secret for [`Callback::gateway`] and hands it to [`Callback::verify`].

use chrono::{DateTime, Utc};
use hmac::{Hmac, KeyInit, Mac};
use md5::Md5;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256, Sha512};

use crate::body::truthy;

/// The secrets of one `payment_gateways` row.
#[derive(Default)]
pub struct Secrets {
    pub midtrans_server_key: Option<String>,
    pub xendit_webhook_token: Option<String>,
    pub duitku_merchant_code: Option<String>,
    pub duitku_api_key: Option<String>,
    pub tripay_private_key: Option<String>,
}

/// Where each gateway puts its proof.
pub struct Proof<'a> {
    /// `x-callback-token`, else `x-signature`, else `x-callback-signature`.
    pub token: Option<&'a str>,
    /// `x-callback-signature` alone.
    pub signature: Option<&'a str>,
    /// `x-callback-event`
    pub event: Option<&'a str>,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Refusal {
    /// The message the legacy route answers with status 401.
    Unsigned(&'static str),
    /// The gateway has no secret here, so nothing it says can be checked.
    Unconfigured,
}

#[derive(Clone, Copy)]
enum Kind {
    Midtrans,
    XenditSession,
    XenditInvoice,
    XenditAccount,
    Duitku,
    Tripay,
    /// Settled from the admin's side; no gateway sent it.
    Local,
}

pub struct Callback {
    kind: Kind,
    pub gateway: &'static str,
    pub order_id: String,
    /// `settlement`, `pending`, `expire`, `cancel`, `deny`, `failed` or the gateway's own word.
    pub status: String,
    pub transaction_id: String,
    pub payment_type: String,
    /// `Some(None)` is an amount that is there but is not a number.
    pub amount: Option<Option<i64>>,
    /// When the gateway says it was paid; `None` with status `settlement` never happens.
    pub paid_at: Option<DateTime<Utc>>,
}

impl Callback {
    /// A QRIS Mandiri payment an admin confirmed: settled like a gateway's, with nothing to verify.
    pub fn qris_own(
        order_id: String,
        payment_type: &str,
        transaction_id: String,
        amount: i64,
        paid_at: DateTime<Utc>,
    ) -> Self {
        Self {
            kind: Kind::Local,
            gateway: "qris_own",
            order_id,
            status: "settlement".to_owned(),
            transaction_id,
            payment_type: payment_type.to_owned(),
            amount: Some(Some(amount)),
            paid_at: Some(paid_at),
        }
    }
}

/// JavaScript's `String(value)` for what a signature is made of.
fn spelled(value: Option<&Value>) -> String {
    match value {
        None => "undefined".to_owned(),
        Some(Value::String(text)) => text.clone(),
        Some(other) => other.to_string(),
    }
}

/// The first of these that is set, as the legacy `a || b || ''`.
fn first(object: &Value, keys: &[&str]) -> String {
    keys.iter()
        .map(|key| &object[*key])
        .find(|value| truthy(value))
        .map(|value| spelled(Some(value)))
        .unwrap_or_default()
}

/// `parseInt`: the digits at the start.
fn leading_integer(text: &str) -> Option<i64> {
    let text = text.trim_start();
    let (sign, digits) = match text.strip_prefix('-') {
        Some(rest) => (-1, rest),
        None => (1, text.strip_prefix('+').unwrap_or(text)),
    };
    let end = digits
        .find(|c: char| !c.is_ascii_digit())
        .unwrap_or(digits.len());
    digits[..end].parse::<i64>().ok().map(|n| sign * n)
}

fn amount_of(value: &Value) -> Option<Option<i64>> {
    truthy(value).then(|| leading_integer(&spelled(Some(value))))
}

/// The body as the legacy route reads it: a form for Duitku, JSON otherwise.
pub fn parse(content_type: &str, raw: &[u8]) -> Option<Value> {
    if content_type.contains("application/x-www-form-urlencoded") {
        let mut fields = Map::new();
        for (key, value) in url::form_urlencoded::parse(raw) {
            fields.insert(key.into_owned(), Value::String(value.into_owned()));
        }
        Some(Value::Object(fields))
    } else {
        serde_json::from_slice(raw).ok()
    }
}

/// Which gateway this is and what it reports. `None` for a shape none of them sends, and for an order id that is not
/// text.
pub fn read(body: &Value, event_header: Option<&str>, now: DateTime<Utc>) -> Option<Callback> {
    let enveloped = truthy(&body["event"]) && truthy(&body["data"]);
    let payload = if enveloped { &body["data"] } else { body };
    let has = |key: &str| truthy(&payload[key]);
    let text = |value: &Value| value.as_str().map(str::to_owned);
    let session = body["event"].as_str().filter(|event| {
        event.starts_with("payment_session.") && truthy(&body["data"]["reference_id"])
    });
    let settled = |status: &str| (status == "settlement").then_some(now);

    if has("order_id") && has("transaction_status") {
        let reported = payload["transaction_status"].as_str().unwrap_or_default();
        let status = match reported {
            "capture" if payload["fraud_status"].as_str() == Some("accept") => "settlement",
            "settlement" | "cancel" | "deny" | "expire" => reported,
            _ => "pending",
        }
        .to_owned();
        return Some(Callback {
            kind: Kind::Midtrans,
            gateway: "midtrans",
            order_id: text(&payload["order_id"])?,
            paid_at: settled(&status),
            status,
            transaction_id: first(payload, &["transaction_id"]),
            payment_type: first(payload, &["payment_type"]),
            amount: amount_of(&payload["gross_amount"]),
        });
    }
    if let Some(event) = session {
        let data = &body["data"];
        let status = match event {
            "payment_session.completed" => "settlement".to_owned(),
            "payment_session.expired" => "expire".to_owned(),
            _ => {
                let own = first(data, &["status"]);
                let own = if own.is_empty() {
                    event.split('.').nth(1).unwrap_or_default().to_owned()
                } else {
                    own
                };
                own.to_lowercase()
            }
        };
        let amount = spelled(Some(&data["amount"]))
            .parse::<f64>()
            .ok()
            .filter(|n| n.is_finite() && *n > 0.0);
        return Some(Callback {
            kind: Kind::XenditSession,
            gateway: "xendit",
            order_id: spelled(Some(&data["reference_id"])),
            paid_at: (event == "payment_session.completed").then_some(now),
            status,
            transaction_id: first(data, &["payment_session_id", "payment_id"]),
            payment_type: first(data, &["payment_channel", "channel_code"]),
            // Within `i64` for any amount a column can hold.
            #[allow(clippy::cast_possible_truncation)]
            amount: amount.map(|n| Some(n.round() as i64)),
        });
    }
    if has("external_id") && has("status") {
        let status = match payload["status"].as_str()?.to_lowercase().as_str() {
            "paid" => "settlement".to_owned(),
            "expired" => "expire".to_owned(),
            other => other.to_owned(),
        };
        let paid_at = (status == "settlement").then(|| moment(&body["paid_at"]).unwrap_or(now));
        return Some(Callback {
            kind: Kind::XenditInvoice,
            gateway: "xendit",
            order_id: text(&payload["external_id"])?,
            status,
            transaction_id: first(payload, &["id"]),
            payment_type: first(payload, &["payment_channel", "payment_method"]),
            amount: amount_of(&payload["amount"]),
            paid_at,
        });
    }
    if has("payment_id") && has("external_id") && has("bank_code") {
        return Some(Callback {
            kind: Kind::XenditAccount,
            gateway: "xendit",
            order_id: text(&payload["external_id"])?,
            status: "settlement".to_owned(),
            transaction_id: first(payload, &["payment_id", "id"]),
            payment_type: format!("va_{}", spelled(Some(&payload["bank_code"]))),
            amount: amount_of(&payload["amount"]),
            paid_at: Some(moment(&payload["transaction_timestamp"]).unwrap_or(now)),
        });
    }
    if has("merchantOrderId") && has("resultCode") {
        let status = match payload["resultCode"].as_str() {
            Some("00") => "settlement",
            Some("01") => "pending",
            _ => "failed",
        }
        .to_owned();
        return Some(Callback {
            kind: Kind::Duitku,
            gateway: "duitku",
            order_id: text(&payload["merchantOrderId"])?,
            paid_at: settled(&status),
            status,
            transaction_id: first(payload, &["reference"]),
            payment_type: first(payload, &["paymentMethod"]),
            amount: amount_of(&payload["amount"]),
        });
    }
    if event_header == Some("payment_status")
        || (has("merchant_ref") && has("reference") && has("status"))
    {
        let reported = first(payload, &["status"]).to_uppercase();
        let status = match reported.as_str() {
            "PAID" => "settlement".to_owned(),
            "EXPIRED" => "expire".to_owned(),
            "FAILED" => "failed".to_owned(),
            "UNPAID" => "pending".to_owned(),
            other => other.to_lowercase(),
        };
        let paid_at = (status == "settlement").then(|| {
            payload["paid_at"]
                .as_i64()
                .and_then(|seconds| DateTime::from_timestamp(seconds, 0))
                .unwrap_or(now)
        });
        return Some(Callback {
            kind: Kind::Tripay,
            gateway: "tripay",
            order_id: text(&payload["merchant_ref"])?,
            status,
            transaction_id: first(payload, &["reference"]),
            payment_type: first(payload, &["payment_method"]),
            amount: amount_of(&payload["total_amount"]),
            paid_at,
        });
    }
    None
}

/// A time the gateway wrote with its own offset.
fn moment(value: &Value) -> Option<DateTime<Utc>> {
    DateTime::parse_from_rfc3339(value.as_str()?)
        .ok()
        .map(|time| time.with_timezone(&Utc))
}

/// Compares without stopping at the first difference.
fn same(received: Option<&str>, expected: &str) -> bool {
    received.is_some_and(|received| {
        !received.is_empty()
            && received.len() == expected.len()
            && received
                .bytes()
                .zip(expected.bytes())
                .fold(0, |seen, (a, b)| seen | (a ^ b))
                == 0
    })
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

impl Callback {
    /// Whether the gateway that holds `secrets` sent this. A missing secret refuses: there is nothing to check.
    pub fn verify(
        &self,
        secrets: &Secrets,
        proof: &Proof<'_>,
        body: &Value,
        raw: &[u8],
    ) -> Result<(), Refusal> {
        let set = |secret: &Option<String>| {
            secret
                .clone()
                .filter(|s| !s.is_empty())
                .ok_or(Refusal::Unconfigured)
        };
        let enveloped = truthy(&body["event"]) && truthy(&body["data"]);
        let payload = if enveloped { &body["data"] } else { body };
        let accept = |good: bool, message| good.then_some(()).ok_or(Refusal::Unsigned(message));
        match self.kind {
            Kind::Local => Err(Refusal::Unconfigured),
            Kind::Midtrans => {
                let key = set(&secrets.midtrans_server_key)?;
                let signed = format!(
                    "{}{}{}{key}",
                    self.order_id,
                    spelled(payload.get("status_code")),
                    spelled(payload.get("gross_amount")),
                );
                let expected = hex(&Sha512::digest(signed.as_bytes()));
                accept(
                    same(payload["signature_key"].as_str(), &expected),
                    "Invalid signature",
                )
            }
            Kind::XenditSession | Kind::XenditInvoice | Kind::XenditAccount => {
                let token = set(&secrets.xendit_webhook_token)?;
                if token.trim().is_empty() {
                    return Err(Refusal::Unconfigured);
                }
                accept(same(proof.token, &token), "Invalid token")
            }
            Kind::Duitku => {
                let key = set(&secrets.duitku_api_key)?;
                let signed = format!(
                    "{}{}{}{key}",
                    secrets.duitku_merchant_code.as_deref().unwrap_or("null"),
                    spelled(payload.get("amount")),
                    self.order_id,
                );
                let expected = hex(&Md5::digest(signed.as_bytes()));
                accept(
                    same(payload["signature"].as_str(), &expected),
                    "Invalid signature",
                )
            }
            Kind::Tripay => {
                let key = set(&secrets.tripay_private_key)?;
                if proof.signature.is_none_or(str::is_empty) {
                    return Err(Refusal::Unsigned("Missing signature"));
                }
                let mut mac = Hmac::<Sha256>::new_from_slice(key.as_bytes())
                    .map_err(|_| Refusal::Unconfigured)?;
                mac.update(raw);
                let expected = hex(&mac.finalize().into_bytes());
                accept(same(proof.signature, &expected), "Invalid signature")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::*;

    fn now() -> DateTime<Utc> {
        DateTime::from_timestamp(1_798_000_000, 0).unwrap_or_default()
    }

    #[test]
    fn reads_the_amount_like_parse_int() {
        assert_eq!(amount_of(&json!("150000.00")), Some(Some(150_000)));
        assert_eq!(amount_of(&json!(150_000)), Some(Some(150_000)));
        assert_eq!(amount_of(&json!("abc")), Some(None));
        assert_eq!(amount_of(&json!("")), None);
    }

    #[test]
    fn nothing_is_accepted_without_a_secret() {
        let body = json!({ "order_id": "INV-1", "transaction_status": "settlement" });
        let proof = Proof {
            token: None,
            signature: None,
            event: None,
        };
        let callback = read(&body, proof.event, now());
        assert_eq!(
            callback.map(|c| c.verify(&Secrets::default(), &proof, &body, b"")),
            Some(Err(Refusal::Unconfigured))
        );
    }

    #[test]
    fn a_wrong_or_empty_proof_is_not_the_same() {
        assert!(same(Some("abc"), "abc"));
        assert!(!same(Some("abd"), "abc"));
        assert!(!same(Some("ab"), "abc"));
        assert!(!same(Some(""), ""));
        assert!(!same(None, "abc"));
    }

    #[test]
    fn a_capture_counts_only_when_fraud_checks_accept_it() {
        let status = |fraud: &str| {
            let body =
                json!({ "order_id": "x", "transaction_status": "capture", "fraud_status": fraud });
            read(&body, None, now()).map(|c| (c.status, c.paid_at.is_some()))
        };
        assert_eq!(status("accept"), Some(("settlement".to_owned(), true)));
        assert_eq!(status("challenge"), Some(("pending".to_owned(), false)));
    }
}

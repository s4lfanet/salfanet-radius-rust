//! Asking Midtrans, Xendit, Duitku or Tripay for a payment page. Each request is built as the legacy service sends
//! it; errors are worded as the legacy route passes them on.

use std::time::Duration;

use md5::{Digest, Md5};
use serde_json::{Value, json};

/// Where the gateways are, unless a test stand-in on this machine takes their place.
#[derive(Clone, Default)]
pub struct Gateways {
    standin: Option<String>,
    http: reqwest::Client,
}

#[derive(Debug, Clone, Copy)]
pub enum Kind {
    Midtrans,
    Xendit,
    Duitku,
    Tripay,
}

/// What the gateway gave back.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Created {
    pub payment_url: String,
    pub snap_token: String,
    pub transaction_id: String,
    pub qr_string: String,
}

pub struct Buyer<'a> {
    pub name: &'a str,
    pub email: &'a str,
    pub phone: &'a str,
}

/// One payment to be made. The secrets are whichever the gateway needs.
pub struct Order<'a> {
    pub order_id: &'a str,
    pub amount: i64,
    pub buyer: Buyer<'a>,
    pub description: &'a str,
    /// The id and name of the one line on the bill.
    pub item_id: &'a str,
    pub item_name: &'a str,
    /// Where the buyer's browser goes afterwards.
    pub success_url: &'a str,
    pub failed_url: &'a str,
    pub pending_url: &'a str,
    pub return_url: &'a str,
    /// Where the gateway reports the payment.
    pub callback_url: &'a str,
    /// Duitku's or Tripay's channel.
    pub method: &'a str,
}

#[derive(Default)]
pub struct Keys {
    pub production: bool,
    pub merchant_code: String,
    /// Midtrans server key, Xendit secret key, Duitku or Tripay API key.
    pub api_key: String,
    pub private_key: String,
}

struct Outgoing {
    url: String,
    /// `Basic` user (with an empty password), or a bearer token.
    basic: Option<String>,
    bearer: Option<String>,
    body: Value,
}

const DAY: i64 = 86_400;

impl Gateways {
    /// `standin` is for tests: a plain-HTTP server on this machine. Anything else is refused, so a setting cannot send
    /// keys and payments elsewhere.
    #[must_use]
    pub fn new(standin: Option<&str>) -> Self {
        let standin = standin.and_then(|raw| {
            let url = url::Url::parse(raw).ok()?;
            let here = matches!(url.host_str(), Some("127.0.0.1" | "localhost" | "[::1]"));
            (url.scheme() == "http" && here).then(|| raw.trim_end_matches('/').to_owned())
        });
        Self {
            standin,
            ..Self::default()
        }
    }

    fn url(&self, host: &str, path: &str) -> String {
        match &self.standin {
            Some(standin) => format!("{standin}/{host}{path}"),
            None => format!("https://{host}{path}"),
        }
    }

    fn outgoing(
        &self,
        kind: Kind,
        keys: &Keys,
        order: &Order<'_>,
        now: i64,
        expires: &str,
    ) -> Outgoing {
        let Order { buyer, .. } = order;
        match kind {
            Kind::Midtrans => Outgoing {
                url: self.url(
                    if keys.production {
                        "app.midtrans.com"
                    } else {
                        "app.sandbox.midtrans.com"
                    },
                    "/snap/v1/transactions",
                ),
                basic: Some(keys.api_key.clone()),
                bearer: None,
                body: json!({
                    "transaction_details": { "order_id": order.order_id, "gross_amount": order.amount },
                    "customer_details": { "first_name": buyer.name, "email": buyer.email, "phone": buyer.phone },
                    "item_details": [{ "id": order.item_id, "name": order.item_name, "price": order.amount, "quantity": 1 }],
                    "callbacks": { "finish": order.success_url, "error": order.failed_url, "pending": order.pending_url },
                    "notification_url": order.callback_url,
                }),
            },
            Kind::Xendit => {
                let name: String = buyer.name.trim().chars().take(50).collect();
                let mut body = json!({
                    "reference_id": order.order_id,
                    "session_type": "PAY",
                    "mode": "PAYMENT_LINK",
                    "amount": order.amount,
                    "currency": "IDR",
                    "country": "ID",
                    "capture_method": "AUTOMATIC",
                    "description": order.description.chars().take(1000).collect::<String>(),
                    "customer": {
                        "reference_id": format!("cust-{}", order.order_id).chars().take(64).collect::<String>(),
                        "type": "INDIVIDUAL",
                        "individual_detail": { "given_names": if name.is_empty() { "Pelanggan" } else { &name } },
                    },
                    "expires_at": expires,
                });
                // Xendit takes HTTPS return addresses only.
                for (key, url) in [
                    ("success_return_url", order.success_url),
                    ("cancel_return_url", order.failed_url),
                ] {
                    if url.to_ascii_lowercase().starts_with("https://") {
                        body[key] = json!(url);
                    }
                }
                Outgoing {
                    url: self.url("api.xendit.co", "/sessions"),
                    basic: Some(keys.api_key.trim().to_owned()),
                    bearer: None,
                    body,
                }
            }
            Kind::Duitku => {
                let signature = hex(&Md5::digest(
                    format!(
                        "{}{}{}{}",
                        keys.merchant_code, order.order_id, order.amount, keys.api_key
                    )
                    .as_bytes(),
                ));
                let (first, rest) = buyer.name.split_once(' ').unwrap_or((buyer.name, ""));
                let or = |value: &str, other: &str| {
                    if value.is_empty() {
                        other.to_owned()
                    } else {
                        value.to_owned()
                    }
                };
                Outgoing {
                    url: self.url(
                        if keys.production {
                            "passport.duitku.com"
                        } else {
                            "sandbox.duitku.com"
                        },
                        "/webapi/api/merchant/v2/inquiry",
                    ),
                    basic: None,
                    bearer: None,
                    body: json!({
                        "merchantCode": keys.merchant_code,
                        "paymentAmount": order.amount,
                        "merchantOrderId": order.order_id,
                        "productDetails": order.description,
                        "customerVaName": buyer.name,
                        "email": buyer.email,
                        "phoneNumber": buyer.phone,
                        "itemDetails": [{ "name": order.description, "price": order.amount, "quantity": 1 }],
                        "customerDetail": {
                            "firstName": or(first, "Customer"),
                            "lastName": or(rest, "Name"),
                            "email": buyer.email,
                            "phoneNumber": buyer.phone,
                        },
                        "callbackUrl": order.callback_url,
                        "returnUrl": order.return_url,
                        "signature": signature,
                        "expiryPeriod": 1440,
                        "paymentMethod": order.method,
                    }),
                }
            }
            Kind::Tripay => {
                let signature = tripay_signature(keys, order);
                Outgoing {
                    url: self.url(
                        "tripay.co.id",
                        if keys.production {
                            "/api/transaction/create"
                        } else {
                            "/api-sandbox/transaction/create"
                        },
                    ),
                    basic: None,
                    bearer: Some(keys.api_key.clone()),
                    body: json!({
                        "method": order.method,
                        "merchant_ref": order.order_id,
                        "amount": order.amount,
                        "customer_name": buyer.name,
                        "customer_email": buyer.email,
                        "customer_phone": buyer.phone,
                        "order_items": [{ "name": order.item_name, "price": order.amount, "quantity": 1 }],
                        "return_url": order.return_url,
                        "callback_url": order.callback_url,
                        "expired_time": now + DAY,
                        "signature": signature,
                    }),
                }
            }
        }
    }

    /// The channels Duitku offers for `amount` (`None`: not a number, as legacy sends it).
    ///
    /// # Errors
    ///
    /// Why there is no list.
    pub async fn duitku_methods(
        &self,
        production: bool,
        merchant: &str,
        api_key: &str,
        amount: Option<i64>,
        datetime: &str,
    ) -> Result<Vec<Value>, String> {
        let host = if production {
            "passport.duitku.com"
        } else {
            "sandbox.duitku.com"
        };
        let signed = amount.map_or_else(|| "NaN".to_owned(), |a| a.to_string());
        let signature = hex(&Md5::digest(
            format!("{merchant}{signed}{datetime}{api_key}").as_bytes(),
        ));
        let body = json!({ "merchantcode": merchant, "amount": amount, "datetime": datetime, "signature": signature });
        let response = self
            .http
            .post(self.url(host, "/webapi/api/merchant/paymentmethod/getpaymentmethod"))
            .timeout(Duration::from_secs(8))
            .header("content-type", "application/json")
            .body(body.to_string())
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        let ok = response.status().is_success();
        let text = response
            .text()
            .await
            .map_err(|e| e.without_url().to_string())?;
        let mut answer: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        match answer.get_mut("paymentFee").map(Value::take) {
            Some(Value::Array(methods)) if ok && !methods.is_empty() => Ok(methods),
            _ => Err("no paymentFee".to_owned()),
        }
    }

    /// `now` is the Unix time in seconds and `expires` the same moment a day later, as ISO text.
    ///
    /// # Errors
    ///
    /// Why no payment page was made, worded for the legacy `details` field.
    pub async fn create(
        &self,
        kind: Kind,
        keys: &Keys,
        order: &Order<'_>,
        now: i64,
        expires: &str,
    ) -> Result<Created, String> {
        if matches!(kind, Kind::Xendit) && keys.api_key.trim().is_empty() {
            return Err("Xendit API key belum diisi.".to_owned());
        }
        let out = self.outgoing(kind, keys, order, now, expires);
        let mut request = self
            .http
            .post(&out.url)
            .timeout(Duration::from_secs(20))
            .header("accept", "application/json")
            .header("content-type", "application/json")
            .body(out.body.to_string());
        if let Some(user) = &out.basic {
            request = request.basic_auth(user, Some(""));
        }
        if let Some(token) = &out.bearer {
            request = request.bearer_auth(token);
        }
        // Without the address: it says nothing the log needs.
        let response = request
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        let status = response.status();
        let text = response
            .text()
            .await
            .map_err(|e| e.without_url().to_string())?;
        answer(kind, status.as_u16(), &text)
    }
}

fn tripay_signature(keys: &Keys, order: &Order<'_>) -> String {
    use hmac::{Hmac, KeyInit, Mac};
    let Ok(mut mac) = Hmac::<sha2::Sha256>::new_from_slice(keys.private_key.as_bytes()) else {
        return String::new();
    };
    mac.update(format!("{}{}{}", keys.merchant_code, order.order_id, order.amount).as_bytes());
    hex(&mac.finalize().into_bytes())
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|byte| format!("{byte:02x}")).collect()
}

fn answer(kind: Kind, status: u16, text: &str) -> Result<Created, String> {
    let body: Value = serde_json::from_str(text).unwrap_or(Value::Null);
    let ok = (200..300).contains(&status);
    let field = |value: &Value| match value {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => String::new(),
    };
    let or = |first: &Value, second: &Value| {
        Some(field(first))
            .filter(|v| !v.is_empty())
            .unwrap_or_else(|| field(second))
    };
    match kind {
        Kind::Midtrans => {
            if !ok {
                return Err(format!(
                    "Midtrans API is returning API error. HTTP status code: {status}. API response: {}",
                    if body.is_null() {
                        text.to_owned()
                    } else {
                        body.to_string()
                    }
                ));
            }
            Ok(Created {
                payment_url: field(&body["redirect_url"]),
                snap_token: field(&body["token"]),
                ..Created::default()
            })
        }
        Kind::Xendit => {
            if ok && !field(&body["payment_link_url"]).is_empty() {
                return Ok(Created {
                    payment_url: field(&body["payment_link_url"]),
                    transaction_id: field(&body["payment_session_id"]),
                    ..Created::default()
                });
            }
            if status == 401 || status == 403 {
                return Err(
                    "Xendit menolak API key. Periksa secret key di pengaturan payment gateway."
                        .to_owned(),
                );
            }
            let message = Some(field(&body["message"]))
                .filter(|m| !m.is_empty())
                .unwrap_or_else(|| format!("HTTP {status}"));
            let code = or(&body["error_code"], &body["code"]);
            Err(if code.is_empty() {
                format!("Xendit: {message}")
            } else {
                format!("Xendit: {message} ({code})")
            })
        }
        Kind::Duitku => {
            if !ok || body["statusCode"].as_str() != Some("00") {
                let message = Some(or(&body["statusMessage"], &body["Message"]))
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| body.to_string());
                let code = Some(field(&body["statusCode"]))
                    .filter(|c| !c.is_empty())
                    .unwrap_or_else(|| status.to_string());
                return Err(format!("Duitku error [{code}]: {message}"));
            }
            Ok(Created {
                payment_url: field(&body["paymentUrl"]),
                transaction_id: field(&body["reference"]),
                qr_string: field(&body["qrString"]),
                ..Created::default()
            })
        }
        Kind::Tripay => {
            if !ok || body["success"].as_bool() != Some(true) {
                return Err(Some(field(&body["message"]))
                    .filter(|m| !m.is_empty())
                    .unwrap_or_else(|| "Failed to create Tripay transaction".to_owned()));
            }
            let data = &body["data"];
            Ok(Created {
                payment_url: or(&data["checkout_url"], &data["pay_url"]),
                transaction_id: field(&data["reference"]),
                qr_string: field(&data["qr_code"]),
                ..Created::default()
            })
        }
    }
}

impl Gateways {
    /// Tripay's answer to "which channels are there".
    ///
    /// # Errors
    ///
    /// Why there is none.
    pub async fn tripay_channels(&self, production: bool, api_key: &str) -> Result<Value, String> {
        let path = if production {
            "/api/merchant/payment-channel"
        } else {
            "/api-sandbox/merchant/payment-channel"
        };
        let response = self
            .http
            .get(self.url("tripay.co.id", path))
            .timeout(Duration::from_secs(20))
            .header("content-type", "application/json")
            .bearer_auth(api_key)
            .send()
            .await
            .map_err(|e| e.without_url().to_string())?;
        let ok = response.status().is_success();
        let text = response
            .text()
            .await
            .map_err(|e| e.without_url().to_string())?;
        let answer: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
        if ok {
            Ok(answer)
        } else {
            Err("Failed to get payment channels".to_owned())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_stand_in_on_this_machine_replaces_a_gateway() {
        let url = |standin| Gateways::new(standin).url("api.xendit.co", "/sessions");
        let real = "https://api.xendit.co/sessions";
        assert_eq!(url(None), real);
        assert_eq!(url(Some("http://192.0.2.1:9")), real);
        assert_eq!(url(Some("https://127.0.0.1:9")), real);
        assert_eq!(url(Some("http://127.0.0.1.example.com")), real);
        assert_eq!(
            url(Some("http://127.0.0.1:9/")),
            "http://127.0.0.1:9/api.xendit.co/sessions"
        );
    }

    #[test]
    fn a_refusal_is_worded_as_the_legacy_services_do() {
        assert_eq!(
            answer(
                Kind::Duitku,
                200,
                r#"{"statusCode":"01","statusMessage":"Minimum Payment 10000"}"#
            ),
            Err("Duitku error [01]: Minimum Payment 10000".to_owned())
        );
        assert_eq!(
            answer(Kind::Tripay, 400, "{}"),
            Err("Failed to create Tripay transaction".to_owned())
        );
    }
}

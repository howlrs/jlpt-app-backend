//! Stripe との最小限のやりとり: 買い切り価格の取得、Checkout Session の作成・取得、
//! Webhook 署名の検証。SDK は使わず Stripe の REST API を直接呼ぶ。

use std::{collections::HashMap, time::Duration};

use log::warn;
use ring::hmac;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use tokio::sync::OnceCell;

const API_BASE: &str = "https://api.stripe.com/v1";

/// 応答の形をアカウントの既定バージョンに左右させないため、使う API バージョンを固定する。
/// (Webhook の本文は、Stripe ダッシュボードで Webhook エンドポイントに設定したバージョンで届く)
const API_VERSION: &str = "2026-11-18.endive";

/// Stripe ダッシュボードで、この購入の流れの Checkout Session を見分けるためのラベル。
const INTEGRATION_IDENTIFIER: &str = "jlpt_ad_free_qcmcuedz";

/// Stripe の公式ライブラリと同じ既定値。署名の時刻からこれ以上たったイベントは再送とみなして拒否する。
const WEBHOOK_TOLERANCE_SECS: i64 = 300;

/// この値を `metadata.purpose` に持つ Checkout Session だけを広告非表示の購入として扱う。
/// 同じ Stripe アカウントで受けている他の決済を取り違えないため。
pub const PURPOSE_AD_FREE: &str = "jlpt_ad_free";

pub struct Stripe {
    api_key: String,
    webhook_secret: String,
    price_id: String,
    /// 決済後・キャンセル時に戻す先 (例: `https://jlpt.howlrs.net`)。末尾の `/` は付けない。
    return_base: String,
    http: reqwest::Client,
    offer: OnceCell<Offer>,
}

/// 購入画面に出す価格。Stripe の Price は作成後に金額を変えられないので、一度取得したら使い回す。
#[derive(Debug, Clone, Serialize)]
pub struct Offer {
    /// 最小通貨単位の金額 (JPY なら円)
    pub amount: i64,
    pub currency: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct CheckoutSession {
    pub id: String,
    #[serde(default)]
    pub mode: String,
    #[serde(default)]
    pub payment_status: String,
    pub client_reference_id: Option<String>,
    pub metadata: Option<HashMap<String, String>>,
    pub amount_total: Option<i64>,
    pub currency: Option<String>,
    pub payment_intent: Option<String>,
    pub url: Option<String>,
}

impl CheckoutSession {
    /// このアプリが作った広告非表示の購入か。
    pub fn is_ad_free_purchase(&self) -> bool {
        self.mode == "payment"
            && self
                .metadata
                .as_ref()
                .and_then(|m| m.get("purpose"))
                .is_some_and(|purpose| purpose == PURPOSE_AD_FREE)
    }

    /// 支払いの済んだ広告非表示の購入なら、購入者の user_id。
    /// コンビニ払いなど後から支払う方法では、支払いが済むまで `None`。
    pub fn paid_ad_free_buyer(&self) -> Option<&str> {
        let paid = matches!(self.payment_status.as_str(), "paid" | "no_payment_required");
        if !(paid && self.is_ad_free_purchase()) {
            return None;
        }
        self.client_reference_id
            .as_deref()
            .filter(|user_id| !user_id.is_empty())
    }
}

#[derive(Debug, Deserialize)]
pub struct Event {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub data: EventData,
}

#[derive(Debug, Deserialize)]
pub struct EventData {
    pub object: serde_json::Value,
}

#[derive(Debug, PartialEq, Eq)]
pub enum SignatureError {
    /// `t=` か `v1=` がない
    MalformedHeader,
    /// どの `v1` 署名とも一致しない
    Mismatch,
    /// 署名の時刻が古すぎる
    Expired,
}

impl Stripe {
    /// `STRIPE_API_KEY`・`STRIPE_WEBHOOK_SECRET`・`STRIPE_PRICE_ID` がそろっていれば有効。
    /// `STRIPE_API_KEY` は、Checkout Sessions (書き込み) と Prices (読み取り) だけを許可した
    /// 制限付きキー (`rk_...`) を使う。
    /// どれかが欠けていれば `None` を返し、購入まわりのエンドポイントは「受付停止中」を返す。
    pub fn from_env() -> Option<Self> {
        let read = |name: &str| {
            std::env::var(name)
                .ok()
                .map(|v| v.trim().to_string())
                .filter(|v| !v.is_empty())
        };
        let (Some(api_key), Some(webhook_secret), Some(price_id)) = (
            read("STRIPE_API_KEY"),
            read("STRIPE_WEBHOOK_SECRET"),
            read("STRIPE_PRICE_ID"),
        ) else {
            warn!(
                "STRIPE_API_KEY / STRIPE_WEBHOOK_SECRET / STRIPE_PRICE_ID のいずれかが未設定のため、広告非表示の購入は受け付けない"
            );
            return None;
        };
        let return_base = read("FRONTEND_URL")
            .unwrap_or_else(|| "https://jlpt.howlrs.net".to_string())
            .trim_end_matches('/')
            .to_string();
        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(20))
            .build()
            .ok()?;
        Some(Self {
            api_key,
            webhook_secret,
            price_id,
            return_base,
            http,
            offer: OnceCell::new(),
        })
    }

    pub async fn offer(&self) -> Result<Offer, String> {
        #[derive(Deserialize)]
        struct Price {
            active: bool,
            currency: String,
            #[serde(rename = "type")]
            kind: String,
            unit_amount: Option<i64>,
        }

        self.offer
            .get_or_try_init(|| async {
                let price: Price = self
                    .send(
                        self.http
                            .get(format!("{API_BASE}/prices/{}", self.price_id)),
                    )
                    .await?;
                if !price.active {
                    return Err(
                        "STRIPE_PRICE_ID の価格が無効 (active=false) になっている".to_string()
                    );
                }
                if price.kind != "one_time" {
                    return Err(format!(
                        "STRIPE_PRICE_ID が買い切りの価格ではない (type={})",
                        price.kind
                    ));
                }
                let amount = price
                    .unit_amount
                    .ok_or("STRIPE_PRICE_ID の価格に金額がない")?;
                Ok(Offer {
                    amount,
                    currency: price.currency,
                })
            })
            .await
            .cloned()
    }

    pub async fn create_checkout_session(
        &self,
        user_id: &str,
        email: &str,
    ) -> Result<CheckoutSession, String> {
        let form = checkout_form(&self.price_id, user_id, email, &self.return_base);
        let key = checkout_idempotency_key(user_id, chrono::Utc::now().timestamp());
        self.send(
            self.http
                .post(format!("{API_BASE}/checkout/sessions"))
                .header("Idempotency-Key", key)
                .form(&form),
        )
        .await
    }

    pub async fn retrieve_checkout_session(&self, id: &str) -> Result<CheckoutSession, String> {
        if !is_checkout_session_id(id) {
            return Err("Checkout Session ID の形式ではない".to_string());
        }
        self.send(self.http.get(format!("{API_BASE}/checkout/sessions/{id}")))
            .await
    }

    pub fn verify_webhook(&self, payload: &[u8], header: &str) -> Result<(), SignatureError> {
        verify_signature(
            &self.webhook_secret,
            payload,
            header,
            chrono::Utc::now().timestamp(),
        )
    }

    async fn send<T: DeserializeOwned>(
        &self,
        request: reqwest::RequestBuilder,
    ) -> Result<T, String> {
        let response = request
            .bearer_auth(&self.api_key)
            .header("Stripe-Version", API_VERSION)
            .send()
            .await
            .map_err(|e| format!("Stripe に接続できない: {e}"))?;
        let status = response.status();
        let body = response
            .text()
            .await
            .map_err(|e| format!("Stripe の応答を読めない: {e}"))?;
        if !status.is_success() {
            let message = serde_json::from_str::<serde_json::Value>(&body)
                .ok()
                .and_then(|v| v["error"]["message"].as_str().map(str::to_string))
                .unwrap_or(body);
            return Err(format!("Stripe API {status}: {message}"));
        }
        serde_json::from_str(&body).map_err(|e| format!("Stripe の応答を解釈できない: {e}"))
    }
}

/// Checkout Session 作成のフォーム。購入者は `client_reference_id` で結び付ける
/// (セッションはサーバーだけが作るので、この値は信頼できる)。
fn checkout_form(
    price_id: &str,
    user_id: &str,
    email: &str,
    return_base: &str,
) -> Vec<(&'static str, String)> {
    vec![
        ("mode", "payment".to_string()),
        ("integration_identifier", INTEGRATION_IDENTIFIER.to_string()),
        ("line_items[0][price]", price_id.to_string()),
        ("line_items[0][quantity]", "1".to_string()),
        ("client_reference_id", user_id.to_string()),
        ("customer_email", email.to_string()),
        ("metadata[purpose]", PURPOSE_AD_FREE.to_string()),
        ("metadata[user_id]", user_id.to_string()),
        (
            "payment_intent_data[metadata][purpose]",
            PURPOSE_AD_FREE.to_string(),
        ),
        (
            "payment_intent_data[metadata][user_id]",
            user_id.to_string(),
        ),
        (
            "success_url",
            format!("{return_base}/ad-free/success?session_id={{CHECKOUT_SESSION_ID}}"),
        ),
        ("cancel_url", format!("{return_base}/ad-free?canceled=1")),
    ]
}

/// 同じ利用者が10分以内に作る Checkout Session は同じものにする (Stripe は同じキー・同じ内容の
/// 要求に最初の応答を返す)。2つのタブで購入ボタンを押しても決済画面は1つになり、二重に払えない。
/// Stripe の勧めに従い、キーに利用者を特定できる値をそのまま入れずハッシュにする。
const CHECKOUT_REUSE_WINDOW_SECS: i64 = 600;

fn checkout_idempotency_key(user_id: &str, now: i64) -> String {
    let window = now.div_euclid(CHECKOUT_REUSE_WINDOW_SECS);
    let digest = ring::digest::digest(
        &ring::digest::SHA256,
        format!("{PURPOSE_AD_FREE}:{user_id}:{window}").as_bytes(),
    );
    format!("ad-free-checkout-{}", hex::encode(digest.as_ref()))
}

/// 利用者から受け取った ID を Stripe の URL パスに入れる前の確認。
pub fn is_checkout_session_id(id: &str) -> bool {
    id.starts_with("cs_")
        && id.len() <= 255
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// `Stripe-Signature: t=<秒>,v1=<hex>[,v1=<hex>...]` を検証する。
/// 署名対象は `"<t>.<受信したそのままの本文>"`、鍵は `whsec_...` の文字列全体 (HMAC-SHA256)。
pub fn verify_signature(
    secret: &str,
    payload: &[u8],
    header: &str,
    now: i64,
) -> Result<(), SignatureError> {
    let mut timestamp: Option<&str> = None;
    let mut signatures: Vec<Vec<u8>> = Vec::new();
    for item in header.split(',') {
        let Some((key, value)) = item.trim().split_once('=') else {
            continue;
        };
        match key {
            "t" => timestamp = Some(value),
            "v1" => {
                if let Ok(signature) = hex::decode(value) {
                    signatures.push(signature);
                }
            }
            _ => {}
        }
    }
    let raw_timestamp = timestamp.ok_or(SignatureError::MalformedHeader)?;
    let issued_at: i64 = raw_timestamp
        .parse()
        .map_err(|_| SignatureError::MalformedHeader)?;
    if signatures.is_empty() {
        return Err(SignatureError::MalformedHeader);
    }

    let mut signed = Vec::with_capacity(raw_timestamp.len() + 1 + payload.len());
    signed.extend_from_slice(raw_timestamp.as_bytes());
    signed.push(b'.');
    signed.extend_from_slice(payload);

    let key = hmac::Key::new(hmac::HMAC_SHA256, secret.as_bytes());
    // ring::hmac::verify は定数時間で比較する
    if !signatures
        .iter()
        .any(|signature| hmac::verify(&key, &signed, signature).is_ok())
    {
        return Err(SignatureError::Mismatch);
    }
    if now.saturating_sub(issued_at) > WEBHOOK_TOLERANCE_SECS {
        return Err(SignatureError::Expired);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SECRET: &str = "whsec_test_secret";
    const PAYLOAD: &[u8] = br#"{"id":"evt_1","type":"checkout.session.completed"}"#;
    // python3 -c 'import hmac,hashlib; print(hmac.new(b"whsec_test_secret", b"1700000000." + PAYLOAD, hashlib.sha256).hexdigest())'
    // で求めた値 (この実装とは別に計算した既知の署名)
    const SIGNATURE: &str = "a13d4b1f9003bc2fb6c06224e878b6056185eaa50d40e1e7dc05517f8af41d7b";

    #[test]
    fn accepts_a_valid_signature() {
        let header = format!("t=1700000000,v1={SIGNATURE}");
        assert_eq!(
            verify_signature(SECRET, PAYLOAD, &header, 1_700_000_010),
            Ok(())
        );
    }

    #[test]
    fn accepts_when_any_v1_matches_and_ignores_other_schemes() {
        let header = format!(
            "t=1700000000,v0=deadbeef,v1={},v1={SIGNATURE}",
            "00".repeat(32)
        );
        assert_eq!(
            verify_signature(SECRET, PAYLOAD, &header, 1_700_000_000),
            Ok(())
        );
    }

    #[test]
    fn rejects_a_changed_body() {
        let header = format!("t=1700000000,v1={SIGNATURE}");
        let changed = br#"{"id":"evt_1","type":"checkout.session.completed "}"#;
        assert_eq!(
            verify_signature(SECRET, changed, &header, 1_700_000_000),
            Err(SignatureError::Mismatch)
        );
    }

    #[test]
    fn rejects_another_secret() {
        let header = format!("t=1700000000,v1={SIGNATURE}");
        assert_eq!(
            verify_signature("whsec_other", PAYLOAD, &header, 1_700_000_000),
            Err(SignatureError::Mismatch)
        );
    }

    #[test]
    fn rejects_a_replayed_event() {
        let header = format!("t=1700000000,v1={SIGNATURE}");
        assert_eq!(
            verify_signature(
                SECRET,
                PAYLOAD,
                &header,
                1_700_000_000 + WEBHOOK_TOLERANCE_SECS + 1
            ),
            Err(SignatureError::Expired)
        );
    }

    #[test]
    fn rejects_a_header_without_timestamp_or_signature() {
        assert_eq!(
            verify_signature(SECRET, PAYLOAD, &format!("v1={SIGNATURE}"), 1_700_000_000),
            Err(SignatureError::MalformedHeader)
        );
        assert_eq!(
            verify_signature(SECRET, PAYLOAD, "t=1700000000", 1_700_000_000),
            Err(SignatureError::MalformedHeader)
        );
    }

    fn session(
        mode: &str,
        status: &str,
        purpose: Option<&str>,
        user: Option<&str>,
    ) -> CheckoutSession {
        CheckoutSession {
            id: "cs_test_1".to_string(),
            mode: mode.to_string(),
            payment_status: status.to_string(),
            client_reference_id: user.map(str::to_string),
            metadata: purpose.map(|p| HashMap::from([("purpose".to_string(), p.to_string())])),
            amount_total: Some(500),
            currency: Some("jpy".to_string()),
            payment_intent: Some("pi_1".to_string()),
            url: None,
        }
    }

    #[test]
    fn a_paid_ad_free_session_names_its_buyer() {
        let s = session("payment", "paid", Some(PURPOSE_AD_FREE), Some("user-1"));
        assert_eq!(s.paid_ad_free_buyer(), Some("user-1"));
    }

    #[test]
    fn an_unpaid_session_grants_nothing_yet() {
        // コンビニ払いなどは checkout.session.completed の時点では unpaid
        let s = session("payment", "unpaid", Some(PURPOSE_AD_FREE), Some("user-1"));
        assert!(s.is_ad_free_purchase());
        assert_eq!(s.paid_ad_free_buyer(), None);
    }

    #[test]
    fn other_payments_on_the_same_account_are_ignored() {
        assert_eq!(
            session("payment", "paid", Some("other"), Some("user-1")).paid_ad_free_buyer(),
            None
        );
        assert_eq!(
            session("payment", "paid", None, Some("user-1")).paid_ad_free_buyer(),
            None
        );
        assert_eq!(
            session(
                "subscription",
                "paid",
                Some(PURPOSE_AD_FREE),
                Some("user-1")
            )
            .paid_ad_free_buyer(),
            None
        );
        assert_eq!(
            session("payment", "paid", Some(PURPOSE_AD_FREE), None).paid_ad_free_buyer(),
            None
        );
        assert_eq!(
            session("payment", "paid", Some(PURPOSE_AD_FREE), Some("")).paid_ad_free_buyer(),
            None
        );
    }

    #[test]
    fn a_webhook_session_object_parses() {
        let object = serde_json::json!({
            "id": "cs_test_a1",
            "object": "checkout.session",
            "mode": "payment",
            "payment_status": "paid",
            "client_reference_id": "user-1",
            "metadata": { "purpose": PURPOSE_AD_FREE, "user_id": "user-1" },
            "amount_total": 500,
            "currency": "jpy",
            "payment_intent": "pi_1",
            "url": null,
            "customer_details": { "email": "a@example.com" }
        });
        let s: CheckoutSession = serde_json::from_value(object).unwrap();
        assert_eq!(s.paid_ad_free_buyer(), Some("user-1"));
    }

    #[test]
    fn the_checkout_form_ties_the_session_to_the_user() {
        let form = checkout_form(
            "price_1",
            "user-1",
            "a@example.com",
            "https://jlpt.howlrs.net",
        );
        let get = |key: &str| {
            form.iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.as_str())
        };
        assert_eq!(get("mode"), Some("payment"));
        assert_eq!(get("line_items[0][price]"), Some("price_1"));
        assert_eq!(get("client_reference_id"), Some("user-1"));
        assert_eq!(get("metadata[purpose]"), Some(PURPOSE_AD_FREE));
        assert_eq!(
            get("success_url"),
            Some("https://jlpt.howlrs.net/ad-free/success?session_id={CHECKOUT_SESSION_ID}")
        );
        assert_eq!(
            get("cancel_url"),
            Some("https://jlpt.howlrs.net/ad-free?canceled=1")
        );
    }

    #[test]
    fn checkouts_within_ten_minutes_share_one_session() {
        let start = 1_700_000_400; // 10分の区切りちょうど
        let key = checkout_idempotency_key("user-1", start);
        assert_eq!(key, checkout_idempotency_key("user-1", start + 599));
        assert_ne!(key, checkout_idempotency_key("user-1", start + 600));
        assert_ne!(key, checkout_idempotency_key("user-2", start));
        assert!(!key.contains("user-1"));
        assert!(key.len() <= 255);
    }

    #[test]
    fn only_checkout_session_ids_reach_the_stripe_url() {
        assert!(is_checkout_session_id("cs_test_a1B2c3"));
        assert!(!is_checkout_session_id("cs_test/../../charges"));
        assert!(!is_checkout_session_id("pi_123"));
        assert!(!is_checkout_session_id("cs_a?expand=x"));
    }
}

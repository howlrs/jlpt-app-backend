//! 広告非表示の買い切り購入 (Stripe Checkout)。
//!
//! 流れ: 購入画面 → POST /api/billing/checkout が Stripe の決済画面の URL を返す → 決済 →
//! Stripe が /ad-free/success に戻す → POST /api/billing/confirm で記録してトークンを更新。
//! 画面を閉じられても、Stripe からの Webhook (POST /api/billing/webhook) が同じ記録をする。

use axum::{
    body::Bytes,
    extract::{Json, State},
    http::{HeaderMap, StatusCode},
    response::{IntoResponse, Response},
};
use axum_extra::extract::CookieJar;
use log::{error, info, warn};
use serde::Deserialize;
use serde_json::{Value, json};

use crate::{
    api::{user::build_auth_cookie, utils::response_handler},
    common::{
        state::AppState,
        stripe::{CheckoutSession, Event, is_checkout_session_id},
    },
    models::{
        claim::Claims,
        entitlement::{self, Grant},
    },
};

fn ok(data: Value) -> Response {
    response_handler(StatusCode::OK, "success".to_string(), Some(data), None).into_response()
}

fn fail(code: StatusCode, message: &str) -> Response {
    response_handler(code, "error".to_string(), None, Some(message.to_string())).into_response()
}

fn not_accepting() -> Response {
    fail(
        StatusCode::SERVICE_UNAVAILABLE,
        "現在、広告非表示の購入は受け付けていません",
    )
}

/// 購入状況を反映したトークンを Cookie に入れ直して返す。
/// 購入の記録はもう済んでいるので、トークンを作れなくても応答自体は成功にする
/// (次のサインインで反映される)。
fn with_renewed_session(jar: CookieJar, claims: &Claims, ad_free: bool, data: Value) -> Response {
    match claims.renewed(ad_free).to_token() {
        Ok(token) => (jar.add(build_auth_cookie(&token)), ok(data)).into_response(),
        Err(e) => {
            error!("トークンの再発行に失敗: {e}");
            ok(data)
        }
    }
}

/// GET /api/billing/offer — 購入できるかと価格。認証不要。
pub async fn offer(State(state): State<AppState>) -> Response {
    let Some(stripe) = &state.stripe else {
        return ok(json!({ "available": false }));
    };
    match stripe.offer().await {
        Ok(offer) => ok(json!({
            "available": true,
            "amount": offer.amount,
            "currency": offer.currency,
        })),
        Err(e) => {
            error!("価格を取得できない: {e}");
            ok(json!({ "available": false }))
        }
    }
}

/// POST /api/billing/checkout — Stripe の決済画面の URL を返す。
pub async fn checkout(claims: Claims, State(state): State<AppState>) -> Response {
    let Some(stripe) = &state.stripe else {
        return not_accepting();
    };
    match entitlement::is_ad_free(&state.db, &claims.user_id).await {
        Ok(true) => return fail(StatusCode::CONFLICT, "購入済みです"),
        Ok(false) => {}
        Err(e) => {
            error!("購入状況を読めない: {e}");
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "購入状況を確認できませんでした",
            );
        }
    }
    match stripe
        .create_checkout_session(&claims.user_id, &claims.email)
        .await
    {
        Ok(CheckoutSession { url: Some(url), .. }) => ok(json!({ "url": url })),
        Ok(_) => {
            error!("Checkout Session に URL がない");
            fail(StatusCode::BAD_GATEWAY, "決済画面を開けませんでした")
        }
        Err(e) => {
            error!("Checkout Session を作れない: {e}");
            fail(StatusCode::BAD_GATEWAY, "決済画面を開けませんでした")
        }
    }
}

#[derive(Debug, Deserialize)]
pub struct ConfirmRequest {
    pub session_id: String,
}

/// POST /api/billing/confirm — 決済から戻った直後に呼ぶ。Webhook を待たずに記録し、
/// `ad_free: true` のトークンを発行し直す。
pub async fn confirm(
    claims: Claims,
    State(state): State<AppState>,
    jar: CookieJar,
    Json(req): Json<ConfirmRequest>,
) -> Response {
    let Some(stripe) = &state.stripe else {
        return not_accepting();
    };
    if !is_checkout_session_id(&req.session_id) {
        return fail(StatusCode::BAD_REQUEST, "購入の情報が正しくありません");
    }
    let session = match stripe.retrieve_checkout_session(&req.session_id).await {
        Ok(session) => session,
        Err(e) => {
            error!("Checkout Session を取得できない: {e}");
            return fail(StatusCode::BAD_GATEWAY, "購入を確認できませんでした");
        }
    };
    if !session.is_ad_free_purchase()
        || session.client_reference_id.as_deref() != Some(claims.user_id.as_str())
    {
        return fail(
            StatusCode::FORBIDDEN,
            "この購入はログイン中のアカウントのものではありません",
        );
    }
    if session.paid_ad_free_buyer().is_none() {
        // コンビニ払いなど、支払いがまだ済んでいない。済めば Webhook が記録する。
        return ok(json!({ "ad_free": false, "pending": true }));
    }
    match entitlement::grant_ad_free(&state.db, &claims.user_id, &session).await {
        Ok(Grant::Granted) => info!("広告非表示を付与 (confirm): session={}", session.id),
        Ok(Grant::AlreadyGranted) => {}
        Ok(Grant::Revoked) => {
            warn!("取り消し済みの購入の確認 (session={})", session.id);
            return fail(StatusCode::FORBIDDEN, "この購入は取り消されています");
        }
        Err(e) => {
            error!("購入を記録できない (session={}): {e}", session.id);
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "購入を記録できませんでした",
            );
        }
    }
    with_renewed_session(jar, &claims, true, json!({ "ad_free": true }))
}

/// GET /api/billing/status — データベース上の購入状況。トークンの値と違えば発行し直す
/// (別の端末で購入した場合など)。
pub async fn status(claims: Claims, State(state): State<AppState>, jar: CookieJar) -> Response {
    let ad_free = match entitlement::is_ad_free(&state.db, &claims.user_id).await {
        Ok(ad_free) => ad_free,
        Err(e) => {
            error!("購入状況を読めない: {e}");
            return fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "購入状況を確認できませんでした",
            );
        }
    };
    let data = json!({ "ad_free": ad_free });
    if ad_free == claims.ad_free {
        return ok(data);
    }
    with_renewed_session(jar, &claims, ad_free, data)
}

/// POST /api/billing/webhook — Stripe からのイベント。署名を検証してから処理する。
/// 記録に失敗したときは 500 を返し、Stripe に再送させる。
pub async fn webhook(State(state): State<AppState>, headers: HeaderMap, body: Bytes) -> Response {
    let Some(stripe) = &state.stripe else {
        return not_accepting();
    };
    let Some(signature) = headers
        .get("stripe-signature")
        .and_then(|value| value.to_str().ok())
    else {
        return fail(StatusCode::BAD_REQUEST, "署名がありません");
    };
    if let Err(e) = stripe.verify_webhook(&body, signature) {
        warn!("Webhook の署名を検証できない: {e:?}");
        return fail(StatusCode::BAD_REQUEST, "署名が正しくありません");
    }
    let event: Event = match serde_json::from_slice(&body) {
        Ok(event) => event,
        Err(e) => {
            error!("Webhook のイベントを解釈できない: {e}");
            return fail(StatusCode::BAD_REQUEST, "イベントを解釈できません");
        }
    };

    let received = json!({ "received": true });
    if !matches!(
        event.kind.as_str(),
        "checkout.session.completed" | "checkout.session.async_payment_succeeded"
    ) {
        return ok(received);
    }
    let session: CheckoutSession = match serde_json::from_value(event.data.object) {
        Ok(session) => session,
        Err(e) => {
            error!(
                "Webhook の Checkout Session を解釈できない (event={}): {e}",
                event.id
            );
            return fail(StatusCode::BAD_REQUEST, "イベントを解釈できません");
        }
    };
    // 他の商品の決済や、まだ支払いの済んでいない購入は何もしない
    let Some(user_id) = session.paid_ad_free_buyer() else {
        return ok(received);
    };
    match entitlement::grant_ad_free(&state.db, user_id, &session).await {
        Ok(Grant::Granted) => {
            info!(
                "広告非表示を付与 (webhook {}): session={}",
                event.kind, session.id
            );
            ok(received)
        }
        Ok(Grant::AlreadyGranted) => ok(received),
        // 再送されても付与し直さない。200 を返して再送を止める
        Ok(Grant::Revoked) => {
            warn!(
                "取り消し済みの購入のイベント (event={}, session={})",
                event.id, session.id
            );
            ok(received)
        }
        Err(e) => {
            error!(
                "購入を記録できない (event={}, session={}): {e}",
                event.id, session.id
            );
            fail(
                StatusCode::INTERNAL_SERVER_ERROR,
                "購入を記録できませんでした",
            )
        }
    }
}

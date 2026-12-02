use chrono::{DateTime, Utc};
use log::error;
use serde::{Deserialize, Serialize};

use crate::common::{database::Database, stripe::CheckoutSession};

/// ドキュメントIDは user_id (Claims の user_id と同じ値)。
pub const COLLECTION: &str = "entitlements";

/// 利用者が購入した権利。いまは広告非表示 (買い切り) だけ。
/// 返金などで取り消すときは、このドキュメントの `ad_free` を false にする (`checkout_session_id` は残す。
/// 同じ購入での付与し直しを防ぐため)。
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Entitlement {
    pub user_id: String,
    pub ad_free: bool,
    /// 付与のきっかけ。Stripe での購入は "stripe"
    pub source: String,
    pub checkout_session_id: Option<String>,
    pub payment_intent_id: Option<String>,
    /// 最小通貨単位の金額 (JPY なら円)
    pub amount_total: Option<i64>,
    pub currency: Option<String>,
    pub granted_at: DateTime<Utc>,
}

impl Entitlement {
    pub fn from_purchase(user_id: &str, session: &CheckoutSession) -> Self {
        Self {
            user_id: user_id.to_string(),
            ad_free: true,
            source: "stripe".to_string(),
            checkout_session_id: Some(session.id.clone()),
            payment_intent_id: session.payment_intent.clone(),
            amount_total: session.amount_total,
            currency: session.currency.clone(),
            granted_at: Utc::now(),
        }
    }
}

pub async fn is_ad_free(db: &Database, user_id: &str) -> Result<bool, String> {
    Ok(db
        .read::<Entitlement>(COLLECTION, user_id)
        .await?
        .is_some_and(|entitlement| entitlement.ad_free))
}

/// サインイン時など、読めなくても処理を止めたくない場面向け。読めなければ「未購入」として扱う。
pub async fn is_ad_free_or_false(db: &Database, user_id: &str) -> bool {
    is_ad_free(db, user_id).await.unwrap_or_else(|e| {
        error!("購入状況を読めない (user_id={user_id}): {e}");
        false
    })
}

#[derive(Debug, PartialEq, Eq)]
pub enum Grant {
    Granted,
    AlreadyGranted,
    /// この購入は取り消し済み (返金など)。Checkout Session は返金後も `paid` のままなので、
    /// 同じ購入を確認し直しても付与し直さない。
    Revoked,
}

/// 既存の記録に対して、この購入をどう扱うか。
pub fn decide(existing: Option<&Entitlement>, session_id: &str) -> Grant {
    match existing {
        Some(e) if e.ad_free => Grant::AlreadyGranted,
        Some(e) if e.checkout_session_id.as_deref() == Some(session_id) => Grant::Revoked,
        // 記録がない、または取り消し後の新しい購入
        _ => Grant::Granted,
    }
}

/// 購入を記録する。Webhook と購入直後の確認の両方から呼ばれるので、何度呼んでも結果は同じ。
pub async fn grant_ad_free(
    db: &Database,
    user_id: &str,
    session: &CheckoutSession,
) -> Result<Grant, String> {
    let existing = db.read::<Entitlement>(COLLECTION, user_id).await?;
    let grant = decide(existing.as_ref(), &session.id);
    if grant == Grant::Granted {
        // ドキュメントがなければ作り、取り消し後の新しい購入なら上書きする
        db.update(
            COLLECTION,
            user_id,
            Entitlement::from_purchase(user_id, session),
        )
        .await?;
    }
    Ok(grant)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(ad_free: bool, session_id: &str) -> Entitlement {
        Entitlement {
            user_id: "user-1".to_string(),
            ad_free,
            source: "stripe".to_string(),
            checkout_session_id: Some(session_id.to_string()),
            payment_intent_id: None,
            amount_total: Some(480),
            currency: Some("jpy".to_string()),
            granted_at: Utc::now(),
        }
    }

    #[test]
    fn a_first_purchase_is_granted() {
        assert_eq!(decide(None, "cs_1"), Grant::Granted);
    }

    #[test]
    fn confirming_again_changes_nothing() {
        assert_eq!(
            decide(Some(&record(true, "cs_1")), "cs_1"),
            Grant::AlreadyGranted
        );
    }

    #[test]
    fn a_revoked_purchase_is_not_granted_again_from_its_own_session() {
        assert_eq!(decide(Some(&record(false, "cs_1")), "cs_1"), Grant::Revoked);
    }

    #[test]
    fn a_new_purchase_after_revocation_is_granted() {
        assert_eq!(decide(Some(&record(false, "cs_1")), "cs_2"), Grant::Granted);
    }
}

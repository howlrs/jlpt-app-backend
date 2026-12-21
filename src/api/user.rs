use std::sync::{Arc, LazyLock};

use axum::{
    extract::{Json, State},
    http::StatusCode,
    response::IntoResponse,
};
use axum_extra::extract::cookie::{Cookie, CookieJar, SameSite};

use log::error;
use serde::Deserialize;
use serde_json::{self, json};
use uuid::Uuid;

use crate::{
    api::utils::response_handler,
    common::{
        config,
        database::{CreateError, is_document_id},
    },
    models::claim::{Claims, hash_password, verify_password},
};

/// ダミーハッシュ: ユーザー未存在時のタイミング攻撃防止用
static DUMMY_HASH: LazyLock<String> = LazyLock::new(|| {
    hash_password("dummy_password_for_timing_safety").expect("Failed to create dummy hash")
});

// Argon2 はリクエスト1件で数十ミリ秒 CPU を占有する。Tokio のワーカーで回すと、その間ほかの
// リクエストの処理が止まるので、ブロッキング用のスレッドで計算する。
async fn hash_off_thread(password: String) -> Result<String, String> {
    tokio::task::spawn_blocking(move || hash_password(&password))
        .await
        .map_err(|e| format!("hash task failed: {e}"))?
}

async fn verify_off_thread(hash: String, password: String) -> Result<bool, String> {
    tokio::task::spawn_blocking(move || verify_password(&hash, &password))
        .await
        .map_err(|e| format!("verify task failed: {e}"))?
}

/// ユーザーがいないときも同じ時間をかけて、応答時間からメールアドレスの有無を推測させない。
async fn verify_dummy(password: String) {
    let _ = tokio::task::spawn_blocking(move || verify_password(&DUMMY_HASH, &password)).await;
}

/// 統一認証エラーメッセージ
const AUTH_ERROR_MSG: &str = "メールアドレスまたはパスワードが正しくありません";

#[derive(Deserialize)]
pub struct SignupRequest {
    pub email: String,
    pub password: String,
}

#[derive(Deserialize)]
pub struct SigninRequest {
    pub email: String,
    pub password: String,
}

/// メールアドレスの簡易バリデーション
fn is_valid_email(email: &str) -> bool {
    let at_pos = email.find('@');
    let dot_pos = email.rfind('.');
    match (at_pos, dot_pos) {
        (Some(at), Some(dot)) => {
            at > 0 && dot > at + 1 && dot < email.len() - 1 && email.len() <= 254
        }
        _ => false,
    }
}

/// The email is the id of the user's document, so it must also be a valid document id
/// (no `/`, for one).
fn is_acceptable_email(email: &str) -> bool {
    is_valid_email(email) && is_document_id(email)
}

/// The password length rule: 8 to 128 characters (not bytes).
fn is_acceptable_password(password: &str) -> bool {
    (8..=128).contains(&password.chars().count())
}

/// httpOnly Cookie を構築する
fn build_auth_cookie(token: &str) -> Cookie<'static> {
    let is_production = config::auth_cookie_secure();

    let mut cookie = Cookie::build(("access_token", token.to_string()))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/api")
        .max_age(time::Duration::hours(24));

    if is_production {
        cookie = cookie.secure(true);
    }

    cookie.build()
}

pub async fn signup(
    State(db): State<Arc<crate::common::database::Database>>,
    Json(req): Json<SignupRequest>,
) -> impl IntoResponse {
    // メールアドレスバリデーション
    if !is_acceptable_email(&req.email) {
        return response_handler(
            StatusCode::BAD_REQUEST,
            "error".to_string(),
            None,
            Some("有効なメールアドレスを入力してください".to_string()),
        );
    }

    // パスワード強度チェック
    if !is_acceptable_password(&req.password) {
        return response_handler(
            StatusCode::BAD_REQUEST,
            "error".to_string(),
            None,
            Some("パスワードは8〜128文字で入力してください".to_string()),
        );
    }

    let mut user = crate::models::user::User::new();
    user.id = Uuid::now_v7().to_string();
    user.email = req.email.clone();
    user.password = match hash_off_thread(req.password.clone()).await {
        Ok(hashed) => hashed,
        Err(e) => {
            error!("パスワードハッシュ化エラー: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("登録処理に失敗しました".to_string()),
            );
        }
    };
    user.created_at = Some(chrono::Utc::now());

    // ユーザー情報をDBに登録
    let key = user.email.clone();
    match db
        .create::<crate::models::user::User>("users", key.as_str(), user)
        .await
    {
        Ok(_) => response_handler(StatusCode::OK, "success".to_string(), None, None),
        Err(CreateError::AlreadyExists) => response_handler(
            StatusCode::CONFLICT,
            "error".to_string(),
            None,
            Some("このメールアドレスは登録済みです".to_string()),
        ),
        Err(e) => {
            error!("create to database error: {:?}", e);
            response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("登録処理に失敗しました".to_string()),
            )
        }
    }
}

pub async fn signin(
    State(db): State<Arc<crate::common::database::Database>>,
    jar: CookieJar,
    Json(req): Json<SigninRequest>,
) -> impl IntoResponse {
    // メールアドレスバリデーション
    if !is_acceptable_email(&req.email) {
        verify_dummy(req.password.clone()).await;
        return (
            jar,
            response_handler(
                StatusCode::UNAUTHORIZED,
                "error".to_string(),
                None,
                Some(AUTH_ERROR_MSG.to_string()),
            ),
        );
    }

    // emailでユーザーを検索
    let db_user = match db
        .read::<crate::models::user::User>("users", &req.email)
        .await
    {
        Ok(user) => user,
        Err(e) => {
            // 読み取りの失敗は「パスワード違い」ではない: 401 にせず 503 を返す
            error!("ユーザー読み取りエラー: {}", e);
            verify_dummy(req.password.clone()).await;
            return (
                jar,
                response_handler(
                    StatusCode::SERVICE_UNAVAILABLE,
                    "error".to_string(),
                    None,
                    Some("認証処理に失敗しました".to_string()),
                ),
            );
        }
    };

    let db_user = match db_user {
        Some(user) => user,
        None => {
            verify_dummy(req.password.clone()).await;
            return (
                jar,
                response_handler(
                    StatusCode::UNAUTHORIZED,
                    "error".to_string(),
                    None,
                    Some(AUTH_ERROR_MSG.to_string()),
                ),
            );
        }
    };

    // パスワードの検証
    match verify_off_thread(db_user.password.clone(), req.password.clone()).await {
        Ok(true) => {}
        Ok(false) => {
            return (
                jar,
                response_handler(
                    StatusCode::UNAUTHORIZED,
                    "error".to_string(),
                    None,
                    Some(AUTH_ERROR_MSG.to_string()),
                ),
            );
        }
        Err(e) => {
            error!("パスワード検証エラー: {}", e);
            return (
                jar,
                response_handler(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "error".to_string(),
                    None,
                    Some("認証処理に失敗しました".to_string()),
                ),
            );
        }
    }

    // データベースの値でユーザー情報を構築
    let mut user = crate::models::user::User::new();
    user.email = req.email.clone();
    user.merge_with(db_user);

    // Admin権限の判定
    let role = {
        let admin_emails = std::env::var("ADMIN_EMAILS").unwrap_or_default();
        let is_admin = admin_emails
            .split(',')
            .map(|e| e.trim())
            .any(|e| e == user.email);
        if is_admin {
            Some("admin".to_string())
        } else {
            None
        }
    };

    // user_id が空の場合は id をフォールバック（既存データ互換）
    let effective_user_id = if user.user_id.is_empty() {
        user.id.clone()
    } else {
        user.user_id.clone()
    };

    // クレーム発行
    let claims = Claims::new(effective_user_id.clone(), user.email.clone(), role.clone());

    let to_token = match claims.to_token() {
        Ok(token) => token,
        Err(e) => {
            error!("token creation error: {:?}", e);
            return (
                jar,
                response_handler(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "error".to_string(),
                    None,
                    Some("認証処理に失敗しました".to_string()),
                ),
            );
        }
    };

    // httpOnly Cookie を設定
    let cookie = build_auth_cookie(&to_token);
    let jar = jar.add(cookie);

    (
        jar,
        response_handler(
            StatusCode::OK,
            "success".to_string(),
            Some(json!({
                "user_id": effective_user_id,
                "email": user.email,
                "role": role,
            })),
            None,
        ),
    )
}

/// GET /api/auth/me — 認証状態を確認
pub async fn auth_me(claims: Claims) -> impl IntoResponse {
    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({
            "user_id": claims.user_id,
            "email": claims.email,
            "role": claims.role,
        })),
        None,
    )
}

/// POST /api/auth/logout — Cookie クリア
pub async fn auth_logout(jar: CookieJar) -> impl IntoResponse {
    let cookie = Cookie::build(("access_token", ""))
        .http_only(true)
        .same_site(SameSite::Lax)
        .path("/api")
        .max_age(time::Duration::seconds(0))
        .build();
    let jar = jar.add(cookie);
    (
        jar,
        response_handler(StatusCode::OK, "success".to_string(), None, None),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn emails_must_look_like_an_address_and_be_a_document_id() {
        for ok in [
            "a@example.com",
            "a.b+c@sub.example.co.jp",
            "user@example.com",
        ] {
            assert!(is_acceptable_email(ok), "{ok}");
        }
        for bad in [
            "",
            "plain",
            "@example.com",
            "a@example",
            "a@.com",
            "a@example.",
            "a/b@example.com",
            "/@example.com",
            "__a__",
        ] {
            assert!(!is_acceptable_email(bad), "{bad}");
        }
        assert!(!is_acceptable_email(&format!(
            "{}@example.com",
            "a".repeat(250)
        )));
    }

    #[test]
    fn password_length_counts_characters_not_bytes() {
        assert!(!is_acceptable_password("1234567"));
        assert!(is_acceptable_password("12345678"));
        // 8 kana are 24 bytes but 8 characters.
        assert!(is_acceptable_password("あいうえおかきく"));
        // 3 kana are 9 bytes: still too short.
        assert!(!is_acceptable_password("あいう"));
        // 128 kana are 384 bytes: allowed. 129 are not.
        assert!(is_acceptable_password(&"あ".repeat(128)));
        assert!(!is_acceptable_password(&"あ".repeat(129)));
    }
}

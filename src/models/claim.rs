use std::{fmt::Display, sync::LazyLock};

use argon2::{Argon2, PasswordHasher, PasswordVerifier, password_hash::phc};
use axum::{
    Json, RequestPartsExt,
    extract::FromRequestParts,
    http::{StatusCode, request::Parts},
    response::{IntoResponse, Response},
};
use axum_extra::{
    TypedHeader,
    headers::{Authorization, authorization::Bearer},
};
use jsonwebtoken::{DecodingKey, EncodingKey, Header, Validation, decode, encode};

use serde::{Deserialize, Serialize};
use serde_json::json;

// Axum examples/jwt 実装を踏襲
// https://github.com/tokio-rs/axum/blob/main/examples/jwt/src/main.rs

pub static JWT_SECRET: LazyLock<String> =
    LazyLock::new(|| std::env::var("JWT_SECRET").expect("JWT_SECRET must be set"));

static KEYS: LazyLock<Keys> = LazyLock::new(|| Keys::new(JWT_SECRET.as_bytes()));

/// Check JWT_SECRET and build the signing keys now. Without this a missing secret is found
/// only when the first request that needs a token panics. Returns the problem as text.
pub fn init_keys() -> Result<(), String> {
    match std::env::var("JWT_SECRET") {
        Ok(secret) if !secret.is_empty() => {
            LazyLock::force(&KEYS);
            Ok(())
        }
        Ok(_) => Err("JWT_SECRET is empty".to_string()),
        Err(_) => Err("JWT_SECRET is not set".to_string()),
    }
}

pub enum AuthError {
    InvalidToken,
    MissingToken,
    Forbidden,
}

impl IntoResponse for AuthError {
    fn into_response(self) -> Response {
        let (status, message) = match self {
            AuthError::InvalidToken => (StatusCode::UNAUTHORIZED, "Invalid token"),
            AuthError::MissingToken => (StatusCode::BAD_REQUEST, "Missing token"),
            AuthError::Forbidden => (StatusCode::FORBIDDEN, "Forbidden"),
        };

        let body = Json(json!({
            "code": status.as_u16(),
            "error": message.to_string(),
        }));

        (status, body).into_response()
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct Claims {
    pub user_id: String,
    pub email: String,
    pub exp: i64,
    pub role: Option<String>,
}

impl Claims {
    pub fn new(user_id: String, email: String, role: Option<String>) -> Self {
        let after24h = chrono::Utc::now().timestamp() + 60 * 60 * 24;
        Self {
            user_id,
            email,
            exp: after24h,
            role,
        }
    }

    pub fn is_ok(&self) -> bool {
        let now = chrono::Utc::now().timestamp();
        self.exp > now
    }

    pub fn to_token(&self) -> Result<String, String> {
        encode(&Header::default(), self, &KEYS.encoding).map_err(|e| e.to_string())
    }
}

// Claim Display
impl Display for Claims {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let now = chrono::Utc::now();
        let one_week = chrono::Duration::weeks(1);
        let after_oneweek = now + one_week;

        write!(
            f,
            "Claims: user_id: {}, email: {}, exp: {}",
            self.user_id,
            self.email,
            after_oneweek.format("%Y-%m-%d %H:%M")
        )
    }
}

// JWTトークン検証関数
pub fn validate_jwt(token: &str) -> Result<Claims, jsonwebtoken::errors::Error> {
    let token_data = decode::<Claims>(token, &KEYS.decoding, &Validation::default())?;

    Ok(token_data.claims)
}

// Axum Extract — Cookie優先、Authorization ヘッダーフォールバック
impl<S> FromRequestParts<S> for Claims
where
    S: Send + Sync,
{
    type Rejection = AuthError;
    async fn from_request_parts(parts: &mut Parts, _state: &S) -> Result<Self, Self::Rejection> {
        // 1. Cookie から access_token を取得（優先）
        let jar = parts
            .extract::<axum_extra::extract::CookieJar>()
            .await
            .unwrap();
        if let Some(cookie) = jar.get("access_token") {
            return validate_jwt(cookie.value()).map_err(|_| AuthError::InvalidToken);
        }

        // 2. Authorization ヘッダーからBearerトークンを取得（フォールバック）
        let TypedHeader(Authorization(bearer)) = parts
            .extract::<TypedHeader<Authorization<Bearer>>>()
            .await
            .map_err(|_| AuthError::InvalidToken)?;
        validate_jwt(bearer.token()).map_err(|_| AuthError::InvalidToken)
    }
}

// Admin権限を持つClaimsを抽出するExtractor
#[derive(Debug)]
pub struct AdminClaims(pub Claims);

impl<S> FromRequestParts<S> for AdminClaims
where
    S: Send + Sync,
{
    type Rejection = AuthError;
    async fn from_request_parts(parts: &mut Parts, state: &S) -> Result<Self, Self::Rejection> {
        let claims = Claims::from_request_parts(parts, state).await?;
        match &claims.role {
            Some(role) if role == "admin" => Ok(AdminClaims(claims)),
            _ => Err(AuthError::Forbidden),
        }
    }
}

pub struct Keys {
    pub encoding: EncodingKey,
    pub decoding: DecodingKey,
}

impl Keys {
    pub fn new(secret: &[u8]) -> Self {
        Self {
            encoding: EncodingKey::from_secret(secret).expect("JWT_SECRET must not be empty"),
            decoding: DecodingKey::from_secret(secret).expect("JWT_SECRET must not be empty"),
        }
    }
}

/// パスワード文字列のHash化
pub fn hash_password(password: &str) -> Result<String, String> {
    // ソルトは hash_password が呼び出しごとに乱数で生成する
    let argon = Argon2::default();
    argon
        .hash_password(password.as_bytes())
        .map(|hash: phc::PasswordHash| hash.to_string())
        .map_err(|e| format!("パスワードハッシュ化失敗: {}", e))
}

/// パスワード文字列の検証
pub fn verify_password(hashed_password: &str, password: &str) -> Result<bool, String> {
    let parsed_hash = phc::PasswordHash::new(hashed_password)
        .map_err(|e| format!("ハッシュパース失敗: {}", e))?;
    let argon = Argon2::default();
    Ok(argon
        .verify_password(password.as_bytes(), &parsed_hash)
        .is_ok())
}

#[cfg(test)]
// 暗号化された文字列と復元した文字列を出力し比較する
mod tests {

    use super::*;

    #[test]
    fn test_token() {
        let password = "password";
        let hashed_password = hash_password(password).unwrap();
        println!("Hashed password, {} -> {}", password, hashed_password);
        assert!(verify_password(&hashed_password, password).unwrap());
    }

    /// 登録済みユーザーのハッシュ (argon2 0.5 で作成) が、クレート更新後も検証できること
    #[test]
    fn existing_password_hash_still_verifies() {
        let stored = "$argon2id$v=19$m=19456,t=2,p=1$1KYxnbwwayd4mQDaT+sa7Q$1OinIe5eXnvzJ4CAMfxojI8Sbqvqm6399dIzi6vCXDA";
        assert!(verify_password(stored, "password").unwrap());
        assert!(!verify_password(stored, "Password").unwrap());
    }

    /// 発行済みのトークン (jsonwebtoken 9 で作成) が、クレート更新後も有効なこと
    #[test]
    fn existing_token_still_decodes() {
        let issued = "eyJ0eXAiOiJKV1QiLCJhbGciOiJIUzI1NiJ9.eyJ1c2VyX2lkIjoidS0xIiwiZW1haWwiOiJ1c2VyQGV4YW1wbGUuY29tIiwiZXhwIjo0MTAyNDQ0ODAwLCJyb2xlIjoiYWRtaW4ifQ.OjpqKkLAJUMYJ95Vt7CRSSzo7Q30mzaIV9rUrWH1V44";
        let decode_with = |secret: &[u8]| {
            decode::<Claims>(issued, &Keys::new(secret).decoding, &Validation::default())
        };

        let claims = decode_with(b"compat-test-secret").unwrap().claims;
        assert_eq!(claims.user_id, "u-1");
        assert_eq!(claims.email, "user@example.com");
        assert_eq!(claims.role.as_deref(), Some("admin"));

        assert!(decode_with(b"another-secret").is_err());
    }
}

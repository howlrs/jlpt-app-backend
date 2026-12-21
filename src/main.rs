use std::sync::Arc;
use std::time::Duration;

use axum::{
    Router,
    http::Method,
    routing::{get, post},
};
use log::{error, info};
use tower_governor::{
    GovernorLayer, governor::GovernorConfigBuilder, key_extractor::SmartIpKeyExtractor,
};
use tower_http::compression::CompressionLayer;
use tower_http::cors::CorsLayer;
use tower_http::set_header::SetResponseHeaderLayer;

mod api;
mod common;
mod models;

#[tokio::main]
async fn main() {
    match dotenv::from_filename(".env.local") {
        Ok(_) => info!("Found .env.local"),
        Err(_) => info!("Not found .env.local"),
    };
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();

    // 依存クレートが ring と aws-lc-rs の両方を有効にすると、rustls は既定の暗号実装を選べず
    // 最初の TLS 接続で panic する。接続する前に明示しておく。
    rustls::crypto::aws_lc_rs::default_provider()
        .install_default()
        .expect("rustls の暗号実装は起動時に一度だけ設定する");

    // JWT_SECRET がないリビジョンは、最初のログインで panic する前に、ここで起動に失敗させる
    if let Err(e) = models::claim::init_keys() {
        error!("{}", e);
        std::process::exit(1);
    }
    match std::env::var("SCHEDULER_SECRET") {
        Ok(secret) if secret.len() < 16 => {
            error!("SCHEDULER_SECRETが16文字未満のため、X-Scheduler-Secretによる認証は無効です");
        }
        _ => {}
    }

    // CORS の許可 origin と Cookie の Secure は、同じ解決済みの FRONTEND_URL から決める
    let origin = vec![
        common::config::frontend_url()
            .parse()
            .expect("frontend_url() は有効なヘッダ値を返す"),
    ];

    let db = Arc::new(common::database::Database::new().await);
    let questions = match common::question_store::QuestionStore::embedded() {
        Ok(store) => Arc::new(store),
        Err(e) => {
            error!("問題スナップショットの読み込みに失敗: {}", e);
            std::process::exit(1);
        }
    };
    info!("問題スナップショット: {}問", questions.len());
    let state = common::state::AppState::new(db, questions);

    // レート制限設定: 認証エンドポイント用 (5回/秒バースト, 2秒に1回持続)
    let auth_governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .key_extractor(SmartIpKeyExtractor)
            .per_second(2)
            .burst_size(5)
            .finish()
            .expect("Failed to build auth rate limiter config"),
    );

    // レート制限設定: evaluate用 (10回/秒バースト)
    let evaluate_governor_conf = Arc::new(
        GovernorConfigBuilder::default()
            .key_extractor(SmartIpKeyExtractor)
            .per_second(1)
            .burst_size(10)
            .finish()
            .expect("Failed to build evaluate rate limiter config"),
    );

    // 制限の状態は放っておくと IP ごとに増え続けるので、定期的に古いものを捨てる
    for limiter in [
        auth_governor_conf.limiter().clone(),
        evaluate_governor_conf.limiter().clone(),
    ] {
        spawn_every_minute(move || {
            limiter.retain_recent();
            limiter.shrink_to_fit();
        });
    }

    // 認証エンドポイント（レート制限付き）
    let auth_routes = Router::new()
        .route("/api/signup", post(api::user::signup))
        .route("/api/signin", post(api::user::signin))
        .layer(GovernorLayer::new(auth_governor_conf));

    // evaluateエンドポイント（レート制限付き）
    let evaluate_routes = Router::new()
        .route("/api/evaluate/{vote}", get(api::evaluate::vote))
        .layer(GovernorLayer::new(evaluate_governor_conf));

    let endpoint = Router::new()
        .route("/api/public/health", get(api::initial::public_health))
        .route("/api/private/health", get(api::initial::private_health))
        .route("/api/meta", get(api::meta::get))
        .route(
            "/api/level/{level_id}/questions",
            get(api::question::get_by_level),
        )
        .route(
            "/api/level/{level_id}/categories/{category_id}/questions",
            get(api::question::get),
        )
        .route("/api/questions/{id}", get(api::question::get_by_id))
        .route("/api/auth/me", get(api::user::auth_me))
        .route("/api/auth/logout", post(api::user::auth_logout))
        .route("/api/answers", post(api::answers::record_answer))
        .route("/api/users/me/history", get(api::answers::history))
        .route("/api/users/me/stats", get(api::answers::stats))
        .route("/api/users/me/mistakes", get(api::answers::mistakes))
        .route("/api/admin/votes/summary", get(api::admin::votes_summary))
        .route("/api/admin/questions/bad", get(api::admin::bad_questions))
        .route("/api/admin/stats", get(api::admin::stats))
        .route("/api/admin/coverage-stats", get(api::admin::coverage_stats))
        .route(
            "/api/admin/questions/bulk-delete",
            post(api::admin::bulk_delete),
        )
        .route(
            "/api/admin/questions/{id}",
            get(api::admin::question_detail).delete(api::admin::delete_question),
        )
        .route(
            "/api/admin/monitor-quality",
            post(api::monitor::monitor_quality),
        )
        .route(
            "/api/questions/{id}/report",
            post(api::report::report_question),
        )
        .route("/api/admin/reports", get(api::report::list_reports))
        .route("/api/admin/duplicates", get(api::admin::duplicates))
        .merge(auth_routes)
        .merge(evaluate_routes)
        // セキュリティヘッダー
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::X_FRAME_OPTIONS,
            axum::http::HeaderValue::from_static("DENY"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::X_CONTENT_TYPE_OPTIONS,
            axum::http::HeaderValue::from_static("nosniff"),
        ))
        .layer(SetResponseHeaderLayer::overriding(
            axum::http::header::STRICT_TRANSPORT_SECURITY,
            axum::http::HeaderValue::from_static("max-age=31536000; includeSubDomains"),
        ))
        .layer(
            CorsLayer::new()
                .allow_methods([
                    Method::GET,
                    Method::POST,
                    Method::PUT,
                    Method::DELETE,
                    Method::OPTIONS,
                ])
                .allow_origin(origin)
                .allow_headers([
                    "Content-Type".parse().unwrap(),
                    "Authorization".parse().unwrap(),
                ])
                .allow_credentials(true),
        )
        // gzip / br: Accept-Encoding があるときだけ圧縮する
        .layer(CompressionLayer::new())
        .with_state(state);

    let port = std::env::var("PORT").unwrap_or("8080".to_string());
    info!("サーバー起動: 0.0.0.0:{}", port);

    let listener = match tokio::net::TcpListener::bind(format!("0.0.0.0:{}", port)).await {
        Ok(l) => l,
        Err(e) => {
            error!("ポート{}のバインドに失敗: {}", port, e);
            std::process::exit(1);
        }
    };

    if let Err(e) = axum::serve::serve(listener, endpoint).await {
        error!("サーバーエラー: {}", e);
        std::process::exit(1);
    }
}

/// Run `cleanup` every minute, for as long as the server runs.
fn spawn_every_minute(cleanup: impl Fn() + Send + 'static) {
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(Duration::from_secs(60));
        loop {
            tick.tick().await;
            cleanup();
        }
    });
}

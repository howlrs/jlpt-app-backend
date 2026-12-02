use axum::{extract::State, http::StatusCode, response::IntoResponse};
use serde_json::json;

use crate::{api::utils::response_handler, common::state::AppState};

/// # get
///
/// ## 概要
/// 出題中のレベル・カテゴリ一覧と、カテゴリごとの問題数 (`reten`) を返す。
/// 出題スナップショットから組み立てるため、データベースは読まない。
///
/// ## HTTP情報
/// - **メソッド**: GET
/// - **パス**: /api/meta
/// - **認証**: 不要
///
/// ## パラメータ
///
/// ## レスポンス
/// ### 成功時
/// - **ステータスコード**: 200 OK
/// - **形式**: JSON
/// - **内容**:
///   ```json
///   {
///     "status": "success",
///     "message": "success",
///     "data": [{
///         "id": 1, // カテゴリID
///        "level_id": u32, // レベルID
///         "name": "category_name"
///     }...]
///   }
///   ```
///
/// ### エラー時
/// - **ステータスコード**: 404 Not Found
/// - **内容**: リソースが存在しない場合のエラーメッセージ
///
/// ## 例
/// GET /api/levels/1/categories
///
/// ## 関連エンドポイント
/// - `create`: カテゴリ作成エンドポイント
pub async fn get(State(state): State<AppState>) -> impl IntoResponse {
    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!(state.questions.meta())),
        None,
    )
}

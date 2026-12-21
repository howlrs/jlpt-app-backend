use std::collections::HashMap;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use log::{error, info};
use rand::seq::SliceRandom;
use serde::Deserialize;
use serde_json::json;

use crate::{api::utils::response_handler, common::state::AppState, models::question::Question};

#[derive(Deserialize)]
pub struct PathParams {
    level_id: u32,
    category_id: u32,
}

#[derive(Deserialize)]
pub struct LevelPathParams {
    level_id: u32,
}

#[derive(Deserialize)]
pub struct QueryParams {
    limit: Option<u32>,
}

/// The number of questions a list returns when `limit` is not given.
const DEFAULT_LIMIT: u32 = 10;
/// The most questions a list returns, whatever `limit` asks for.
const MAX_LIMIT: u32 = 50;

/// The `limit` a list request gets: the default when it names none, at most `MAX_LIMIT`.
fn resolve_limit(requested: Option<u32>) -> Option<u32> {
    Some(requested.unwrap_or(DEFAULT_LIMIT).min(MAX_LIMIT))
}

/// # get
///
/// ## 概要
/// レベル内カテゴリ内の問題を取得
///
/// ## HTTP情報
/// - **メソッド**: GET
/// - **パス**: /api/level/{level_id: u32}/categories/{category_id: u32}/questions
/// - **認証**: 不要
///
/// ## パラメータ
/// - `level_id`: レベルID (u32) - レベルを指定するID
/// - `category_id`: カテゴリID (u32) - カテゴリを指定するID
///
/// ## クエリ
/// - `limit`: 取得する問題数 (u32) - 省略時は 10、上限は 50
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
///     "data": [Quesion{}...]
///   }
///   ```
///
/// ### エラー時
/// - **ステータスコード**: 404 Not Found
/// - **内容**: リソースが存在しない場合のエラーメッセージ
///
/// ## 例
/// GET /api/level/1/categories/2/questions?limit=10
///
/// ## 関連エンドポイント
/// - `get_answer`: 回答取得エンドポイント
/// - `get_hint`: ヒント取得エンドポイント
pub async fn get(
    Path(path_params): Path<PathParams>,
    Query(query_params): Query<QueryParams>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let questions = state
        .questions
        .in_category(path_params.level_id, path_params.category_id);
    if questions.is_empty() {
        return response_handler(
            StatusCode::NOT_FOUND,
            "Not Found".to_string(),
            None,
            Some(format!(
                "no questions, level_id: {}, category_id: {}",
                path_params.level_id, path_params.category_id
            )),
        );
    }

    let questions = random_sample(questions, resolve_limit(query_params.limit));
    info!(
        "level_id: {}, category_id: {} -> result count: {}",
        path_params.level_id,
        path_params.category_id,
        questions.len()
    );

    response_handler(
        StatusCode::OK,
        "ok".to_string(),
        Some(json!(
            questions.iter().map(|q| q.public()).collect::<Vec<_>>()
        )),
        None,
    )
}

/// GET /api/level/{level_id}/questions
pub async fn get_by_level(
    Path(path_params): Path<LevelPathParams>,
    Query(query_params): Query<QueryParams>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let questions = state.questions.in_level(path_params.level_id);
    if questions.is_empty() {
        return response_handler(
            StatusCode::NOT_FOUND,
            "Not Found".to_string(),
            None,
            Some(format!("no questions, level_id: {}", path_params.level_id)),
        );
    }

    let questions = balanced_sample(questions, resolve_limit(query_params.limit));
    info!(
        "level_id: {} -> random result count: {}",
        path_params.level_id,
        questions.len()
    );

    response_handler(
        StatusCode::OK,
        "ok".to_string(),
        Some(json!(
            questions.iter().map(|q| q.public()).collect::<Vec<_>>()
        )),
        None,
    )
}

/// GET /api/questions/{id}
pub async fn get_by_id(Path(id): Path<String>, State(state): State<AppState>) -> impl IntoResponse {
    match state.find_question(&id).await {
        Ok(Some(q)) => response_handler(
            StatusCode::OK,
            "ok".to_string(),
            Some(json!(q.public())),
            None,
        ),
        Ok(None) => response_handler(
            StatusCode::NOT_FOUND,
            "Not Found".to_string(),
            None,
            Some("question not found".to_string()),
        ),
        Err(e) => {
            error!("Failed to fetch question {}: {}", id, e);
            response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("問題の取得に失敗しました".to_string()),
            )
        }
    }
}

/// Shuffle, then keep `limit` questions when a limit is given.
fn random_sample(mut questions: Vec<&Question>, limit: Option<u32>) -> Vec<&Question> {
    questions.shuffle(&mut rand::rng());
    if let Some(limit) = limit {
        questions.truncate(limit as usize);
    }
    questions
}

/// Random questions spread across categories: one from each category in random
/// order, round after round. A level-wide quiz then covers many categories even
/// when a few categories hold most of the level's questions.
fn balanced_sample(questions: Vec<&Question>, limit: Option<u32>) -> Vec<&Question> {
    let mut rng = rand::rng();
    let total = questions.len();
    let limit = limit.map_or(total, |limit| (limit as usize).min(total));

    let mut by_category: HashMap<Option<&str>, Vec<&Question>> = HashMap::new();
    for question in questions {
        by_category
            .entry(question.category_id.as_deref())
            .or_default()
            .push(question);
    }
    let mut groups: Vec<Vec<&Question>> = by_category.into_values().collect();
    for group in groups.iter_mut() {
        group.shuffle(&mut rng);
    }
    groups.shuffle(&mut rng);

    let mut picked = Vec::with_capacity(limit);
    let mut round = 0;
    while picked.len() < limit {
        for group in &groups {
            if picked.len() == limit {
                break;
            }
            if let Some(question) = group.get(round) {
                picked.push(*question);
            }
        }
        round += 1;
    }
    picked
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn questions(count: usize) -> Vec<Question> {
        (0..count)
            .map(|i| Question {
                id: format!("q{i}"),
                ..Default::default()
            })
            .collect()
    }

    fn in_category(category_id: &str, count: usize) -> Vec<Question> {
        (0..count)
            .map(|i| Question {
                id: format!("c{category_id}-{i}"),
                category_id: Some(category_id.to_string()),
                ..Default::default()
            })
            .collect()
    }

    #[test]
    fn list_limit_has_a_default_and_a_maximum() {
        assert_eq!(resolve_limit(None), Some(DEFAULT_LIMIT));
        assert_eq!(resolve_limit(Some(7)), Some(7));
        assert_eq!(resolve_limit(Some(MAX_LIMIT)), Some(MAX_LIMIT));
        assert_eq!(resolve_limit(Some(100_000)), Some(MAX_LIMIT));
        assert_eq!(resolve_limit(Some(u32::MAX)), Some(MAX_LIMIT));
    }

    #[test]
    fn balanced_sample_is_not_crowded_out_by_a_large_category() {
        let mut all = in_category("11", 200);
        for category in 2..=9 {
            all.extend(in_category(&category.to_string(), 2));
        }

        let sample = balanced_sample(all.iter().collect(), Some(10));

        let categories: HashSet<&str> = sample
            .iter()
            .filter_map(|q| q.category_id.as_deref())
            .collect();
        let ids: HashSet<&str> = sample.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(sample.len(), 10);
        assert_eq!(ids.len(), 10);
        assert_eq!(categories.len(), 9);
        // One per category in the first round, then one more from any category.
        let from_large = sample
            .iter()
            .filter(|q| q.category_id.as_deref() == Some("11"))
            .count();
        assert!((1..=2).contains(&from_large), "from_large = {from_large}");
    }

    #[test]
    fn balanced_sample_returns_everything_without_a_limit_or_when_short() {
        let mut all = in_category("2", 3);
        all.extend(in_category("3", 1));

        assert_eq!(balanced_sample(all.iter().collect(), None).len(), 4);
        assert_eq!(balanced_sample(all.iter().collect(), Some(10)).len(), 4);
        assert!(balanced_sample(Vec::new(), Some(10)).is_empty());
    }

    #[test]
    fn random_sample_respects_the_limit_and_never_repeats() {
        let all = questions(30);

        let sample = random_sample(all.iter().collect(), Some(10));

        let mut ids: Vec<&str> = sample.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(ids.len(), 10);
        ids.sort_unstable();
        ids.dedup();
        assert_eq!(ids.len(), 10);
    }

    #[test]
    fn random_sample_returns_everything_without_a_limit_or_when_short() {
        let all = questions(4);

        assert_eq!(random_sample(all.iter().collect(), None).len(), 4);
        assert_eq!(random_sample(all.iter().collect(), Some(10)).len(), 4);
    }
}

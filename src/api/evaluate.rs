use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use log::{error, info};
use serde::Deserialize;
use serde_json::json;

use crate::{
    api::utils::response_handler,
    common::state::AppState,
    models::{evaluate::Vote, question::Question},
};

#[derive(Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoteType {
    Good,
    Bad,
}

impl std::fmt::Display for VoteType {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            VoteType::Good => write!(f, "good"),
            VoteType::Bad => write!(f, "bad"),
        }
    }
}

#[derive(Deserialize)]
pub struct PathParams {
    vote: VoteType,
}

#[derive(Deserialize)]
pub struct QueryParams {
    parent_id: Option<String>,
    child_id: Option<String>,
}

pub async fn vote(
    Path(path_params): Path<PathParams>,
    Query(query_params): Query<QueryParams>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let parent_id = query_params.parent_id.as_deref().unwrap_or_default();
    let child_id = query_params.child_id.as_deref().unwrap_or_default();

    // parent_id, child_id の長さ制限
    if parent_id.len() > 128 || child_id.len() > 128 {
        return response_handler(
            StatusCode::BAD_REQUEST,
            "error".to_string(),
            None,
            Some("IDが長すぎます".to_string()),
        );
    }

    // 配信中の問題に加え、履歴から開ける配信外の問題 (Firestore にだけある) にも投票できる
    match state.find_question(parent_id).await {
        Ok(Some(question)) if is_votable(&question, child_id) => {}
        Ok(_) => {
            return response_handler(
                StatusCode::BAD_REQUEST,
                "error".to_string(),
                None,
                Some("存在しない問題への投票です".to_string()),
            );
        }
        Err(e) => {
            error!("vote: question lookup failed for {}: {}", parent_id, e);
            return response_handler(
                StatusCode::SERVICE_UNAVAILABLE,
                "error".to_string(),
                None,
                Some("投票の保存に失敗しました".to_string()),
            );
        }
    }

    let vote_str = path_params.vote.to_string();

    info!(
        "vote: {}, parent_id: {}, child_id: {}",
        vote_str, parent_id, child_id
    );

    let vote = Vote::new(
        vote_str.clone(),
        Some("questions".to_string()),
        parent_id.to_string(),
        child_id.to_string(),
    );

    match state
        .db
        .client
        .fluent()
        .insert()
        .into("votes")
        .document_id(vote.id())
        .object(&vote)
        .execute::<Vote>()
        .await
    {
        Ok(_) => response_handler(
            StatusCode::OK,
            "success".to_string(),
            Some(json!({
                "vote": &vote_str,
                "parent_id": parent_id,
                "child_id": child_id,
            })),
            None,
        ),
        Err(e) => {
            error!("vote insert failed: {}", e);
            response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("投票の保存に失敗しました".to_string()),
            )
        }
    }
}

/// A vote names a question and one of its sub-questions: `child_id` is that sub-question's id.
fn is_votable(question: &Question, child_id: &str) -> bool {
    match child_id.parse::<u32>() {
        Ok(child) => question.sub_questions.iter().any(|sq| sq.id == child),
        Err(_) => false,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::question::SubQuestion;

    fn question() -> Question {
        Question {
            id: "q1".to_string(),
            level_id: 5,
            sub_questions: vec![
                SubQuestion {
                    id: 1,
                    ..Default::default()
                },
                SubQuestion {
                    id: 2,
                    ..Default::default()
                },
            ],
            ..Default::default()
        }
    }

    #[test]
    fn votes_need_one_of_the_question_s_sub_questions() {
        let question = question();
        assert!(is_votable(&question, "1"));
        assert!(is_votable(&question, "2"));
        for child in ["3", "", "x", "-1"] {
            assert!(!is_votable(&question, child), "{child:?}");
        }
    }
}

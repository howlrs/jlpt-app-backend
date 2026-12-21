use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    extract::{Json, Query, State},
    http::StatusCode,
    response::IntoResponse,
};
use firestore::{FirestoreQueryDirection, path};
use log::error;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio_stream::StreamExt;

use crate::{
    api::utils::response_handler, common::state::AppState, models::claim::Claims,
    models::question::Question,
};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserAnswer {
    pub id: String,
    pub user_id: String,
    pub question_id: String,
    pub sub_question_id: u32,
    pub level_id: u32,
    pub category_name: String,
    pub selected_answer: String,
    pub correct_answer: String,
    pub is_correct: bool,
    pub answered_at: i64,
}

const MAX_USER_ANSWERS: u32 = 200;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CategoryStatsEntry {
    pub total: u32,
    pub correct: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LevelStatsEntry {
    pub total: u32,
    pub correct: u32,
    pub categories: std::collections::HashMap<String, CategoryStatsEntry>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UserStatsDoc {
    pub user_id: String,
    pub total_answers: u32,
    pub total_correct: u32,
    pub levels: std::collections::HashMap<String, LevelStatsEntry>,
}

#[derive(Debug, Deserialize)]
pub struct RecordAnswerRequest {
    pub question_id: String,
    pub sub_question_id: u32,
    pub selected_answer: String,
}

#[derive(Debug, Deserialize)]
pub struct HistoryQuery {
    pub limit: Option<u32>,
}

/// What `grade` decided about an answer.
#[derive(Debug, PartialEq, Eq)]
pub struct Graded {
    pub correct_answer: String,
    pub is_correct: bool,
}

/// Why `grade` rejected an answer.
#[derive(Debug, PartialEq, Eq)]
pub enum GradeError {
    SubQuestionNotFound,
    /// `selected` is not one of the sub-question's option keys.
    InvalidChoice,
}

/// Grade `selected` against a sub-question of `question`. Only an option key counts as
/// an answer: anything else is refused instead of being stored as a wrong answer.
pub fn grade(
    question: &Question,
    sub_question_id: u32,
    selected: &str,
) -> Result<Graded, GradeError> {
    let sub_question = question
        .sub_questions
        .iter()
        .find(|sq| sq.id == sub_question_id)
        .ok_or(GradeError::SubQuestionNotFound)?;
    if !sub_question.select_answer.iter().any(|c| c.key == selected) {
        return Err(GradeError::InvalidChoice);
    }
    Ok(Graded {
        correct_answer: sub_question.answer.clone(),
        is_correct: selected == sub_question.answer,
    })
}

/// A stats document with no answers yet.
fn empty_stats(user_id: &str) -> UserStatsDoc {
    UserStatsDoc {
        user_id: user_id.to_string(),
        total_answers: 0,
        total_correct: 0,
        levels: HashMap::new(),
    }
}

/// Count one answer in the totals, its level and its category.
fn apply_answer(stats: &mut UserStatsDoc, level_key: &str, category_name: &str, is_correct: bool) {
    let correct = u32::from(is_correct);
    stats.total_answers += 1;
    stats.total_correct += correct;
    let level = stats
        .levels
        .entry(level_key.to_string())
        .or_insert_with(|| LevelStatsEntry {
            total: 0,
            correct: 0,
            categories: HashMap::new(),
        });
    level.total += 1;
    level.correct += correct;
    let category =
        level
            .categories
            .entry(category_name.to_string())
            .or_insert(CategoryStatsEntry {
                total: 0,
                correct: 0,
            });
    category.total += 1;
    category.correct += correct;
}

/// POST /api/answers
pub async fn record_answer(
    claims: Claims,
    State(state): State<AppState>,
    Json(body): Json<RecordAnswerRequest>,
) -> impl IntoResponse {
    let db = state.db.clone();
    let question: Question = match state.find_question(&body.question_id).await {
        Ok(Some(q)) => q,
        Ok(None) => {
            return response_handler(
                StatusCode::NOT_FOUND,
                "error".to_string(),
                None,
                Some("question not found".to_string()),
            );
        }
        Err(e) => {
            error!("Failed to fetch question: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("回答の記録に失敗しました".to_string()),
            );
        }
    };

    let Graded {
        correct_answer,
        is_correct,
    } = match grade(&question, body.sub_question_id, &body.selected_answer) {
        Ok(graded) => graded,
        Err(GradeError::SubQuestionNotFound) => {
            return response_handler(
                StatusCode::NOT_FOUND,
                "error".to_string(),
                None,
                Some("sub_question not found".to_string()),
            );
        }
        Err(GradeError::InvalidChoice) => {
            return response_handler(
                StatusCode::BAD_REQUEST,
                "error".to_string(),
                None,
                Some("選択肢にない回答です".to_string()),
            );
        }
    };
    let level_key = format!("N{}", question.level_id);

    // 1) user_stats を更新する。読み取りに失敗したときは書かない: 空の文書で上書きすると
    //    学習者の累計が消える。存在しない (Ok(None)) ときだけ新規に作る。
    //    update は文書がなければ作る (upsert) ので create への切り替えは要らない。
    let stats_id = claims.user_id.clone();
    let current = match db.read::<UserStatsDoc>("user_stats", &stats_id).await {
        Ok(Some(stats)) => Some(stats),
        Ok(None) => Some(empty_stats(&claims.user_id)),
        Err(e) => {
            error!("user_stats read failed, stats not updated: {}", e);
            None
        }
    };
    if let Some(mut user_stats) = current {
        apply_answer(
            &mut user_stats,
            &level_key,
            &question.category_name,
            is_correct,
        );
        if let Err(e) = db
            .update::<UserStatsDoc>("user_stats", &stats_id, user_stats)
            .await
        {
            error!("Failed to save user_stats: {}", e);
        }
    }

    // 2) Save to user_answers only if incorrect (upsert: 同じ問題の重複を防止)
    //    統計の読み取りに失敗しても、復習用の誤答記録は残す。
    if !is_correct {
        // 決定的ID: user_id + question_id + sub_question_id で一意に特定
        let doc_id = format!(
            "{}_{}_{}",
            claims.user_id, body.question_id, body.sub_question_id
        );

        let user_answer = UserAnswer {
            id: doc_id.clone(),
            user_id: claims.user_id.clone(),
            question_id: body.question_id.clone(),
            sub_question_id: body.sub_question_id,
            level_id: question.level_id,
            category_name: question.category_name.clone(),
            selected_answer: body.selected_answer.clone(),
            correct_answer,
            is_correct: false,
            answered_at: chrono::Utc::now().timestamp(),
        };

        // upsert: 既存なら上書き、なければ作成
        if let Err(e) = db
            .update::<UserAnswer>("user_answers", &doc_id, user_answer.clone())
            .await
        {
            if let Err(e2) = db
                .create::<UserAnswer>("user_answers", &doc_id, user_answer)
                .await
            {
                error!("Failed to save user_answer: {} / {}", e, e2);
            }
        }

        // 3) Prune old answers if over limit
        if let Ok(mut stream) = db
            .client
            .fluent()
            .select()
            .from("user_answers")
            .filter(|q| {
                q.field(path!(UserAnswer::user_id))
                    .eq(claims.user_id.clone())
            })
            .order_by([(
                path!(UserAnswer::answered_at),
                FirestoreQueryDirection::Descending,
            )])
            .obj::<UserAnswer>()
            .stream_query_with_errors()
            .await
        {
            let mut all_answers = Vec::new();
            while let Some(item) = stream.next().await {
                if let Ok(a) = item {
                    all_answers.push(a);
                }
            }
            if all_answers.len() as u32 > MAX_USER_ANSWERS {
                let old = all_answers[MAX_USER_ANSWERS as usize..]
                    .iter()
                    .map(|a| a.id.as_str());
                db.delete_many("user_answers", old).await;
            }
        }
    }

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({ "is_correct": is_correct })),
        None,
    )
}

/// What history() does with the answers of one question.
#[derive(Debug, PartialEq, Eq)]
pub enum HistoryLookup {
    /// The question exists: list it.
    Keep,
    /// The question is gone: its answers are orphans and are deleted.
    Orphan,
    /// Not known: leave it out of the list and keep the answers.
    Skip,
}

/// Decide from a lookup of the question. `lookup_complete` is false when any read of the
/// batch failed or the batch itself failed: a question that is not found then may only
/// be unreadable, and an answer record is never deleted on that evidence.
pub fn classify_history_lookup(found: bool, lookup_complete: bool) -> HistoryLookup {
    match (found, lookup_complete) {
        (true, _) => HistoryLookup::Keep,
        (false, true) => HistoryLookup::Orphan,
        (false, false) => HistoryLookup::Skip,
    }
}

/// The question ids of these answers, each once, in their order.
fn distinct_question_ids(answers: &[UserAnswer]) -> Vec<&str> {
    let mut seen = HashSet::new();
    answers
        .iter()
        .map(|a| a.question_id.as_str())
        .filter(|id| seen.insert(*id))
        .collect()
}

#[derive(Debug, Default)]
struct HistoryPlan<'a> {
    /// The newest answer of each listed question, newest first, at most `limit`.
    shown: Vec<&'a UserAnswer>,
    /// Every answer record of the questions that are gone.
    orphan_answer_ids: Vec<&'a str>,
}

/// Split `answers` (newest first) into what to list and what to purge. Repeats of a
/// question are dropped before `limit` applies, so each slot holds a different question.
fn plan_history<'a>(
    answers: &'a [UserAnswer],
    question_exists: impl Fn(&str) -> bool,
    lookup_complete: bool,
    limit: usize,
) -> HistoryPlan<'a> {
    let mut plan = HistoryPlan::default();
    let mut listed: HashSet<&str> = HashSet::new();
    for answer in answers {
        let question_id = answer.question_id.as_str();
        match classify_history_lookup(question_exists(question_id), lookup_complete) {
            HistoryLookup::Keep => {
                if plan.shown.len() < limit && listed.insert(question_id) {
                    plan.shown.push(answer);
                }
            }
            HistoryLookup::Orphan => {
                plan.orphan_answer_ids.push(answer.id.as_str());
            }
            HistoryLookup::Skip => {}
        }
    }
    plan
}

/// GET /api/users/me/history?limit=50
pub async fn history(
    claims: Claims,
    Query(query): Query<HistoryQuery>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    let db = state.db.clone();
    let limit = query.limit.unwrap_or(50).min(MAX_USER_ANSWERS);
    if limit == 0 {
        return response_handler(StatusCode::OK, "success".to_string(), Some(json!([])), None);
    }
    // 同じ問題の誤答が複数 sub に並ぶので、重複を除いても limit 件に届くよう多めに読む
    let fetch = limit.saturating_mul(3).min(MAX_USER_ANSWERS);

    match db
        .client
        .fluent()
        .select()
        .from("user_answers")
        .filter(|q| {
            q.field(path!(UserAnswer::user_id))
                .eq(claims.user_id.clone())
        })
        .order_by([(
            path!(UserAnswer::answered_at),
            FirestoreQueryDirection::Descending,
        )])
        .limit(fetch)
        .obj::<UserAnswer>()
        .stream_query_with_errors()
        .await
    {
        Ok(mut stream) => {
            let mut answers = Vec::new();
            while let Some(item) = stream.next().await {
                match item {
                    Ok(answer) => answers.push(answer),
                    Err(e) => {
                        error!("Error reading user_answer: {:?}", e);
                    }
                }
            }

            // 問題がまだ存在するか、まとめて 1 回で確認する。
            // 見つからなかった ID を「削除済み」とみなしてよいのは、読み取りが全部成功したときだけ。
            let ids = distinct_question_ids(&answers);
            let (existing, lookup_complete): (HashSet<String>, bool) =
                match state.find_questions(&ids).await {
                    Ok(lookup) => (lookup.found.into_keys().collect(), lookup.failed == 0),
                    Err(e) => {
                        error!("history: question lookup failed: {}", e);
                        (state.served_questions(&ids).into_keys().collect(), false)
                    }
                };
            let plan = plan_history(
                &answers,
                |id| existing.contains(id),
                lookup_complete,
                limit as usize,
            );

            let results: Vec<serde_json::Value> = plan
                .shown
                .iter()
                .map(|a| {
                    let created_at = chrono::DateTime::from_timestamp(a.answered_at, 0)
                        .map(|dt| dt.to_rfc3339())
                        .unwrap_or_default();
                    json!({
                        "id": a.id,
                        "question_id": a.question_id,
                        "level_name": format!("N{}", a.level_id),
                        "level_slug": format!("n{}", a.level_id),
                        "category_name": a.category_name,
                        "created_at": created_at,
                    })
                })
                .collect();

            // 孤立レコードをバックグラウンドで削除
            if !plan.orphan_answer_ids.is_empty() {
                let db_clone = db.clone();
                let orphans: Vec<String> = plan
                    .orphan_answer_ids
                    .iter()
                    .map(|id| id.to_string())
                    .collect();
                tokio::spawn(async move {
                    let report = db_clone.delete_many("user_answers", &orphans).await;
                    log::info!(
                        "孤立user_answers {}件を削除 (失敗 {}件)",
                        report.deleted.len(),
                        report.failed.len()
                    );
                });
            }

            response_handler(
                StatusCode::OK,
                "success".to_string(),
                Some(json!(results)),
                None,
            )
        }
        Err(e) => {
            error!("Failed to query history: {:?}", e);
            response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("履歴の取得に失敗しました".to_string()),
            )
        }
    }
}

/// GET /api/users/me/stats
pub async fn stats(
    claims: Claims,
    State(db): State<Arc<crate::common::database::Database>>,
) -> impl IntoResponse {
    let user_stats: UserStatsDoc =
        match db.read::<UserStatsDoc>("user_stats", &claims.user_id).await {
            Ok(Some(s)) => s,
            Ok(None) => {
                return response_handler(
                    StatusCode::OK,
                    "success".to_string(),
                    Some(json!({
                        "total_answers": 0,
                        "total_correct": 0,
                        "overall_accuracy": 0.0,
                        "levels": [],
                    })),
                    None,
                );
            }
            Err(e) => {
                error!("Failed to read user_stats: {}", e);
                return response_handler(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    "error".to_string(),
                    None,
                    Some("統計の取得に失敗しました".to_string()),
                );
            }
        };

    let overall_accuracy = if user_stats.total_answers > 0 {
        user_stats.total_correct as f64 / user_stats.total_answers as f64 * 100.0
    } else {
        0.0
    };

    let mut levels_json: Vec<serde_json::Value> = user_stats
        .levels
        .iter()
        .map(|(level_name, level)| {
            let level_accuracy = if level.total > 0 {
                level.correct as f64 / level.total as f64 * 100.0
            } else {
                0.0
            };
            let categories: Vec<serde_json::Value> = level
                .categories
                .iter()
                .map(|(cat_name, cat)| {
                    let cat_accuracy = if cat.total > 0 {
                        cat.correct as f64 / cat.total as f64 * 100.0
                    } else {
                        0.0
                    };
                    json!({
                        "category_name": cat_name,
                        "total": cat.total,
                        "correct": cat.correct,
                        "accuracy": cat_accuracy,
                    })
                })
                .collect();
            json!({
                "level_name": level_name,
                "total": level.total,
                "correct": level.correct,
                "accuracy": level_accuracy,
                "categories": categories,
            })
        })
        .collect();

    // Sort by level name (N1, N2, ...)
    levels_json.sort_by(|a, b| {
        a["level_name"]
            .as_str()
            .unwrap_or("")
            .cmp(&b["level_name"].as_str().unwrap_or(""))
    });

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({
            "total_answers": user_stats.total_answers,
            "total_correct": user_stats.total_correct,
            "overall_accuracy": overall_accuracy,
            "levels": levels_json,
        })),
        None,
    )
}

/// GET /api/users/me/mistakes?limit=20
pub async fn mistakes(
    claims: Claims,
    Query(query): Query<HistoryQuery>,
    State(db): State<Arc<crate::common::database::Database>>,
) -> impl IntoResponse {
    let limit = query.limit.unwrap_or(20).min(MAX_USER_ANSWERS);

    match db
        .client
        .fluent()
        .select()
        .from("user_answers")
        .filter(|q| {
            q.for_all([
                q.field(path!(UserAnswer::user_id))
                    .eq(claims.user_id.clone()),
                q.field(path!(UserAnswer::is_correct)).eq(false),
            ])
        })
        .order_by([(
            path!(UserAnswer::answered_at),
            FirestoreQueryDirection::Descending,
        )])
        .limit(limit)
        .obj::<UserAnswer>()
        .stream_query_with_errors()
        .await
    {
        Ok(mut stream) => {
            let mut results = Vec::new();
            while let Some(item) = stream.next().await {
                match item {
                    Ok(answer) => results.push(answer),
                    Err(e) => {
                        error!("Error reading mistake: {:?}", e);
                    }
                }
            }
            response_handler(
                StatusCode::OK,
                "success".to_string(),
                Some(json!(results)),
                None,
            )
        }
        Err(e) => {
            error!("Failed to query mistakes: {:?}", e);
            response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("間違えた問題の取得に失敗しました".to_string()),
            )
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::question::{SelectAnswer, SubQuestion};

    fn question() -> Question {
        let option = |key: &str| SelectAnswer {
            key: key.to_string(),
            value: format!("v{key}"),
        };
        Question {
            id: "q".to_string(),
            sub_questions: vec![SubQuestion {
                id: 3,
                select_answer: vec![option("1"), option("2"), option("3"), option("4")],
                answer: "2".to_string(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn grade_marks_the_answer_key_correct_and_other_keys_wrong() {
        let q = question();
        assert_eq!(
            grade(&q, 3, "2"),
            Ok(Graded {
                correct_answer: "2".to_string(),
                is_correct: true
            })
        );
        assert_eq!(
            grade(&q, 3, "4"),
            Ok(Graded {
                correct_answer: "2".to_string(),
                is_correct: false
            })
        );
    }

    #[test]
    fn grade_refuses_a_choice_that_is_not_an_option_key() {
        let q = question();
        for selected in ["", "5", "two", "2 "] {
            assert_eq!(
                grade(&q, 3, selected),
                Err(GradeError::InvalidChoice),
                "{selected:?}"
            );
        }
        assert_eq!(grade(&q, 9, "2"), Err(GradeError::SubQuestionNotFound));
    }

    #[test]
    fn apply_answer_counts_totals_level_and_category() {
        let mut stats = empty_stats("u");
        apply_answer(&mut stats, "N3", "文法", true);
        apply_answer(&mut stats, "N3", "文法", false);
        apply_answer(&mut stats, "N3", "語彙", false);

        assert_eq!((stats.total_answers, stats.total_correct), (3, 1));
        let level = &stats.levels["N3"];
        assert_eq!((level.total, level.correct), (3, 1));
        let grammar = &level.categories["文法"];
        assert_eq!((grammar.total, grammar.correct), (2, 1));
        assert_eq!(level.categories["語彙"].total, 1);
    }

    #[test]
    fn a_failed_lookup_is_never_an_orphan() {
        assert_eq!(classify_history_lookup(true, true), HistoryLookup::Keep);
        assert_eq!(classify_history_lookup(true, false), HistoryLookup::Keep);
        assert_eq!(classify_history_lookup(false, true), HistoryLookup::Orphan);
        assert_eq!(classify_history_lookup(false, false), HistoryLookup::Skip);
    }

    fn answer(id: &str, question_id: &str) -> UserAnswer {
        UserAnswer {
            id: id.to_string(),
            user_id: "u".to_string(),
            question_id: question_id.to_string(),
            sub_question_id: 1,
            level_id: 3,
            category_name: "c".to_string(),
            selected_answer: "1".to_string(),
            correct_answer: "2".to_string(),
            is_correct: false,
            answered_at: 0,
        }
    }

    #[test]
    fn history_never_deletes_answers_when_the_lookup_was_incomplete() {
        let answers = vec![answer("a1", "gone"), answer("a2", "kept")];

        let plan = plan_history(&answers, |id| id == "kept", false, 50);

        assert!(plan.orphan_answer_ids.is_empty());
        assert_eq!(plan.shown.len(), 1);
        assert_eq!(plan.shown[0].id, "a2");
    }

    #[test]
    fn history_deletes_every_answer_of_a_question_that_is_confirmed_gone() {
        let answers = vec![
            answer("a1", "gone"),
            answer("a2", "kept"),
            answer("a3", "gone"),
        ];

        let plan = plan_history(&answers, |id| id == "kept", true, 50);

        assert_eq!(plan.orphan_answer_ids, vec!["a1", "a3"]);
        assert_eq!(plan.shown.len(), 1);
    }

    #[test]
    fn history_drops_repeats_before_the_limit_applies() {
        // The newest answers are three sub-questions of one question.
        let answers = vec![
            answer("a1", "q1"),
            answer("a2", "q1"),
            answer("a3", "q1"),
            answer("a4", "q2"),
            answer("a5", "q3"),
        ];

        let plan = plan_history(&answers, |_| true, true, 2);

        let shown: Vec<&str> = plan.shown.iter().map(|a| a.id.as_str()).collect();
        assert_eq!(shown, vec!["a1", "a4"]);
    }

    #[test]
    fn distinct_question_ids_keep_their_order() {
        let answers = vec![answer("a1", "q2"), answer("a2", "q1"), answer("a3", "q2")];
        assert_eq!(distinct_question_ids(&answers), vec!["q2", "q1"]);
    }
}

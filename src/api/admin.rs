use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use axum::{
    Json,
    extract::{Path, State},
    http::StatusCode,
    response::IntoResponse,
};
use log::{error, info};
use serde::Deserialize;
use serde_json::json;

use futures_util::{StreamExt, stream};

use crate::common::dedup::{KeySkipReason, SubLike, dedup_key};

use crate::{
    api::utils::response_handler,
    common::{
        database::{Database, unique_ids},
        question_store::QuestionStore,
        state::AppState,
    },
    models::{claim::AdminClaims, evaluate::Vote, question::Question},
};

#[derive(Deserialize)]
pub struct QuestionPath {
    id: String,
}

/// GET /api/admin/votes/summary
/// 投票の集計サマリーを返す
pub async fn votes_summary(
    _admin: AdminClaims,
    State(db): State<Arc<crate::common::database::Database>>,
) -> impl IntoResponse {
    // 全投票を取得
    let votes = match db
        .client
        .fluent()
        .list()
        .from("votes")
        .obj::<Vote>()
        .stream_all()
        .await
    {
        Ok(stream) => stream.collect::<Vec<Vote>>().await,
        Err(e) => {
            error!("Failed to fetch votes: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("投票の取得に失敗しました".to_string()),
            );
        }
    };

    let total_votes = votes.len();

    // parent_id ごとに good/bad を集計
    let mut aggregation: HashMap<String, (i64, i64)> = HashMap::new();
    for v in &votes {
        let entry = aggregation.entry(v.parent_id.clone()).or_insert((0, 0));
        if v.vote == "good" {
            entry.0 += 1;
        } else if v.vote == "bad" {
            entry.1 += 1;
        }
    }

    let total_questions_voted = aggregation.len();
    let good_count: i64 = aggregation.values().map(|(g, _)| g).sum();
    let bad_count: i64 = aggregation.values().map(|(_, b)| b).sum();
    let bad_questions_count = aggregation.values().filter(|(g, b)| b >= g).count();

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({
            "total_votes": total_votes,
            "total_questions_voted": total_questions_voted,
            "good_count": good_count,
            "bad_count": bad_count,
            "bad_questions_count": bad_questions_count,
        })),
        None,
    )
}

/// GET /api/admin/questions/bad
/// bad >= good の問題一覧を返す
pub async fn bad_questions(
    _admin: AdminClaims,
    State(state): State<AppState>,
) -> impl IntoResponse {
    // 全投票を取得
    let votes = match state
        .db
        .client
        .fluent()
        .list()
        .from("votes")
        .obj::<Vote>()
        .stream_all()
        .await
    {
        Ok(stream) => stream.collect::<Vec<Vote>>().await,
        Err(e) => {
            error!("Failed to fetch votes: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("投票の取得に失敗しました".to_string()),
            );
        }
    };

    // parent_id ごとに good/bad を集計
    let mut aggregation: HashMap<String, (i64, i64)> = HashMap::new();
    for v in &votes {
        let entry = aggregation.entry(v.parent_id.clone()).or_insert((0, 0));
        if v.vote == "good" {
            entry.0 += 1;
        } else if v.vote == "bad" {
            entry.1 += 1;
        }
    }

    // bad >= good の問題を抽出
    let mut bad_entries: Vec<(String, i64, i64)> = aggregation
        .into_iter()
        .filter(|(_, (g, b))| b >= g)
        .map(|(id, (g, b))| (id, g, b))
        .collect();

    // bad_count 降順でソート
    bad_entries.sort_by(|a, b| b.2.cmp(&a.2));

    // 問題の本文をまとめて取得
    let ids: Vec<&str> = bad_entries.iter().map(|(id, _, _)| id.as_str()).collect();
    let questions = match state.find_questions(&ids).await {
        Ok(lookup) => lookup.found,
        Err(e) => {
            error!("Failed to fetch questions: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("問題の取得に失敗しました".to_string()),
            );
        }
    };

    let mut results = Vec::new();
    for (parent_id, good, bad) in &bad_entries {
        let question = match questions.get(parent_id) {
            Some(q) => json!(q),
            None => json!({ "id": parent_id, "error": "question not found" }),
        };

        let total = good + bad;
        let bad_rate = if total > 0 {
            *bad as f64 / total as f64
        } else {
            0.0
        };

        results.push(json!({
            "question": question,
            "served": state.questions.by_id(parent_id).is_some(),
            "good_count": good,
            "bad_count": bad,
            "bad_rate": bad_rate,
        }));
    }

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!(results)),
        None,
    )
}

/// GET /api/admin/questions/{id}
/// 問題の詳細と投票情報を返す
pub async fn question_detail(
    _admin: AdminClaims,
    Path(path): Path<QuestionPath>,
    State(db): State<Arc<crate::common::database::Database>>,
) -> impl IntoResponse {
    // 問題を取得
    let question = match db.read::<Question>("questions", &path.id).await {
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
                Some("問題の取得に失敗しました".to_string()),
            );
        }
    };

    // この問題への投票を取得
    let votes = match db
        .client
        .fluent()
        .list()
        .from("votes")
        .obj::<Vote>()
        .stream_all()
        .await
    {
        Ok(stream) => stream.collect::<Vec<Vote>>().await,
        Err(e) => {
            error!("Failed to fetch votes: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("投票の取得に失敗しました".to_string()),
            );
        }
    };

    let good = votes
        .iter()
        .filter(|v| v.parent_id == path.id && v.vote == "good")
        .count();
    let bad = votes
        .iter()
        .filter(|v| v.parent_id == path.id && v.vote == "bad")
        .count();

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({
            "question": question,
            "votes": {
                "good": good,
                "bad": bad,
            }
        })),
        None,
    )
}

/// 出題中の問題は Firestore から消しても出題され続ける (出題は組み込みスナップショットから)。
/// 削除を受け付けず、除外の手順を案内する。
const SERVED_QUESTION_MESSAGE: &str = "出題中の問題は削除できません。出題から外すには jlpt-app-scripts の curation で review patch (exclude: true) を作り、publish_snapshot.sh でスナップショットを作り直してデプロイしてください";

/// The ids that are in the served set.
fn served_ids<'a>(questions: &QuestionStore, ids: &'a [String]) -> Vec<&'a str> {
    ids.iter()
        .map(String::as_str)
        .filter(|id| questions.by_id(id).is_some())
        .collect()
}

/// The ids of the `user_answers` documents for this question, and how many reads failed.
async fn user_answer_ids(db: &Database, question_id: &str) -> (Vec<String>, usize) {
    let mut ids = Vec::new();
    let mut read_errors = 0;
    let qid = question_id.to_string();
    match db
        .client
        .fluent()
        .select()
        .from("user_answers")
        .filter(|q| {
            q.field(firestore::path!(super::answers::UserAnswer::question_id))
                .eq(qid.clone())
        })
        .obj::<super::answers::UserAnswer>()
        .stream_query_with_errors()
        .await
    {
        Ok(mut stream) => {
            while let Some(item) = stream.next().await {
                match item {
                    Ok(answer) => ids.push(answer.id),
                    Err(e) => {
                        error!(
                            "user_answers read failed for question {}: {}",
                            question_id, e
                        );
                        read_errors += 1;
                    }
                }
            }
        }
        Err(e) => {
            error!(
                "user_answers query failed for question {}: {}",
                question_id, e
            );
            read_errors += 1;
        }
    }
    (ids, read_errors)
}

/// How a cascade went.
#[derive(Debug, Default, PartialEq, Eq)]
struct CascadeReport {
    cleaned: usize,
    failed: usize,
}

/// 削除した問題への user_answers を消す。リクエストの中で行い、失敗は記録して数える。
/// 呼ぶのは、問題の削除が成功した ID だけ。
async fn cascade_user_answers(db: &Database, question_ids: &[String]) -> CascadeReport {
    let lookups: Vec<(Vec<String>, usize)> = stream::iter(question_ids.iter().cloned())
        .map(|qid| async move { user_answer_ids(db, &qid).await })
        .buffer_unordered(8)
        .collect()
        .await;
    let mut report = CascadeReport::default();
    let mut answer_ids = Vec::new();
    for (ids, read_errors) in lookups {
        answer_ids.extend(ids);
        report.failed += read_errors;
    }
    let deleted = db.delete_many("user_answers", &answer_ids).await;
    report.cleaned = deleted.deleted.len();
    report.failed += deleted.failed.len();
    if report.cleaned > 0 || report.failed > 0 {
        info!(
            "問題削除に伴い user_answers {}件を連鎖削除 (失敗 {}件)",
            report.cleaned, report.failed
        );
    }
    report
}

/// DELETE /api/admin/questions/{id}
/// 問題を削除する（関連するuser_answersも連鎖削除）。出題中の問題は 409 で断る。
pub async fn delete_question(
    _admin: AdminClaims,
    Path(path): Path<QuestionPath>,
    State(state): State<AppState>,
) -> impl IntoResponse {
    if state.questions.by_id(&path.id).is_some() {
        return response_handler(
            StatusCode::CONFLICT,
            "error".to_string(),
            None,
            Some(SERVED_QUESTION_MESSAGE.to_string()),
        );
    }

    match state.db.delete("questions", &path.id).await {
        Ok(_) => {
            let cascade = cascade_user_answers(&state.db, std::slice::from_ref(&path.id)).await;
            response_handler(
                StatusCode::OK,
                "success".to_string(),
                Some(json!({
                    "deleted": path.id,
                    "user_answers_cleaned": cascade.cleaned,
                    "user_answers_failed": cascade.failed,
                })),
                None,
            )
        }
        Err(e) => {
            error!("Failed to delete question: {}", e);
            response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("問題の削除に失敗しました".to_string()),
            )
        }
    }
}

/// GET /api/admin/stats
/// 出題中の問題のレベル・カテゴリごとの統計と、レベルごとの投票数を返す
pub async fn stats(_admin: AdminClaims, State(state): State<AppState>) -> impl IntoResponse {
    // 全投票を取得
    let votes: Vec<Vote> = match state
        .db
        .client
        .fluent()
        .list()
        .from("votes")
        .obj::<Vote>()
        .stream_all()
        .await
    {
        Ok(stream) => stream.collect::<Vec<Vote>>().await,
        Err(e) => {
            error!("Failed to fetch votes: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("投票の取得に失敗しました".to_string()),
            );
        }
    };

    // 投票された問題のレベル (いまは出題していない問題への投票も数える)
    let voted: Vec<&str> = votes
        .iter()
        .map(|v| v.parent_id.as_str())
        .collect::<HashSet<_>>()
        .into_iter()
        .collect();
    let voted_questions = match state.find_questions(&voted).await {
        Ok(lookup) => lookup.found,
        Err(e) => {
            error!("Failed to fetch voted questions: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("問題の取得に失敗しました".to_string()),
            );
        }
    };

    // レベルごとの投票集計
    let mut level_votes: HashMap<u32, (i64, i64)> = HashMap::new();
    for v in &votes {
        if let Some(q) = voted_questions.get(&v.parent_id) {
            let entry = level_votes.entry(q.level_id).or_insert((0, 0));
            if v.vote == "good" {
                entry.0 += 1;
            } else if v.vote == "bad" {
                entry.1 += 1;
            }
        }
    }

    // レベル・カテゴリごとに集計
    // key: level_id -> (level_name, HashMap<category_name, (questions, sub_questions)>)
    let mut level_map: HashMap<u32, (String, HashMap<String, (usize, usize)>)> = HashMap::new();
    for q in state.questions.iter() {
        let entry = level_map
            .entry(q.level_id)
            .or_insert_with(|| (q.level_name.clone(), HashMap::new()));
        let cat = entry.1.entry(q.category_name.clone()).or_insert((0, 0));
        cat.0 += 1;
        cat.1 += q.sub_questions.len();
    }

    // レスポンス構築
    let mut levels: Vec<serde_json::Value> = level_map
        .into_iter()
        .map(|(level_id, (level_name, categories))| {
            let total_questions: usize = categories.values().map(|(q, _)| q).sum();
            let total_sub_questions: usize = categories.values().map(|(_, s)| s).sum();
            let (good_votes, bad_votes) = level_votes.get(&level_id).copied().unwrap_or((0, 0));

            let mut cats: Vec<serde_json::Value> = categories
                .into_iter()
                .map(|(name, (questions, sub_questions))| {
                    json!({
                        "name": name,
                        "questions": questions,
                        "sub_questions": sub_questions,
                    })
                })
                .collect();
            cats.sort_by(|a, b| {
                a["name"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["name"].as_str().unwrap_or(""))
            });

            json!({
                "level_id": level_id,
                "level_name": level_name,
                "total_questions": total_questions,
                "total_sub_questions": total_sub_questions,
                "good_votes": good_votes,
                "bad_votes": bad_votes,
                "categories": cats,
            })
        })
        .collect();

    levels.sort_by(|a, b| {
        a["level_id"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&b["level_id"].as_u64().unwrap_or(0))
    });

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({ "levels": levels })),
        None,
    )
}

/// GET /api/admin/coverage-stats
/// 出題中の問題のカテゴリ別カバレッジ統計を返す
pub async fn coverage_stats(
    _admin: AdminClaims,
    State(state): State<AppState>,
) -> impl IntoResponse {
    // レベル・カテゴリごとに集計
    // key: (level_id) -> (level_name, HashMap<(category_id, category_name), (question_count, sub_question_count)>)
    let mut level_map: HashMap<u32, (String, HashMap<(String, String), (usize, usize)>)> =
        HashMap::new();
    for q in state.questions.iter() {
        let entry = level_map
            .entry(q.level_id)
            .or_insert_with(|| (q.level_name.clone(), HashMap::new()));
        let cat_id = q.category_id.clone().unwrap_or_default();
        let cat = entry
            .1
            .entry((cat_id, q.category_name.clone()))
            .or_insert((0, 0));
        cat.0 += 1;
        cat.1 += q.sub_questions.len();
    }

    // ターゲット決定関数
    fn determine_target(category_name: &str) -> usize {
        if category_name.contains("文法") {
            300
        } else if category_name.contains("読解") || category_name.contains("内容理解") {
            200
        } else if category_name.contains("聴解")
            || category_name.contains("課題理解")
            || category_name.contains("ポイント")
            || category_name.contains("概要")
        {
            150
        } else {
            100
        }
    }

    // レスポンス構築
    let mut levels: Vec<serde_json::Value> = level_map
        .into_iter()
        .map(|(level_id, (level_name, categories))| {
            let total_questions: usize = categories.values().map(|(q, _)| q).sum();

            let mut cats: Vec<serde_json::Value> = categories
                .into_iter()
                .map(
                    |((cat_id, cat_name), (question_count, sub_question_count))| {
                        let target = determine_target(&cat_name);
                        let coverage_pct = if target > 0 {
                            (sub_question_count as f64 / target as f64) * 100.0
                        } else {
                            0.0
                        };
                        json!({
                            "category_id": cat_id,
                            "category_name": cat_name,
                            "question_count": question_count,
                            "sub_question_count": sub_question_count,
                            "target": target,
                            "coverage_pct": (coverage_pct * 10.0).round() / 10.0,
                        })
                    },
                )
                .collect();
            cats.sort_by(|a, b| {
                a["category_id"]
                    .as_str()
                    .unwrap_or("")
                    .cmp(b["category_id"].as_str().unwrap_or(""))
            });

            json!({
                "level_id": level_id,
                "level_name": level_name,
                "total_questions": total_questions,
                "categories": cats,
            })
        })
        .collect();

    levels.sort_by(|a, b| {
        a["level_id"]
            .as_u64()
            .unwrap_or(0)
            .cmp(&b["level_id"].as_u64().unwrap_or(0))
    });

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({ "levels": levels })),
        None,
    )
}

#[derive(Deserialize)]
pub struct BulkDeleteRequest {
    ids: Vec<String>,
}

/// One bulk delete takes at most this many distinct ids.
const MAX_BULK_DELETE: usize = 500;

/// The distinct ids of a bulk request, or an error when there are too many.
fn bulk_delete_ids(ids: &[String]) -> Result<Vec<String>, String> {
    let ids = unique_ids(ids);
    if ids.len() > MAX_BULK_DELETE {
        return Err(format!(
            "一度に削除できるのは{}件までです ({}件指定されました)",
            MAX_BULK_DELETE,
            ids.len()
        ));
    }
    Ok(ids)
}

/// POST /api/admin/questions/bulk-delete
/// 問題を一括削除する（関連するuser_answersも連鎖削除）。
/// 出題中の問題が 1 件でも含まれていれば、何も削除せず 409 で断る。
pub async fn bulk_delete(
    _admin: AdminClaims,
    State(state): State<AppState>,
    Json(body): Json<BulkDeleteRequest>,
) -> impl IntoResponse {
    let ids = match bulk_delete_ids(&body.ids) {
        Ok(ids) => ids,
        Err(message) => {
            return response_handler(
                StatusCode::BAD_REQUEST,
                "error".to_string(),
                None,
                Some(message),
            );
        }
    };

    let served = served_ids(&state.questions, &ids);
    if !served.is_empty() {
        let shown: Vec<&str> = served.iter().take(5).copied().collect();
        return response_handler(
            StatusCode::CONFLICT,
            "error".to_string(),
            None,
            Some(format!(
                "{} (出題中 {}件: {})",
                SERVED_QUESTION_MESSAGE,
                served.len(),
                shown.join(", ")
            )),
        );
    }

    let report = state.db.delete_many("questions", &ids).await;
    // 削除できた問題の分だけ連鎖削除する。失敗した ID の学習履歴は残す。
    let cascade = cascade_user_answers(&state.db, &report.deleted).await;

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({
            "deleted": report.deleted.len(),
            "failed": report.failed.len(),
            "user_answers_cleaned": cascade.cleaned,
            "user_answers_failed": cascade.failed,
        })),
        None,
    )
}

/// GET /api/admin/duplicates
/// 全問題の重複グループ数・削除可能sub数・skipカウントを返す
pub async fn duplicates(
    _admin: AdminClaims,
    State(db): State<Arc<crate::common::database::Database>>,
) -> impl IntoResponse {
    let questions: Vec<Question> = match db.read_all::<Question>("questions", None).await {
        Ok(qs) => qs,
        Err(e) => {
            error!("Failed to fetch questions: {}", e);
            return response_handler(
                StatusCode::INTERNAL_SERVER_ERROR,
                "error".to_string(),
                None,
                Some("問題の取得に失敗しました".to_string()),
            );
        }
    };

    let total_parents = questions.len();
    let total_sub_questions: usize = questions.iter().map(|q| q.sub_questions.len()).sum();

    // dedup キーごとの出現数を数える
    let mut key_counts: HashMap<String, usize> = HashMap::new();
    let mut skipped_numeric_placeholder: usize = 0;
    let mut skipped_answer_not_in_options: usize = 0;

    for q in &questions {
        for sub in &q.sub_questions {
            let sub_like = SubLike {
                options: sub
                    .select_answer
                    .iter()
                    .map(|sa| (sa.key.clone(), sa.value.clone()))
                    .collect(),
                answer: sub.answer.clone(),
            };

            match dedup_key(q.level_id, &sub_like) {
                Ok(key) => {
                    *key_counts.entry(key).or_insert(0) += 1;
                }
                Err(KeySkipReason::NumericPlaceholder) => {
                    skipped_numeric_placeholder += 1;
                }
                Err(KeySkipReason::AnswerNotInOptions) => {
                    skipped_answer_not_in_options += 1;
                }
            }
        }
    }

    // 重複グループ (count >= 2) を集計
    let mut dup_keys: Vec<(String, usize)> = key_counts
        .into_iter()
        .filter(|(_, count)| *count >= 2)
        .collect();

    // count 降順にソート
    dup_keys.sort_by(|a, b| b.1.cmp(&a.1));

    let dedup_groups = dup_keys.len();
    let removable_subs: usize = dup_keys.iter().map(|(_, count)| count - 1).sum();

    // top 10 グループ
    let top_groups: Vec<serde_json::Value> = dup_keys
        .iter()
        .take(10)
        .map(|(key, count)| {
            json!({
                "key": key,
                "count": count,
            })
        })
        .collect();

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(json!({
            "total_parents": total_parents,
            "total_sub_questions": total_sub_questions,
            "dedup_groups": dedup_groups,
            "removable_subs": removable_subs,
            "skipped_numeric_placeholder": skipped_numeric_placeholder,
            "skipped_answer_not_in_options": skipped_answer_not_in_options,
            "top_groups": top_groups,
        })),
        None,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::question::Question;

    fn store() -> QuestionStore {
        QuestionStore::new(vec![Question {
            id: "served".to_string(),
            ..Default::default()
        }])
    }

    #[test]
    fn served_ids_are_found_among_the_requested_ids() {
        let ids = vec!["old".to_string(), "served".to_string()];
        assert_eq!(served_ids(&store(), &ids), vec!["served"]);
        assert!(served_ids(&store(), &["old".to_string()]).is_empty());
    }

    #[test]
    fn bulk_ids_are_deduplicated_and_capped() {
        let ids: Vec<String> = ["a", "b", "a"].iter().map(|s| s.to_string()).collect();
        assert_eq!(bulk_delete_ids(&ids).unwrap(), vec!["a", "b"]);

        let many: Vec<String> = (0..=MAX_BULK_DELETE).map(|i| format!("q{i}")).collect();
        assert!(bulk_delete_ids(&many).is_err());
        // Repeats do not count towards the cap.
        let repeated: Vec<String> = (0..MAX_BULK_DELETE * 2)
            .map(|i| format!("q{}", i % 3))
            .collect();
        assert_eq!(bulk_delete_ids(&repeated).unwrap().len(), 3);
    }
}

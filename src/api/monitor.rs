use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use axum::http::HeaderMap;
use axum::{extract::State, http::StatusCode, response::IntoResponse};
use log::{info, warn};
use serde::Deserialize;
use serde_json::json;
use tokio_stream::StreamExt;

use crate::{
    api::utils::response_handler,
    common::dedup::{KeySkipReason, SubLike, dedup_key, normalize_text},
    common::similarity::{DEFAULT_SIMILARITY_THRESHOLD, normalized_similarity},
    models::question::Question,
};

#[derive(Deserialize, Default)]
pub struct MonitorQuery {
    pub execute: Option<bool>,
    pub level: Option<String>,
    pub threshold: Option<f64>,
}

/// SCHEDULER_SECRET はこの長さ未満なら使わない (空や短い値で通れてしまわないように)
const MIN_SCHEDULER_SECRET_LEN: usize = 16;

/// The configured scheduler secret, when it is long enough to be one.
fn scheduler_secret() -> Option<String> {
    std::env::var("SCHEDULER_SECRET")
        .ok()
        .filter(|secret| secret.len() >= MIN_SCHEDULER_SECRET_LEN)
}

/// Compare without stopping at the first differing byte. The length is not secret.
fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |diff, (x, y)| diff | (x ^ y)) == 0
}

/// Whether `provided` is the scheduler secret `expected`. A missing or too short
/// `expected` matches nothing, an empty `provided` included.
fn secret_matches(expected: Option<&str>, provided: &str) -> bool {
    match expected {
        Some(secret) if secret.len() >= MIN_SCHEDULER_SECRET_LEN => {
            constant_time_eq(secret.as_bytes(), provided.as_bytes())
        }
        _ => false,
    }
}

/// 認証チェック: AdminClaims JWT または X-Scheduler-Secret ヘッダ
fn is_authorized(headers: &HeaderMap) -> bool {
    // 1. X-Scheduler-Secret ヘッダによる認証
    if let Some(header_val) = headers.get("x-scheduler-secret") {
        if let Ok(val) = header_val.to_str() {
            if secret_matches(scheduler_secret().as_deref(), val) {
                return true;
            }
        }
    }

    // 2. JWT Bearer トークンによる認証（AdminClaims相当）
    if let Some(auth_header) = headers.get("authorization") {
        if let Ok(val) = auth_header.to_str() {
            if let Some(token) = val.strip_prefix("Bearer ") {
                if let Ok(claims) = crate::models::claim::validate_jwt(token) {
                    if claims.role.as_deref() == Some("admin") {
                        return true;
                    }
                }
            }
        }
    }

    false
}

/// POST /api/admin/monitor-quality
/// DB内問題の重複検出・品質レポート・削除
///
/// 認証: Admin JWT または X-Scheduler-Secret ヘッダ
pub async fn monitor_quality(
    headers: HeaderMap,
    axum::extract::Query(query): axum::extract::Query<MonitorQuery>,
    State(db): State<Arc<crate::common::database::Database>>,
) -> impl IntoResponse {
    if !is_authorized(&headers) {
        return response_handler(
            StatusCode::UNAUTHORIZED,
            "error".to_string(),
            None,
            Some("認証が必要です".to_string()),
        );
    }
    let execute = query.execute.unwrap_or(false);
    let threshold = query.threshold.unwrap_or(DEFAULT_SIMILARITY_THRESHOLD);
    let target_levels: Vec<u32> = match &query.level {
        Some(l) => {
            let n = l.trim_start_matches('n').trim_start_matches('N');
            match n.parse::<u32>() {
                Ok(id) if (1..=5).contains(&id) => vec![id],
                _ => {
                    return response_handler(
                        StatusCode::BAD_REQUEST,
                        "error".to_string(),
                        None,
                        Some("level は n1〜n5 を指定してください".to_string()),
                    );
                }
            }
        }
        None => vec![1, 2, 3, 4, 5],
    };

    info!(
        "品質監視開始 (execute={}, threshold={:.0}%, levels={:?})",
        execute,
        threshold * 100.0,
        target_levels
    );

    let mut level_reports = Vec::new();
    let mut all_delete_ids: Vec<String> = Vec::new();
    let mut total_questions = 0usize;
    let mut total_sub_questions = 0usize;
    let mut total_exact = 0usize;
    let mut total_key_only = 0usize;
    let mut total_similar = 0usize;
    let mut total_malformed = 0usize;
    let mut total_skipped_numeric = 0usize;
    let mut total_skipped_no_answer = 0usize;

    for level_id in &target_levels {
        // DB全問題取得
        let questions: Vec<Question> = match db
            .client
            .fluent()
            .select()
            .from("questions")
            .filter(|q| q.field(firestore::path!(Question::level_id)).eq(*level_id))
            .obj::<Question>()
            .stream_query_with_errors()
            .await
        {
            Ok(stream) => {
                let mut items = Vec::new();
                let mut stream = stream;
                while let Some(item) = stream.next().await {
                    match item {
                        Ok(q) => items.push(q),
                        Err(e) => warn!("N{} ドキュメント読取エラー: {}", level_id, e),
                    }
                }
                items
            }
            Err(e) => {
                warn!("N{} クエリエラー: {}", level_id, e);
                continue;
            }
        };

        let level_q_count = questions.len();
        total_questions += level_q_count;

        // カテゴリ別グルーピング (similar 検出用、カテゴリ内の sentence 比較)
        let mut category_groups: HashMap<String, Vec<(String, String)>> = HashMap::new();
        let mut category_names: HashMap<String, String> = HashMap::new();
        let mut level_sub_count = 0usize;
        let mut answer_dist = [0usize; 4];

        for q in &questions {
            let cat_id = q.category_id.clone().unwrap_or_default();
            category_names
                .entry(cat_id.clone())
                .or_insert(q.category_name.clone());

            for sub_q in &q.sub_questions {
                level_sub_count += 1;

                if let Ok(ans) = sub_q.answer.parse::<usize>() {
                    if (1..=4).contains(&ans) {
                        answer_dist[ans - 1] += 1;
                    }
                }

                // 全角・半角の違いで類似度が下がらないよう、NFKC 正規化してから比べる
                let sentence = normalize_text(sub_q.sentence.as_deref().unwrap_or(""));

                if !sentence.is_empty() {
                    category_groups
                        .entry(cat_id.clone())
                        .or_default()
                        .push((q.id.clone(), sentence));
                }
            }
        }

        total_sub_questions += level_sub_count;

        // 品質異常検出（空括弧、選択肢異常、正解キー不在等）
        let mut malformed_details = Vec::new();
        let mut malformed_ids: HashSet<String> = HashSet::new();

        for q in &questions {
            let mut issues: Vec<String> = Vec::new();
            let cat_id_num = q
                .category_id
                .as_deref()
                .unwrap_or("0")
                .parse::<u32>()
                .unwrap_or(0);

            for sub_q in &q.sub_questions {
                let sentence = sub_q.sentence.as_deref().unwrap_or("").trim();

                // 空括弧チェック — 漢字読み(2)・表記(3)のみ対象
                // 文脈規定(4)・文法(8)等の穴埋め問題では（　　）は正常
                let has_empty_parens = sentence.contains("（　　）")
                    || sentence.contains("（）")
                    || sentence.contains("（  ）")
                    || sentence.contains("（ ）");
                if has_empty_parens && (cat_id_num == 2 || cat_id_num == 3) {
                    issues.push("空括弧(読み/表記)".to_string());
                }

                // 選択肢数チェック
                if sub_q.select_answer.len() != 4 {
                    issues.push(format!("選択肢{}個", sub_q.select_answer.len()));
                }

                // 正解キー存在チェック
                let answer_exists = sub_q.select_answer.iter().any(|sa| sa.key == sub_q.answer);
                if !answer_exists {
                    issues.push("正解キー不在".to_string());
                }

                // 空の選択肢チェック
                let empty_choices = sub_q
                    .select_answer
                    .iter()
                    .filter(|sa| sa.value.trim().is_empty())
                    .count();
                if empty_choices > 0 {
                    issues.push(format!("空選択肢{}個", empty_choices));
                }

                // 空のsentenceチェック
                if sentence.is_empty() {
                    issues.push("空問題文".to_string());
                }
            }

            if !issues.is_empty() {
                let unique_issues: HashSet<String> = issues.into_iter().collect();
                malformed_details.push(json!({
                    "question_id": q.id,
                    "category_id": q.category_id,
                    "category_name": q.category_name,
                    "issues": unique_issues.into_iter().collect::<Vec<_>>(),
                }));
                malformed_ids.insert(q.id.clone());
            }
        }

        total_malformed += malformed_details.len();

        // ─────────────────────────────────────────────────────────────
        // exact 重複検出: common::dedup::dedup_key (NFKC正規化 + 選択肢セット+正解 完全一致)
        // に加えて、問題文 (NFKC正規化) も一致したものだけを delete 対象にする。
        // レベル単位・全カテゴリ横断。キーだけ一致して問題文が違うものは警告 (key_only)。
        // ─────────────────────────────────────────────────────────────
        let mut delete_ids: HashSet<String> = HashSet::new();
        delete_ids.extend(malformed_ids);

        let ExactScan {
            exact_details,
            key_only_details,
            delete_ids: exact_delete_ids,
            skipped_numeric,
            skipped_no_answer,
        } = scan_exact_duplicates(*level_id, &questions);
        delete_ids.extend(exact_delete_ids);

        let exact_count = exact_details.len();
        total_exact += exact_count;
        total_key_only += key_only_details.len();
        total_skipped_numeric += skipped_numeric;
        total_skipped_no_answer += skipped_no_answer;

        // ─────────────────────────────────────────────────────────────
        // similar 検出 (警告のみ・削除しない): カテゴリ内 Levenshtein ≥ threshold
        // ─────────────────────────────────────────────────────────────
        let mut similar_details = Vec::new();

        for (_cat_id, items) in &category_groups {
            let mut seen: Vec<usize> = Vec::new();

            for (idx, (doc_id, sentence)) in items.iter().enumerate() {
                let s_len = sentence.chars().count();
                let similar_hit = seen.iter().find(|&&oi| {
                    let orig_s = &items[oi].1;
                    let o_len = orig_s.chars().count();
                    let ratio = s_len.min(o_len) as f64 / s_len.max(o_len).max(1) as f64;
                    if ratio < 0.8 {
                        return false;
                    }
                    let sim = normalized_similarity(sentence, orig_s);
                    sim >= threshold && sim < 1.0
                });

                if let Some(&orig_idx) = similar_hit {
                    let sim = normalized_similarity(sentence, &items[orig_idx].1);
                    similar_details.push(json!({
                        "type": "similar",
                        "similarity": format!("{:.0}%", sim * 100.0),
                        "question_id_a": items[orig_idx].0,
                        "question_id_b": doc_id,
                        "sentence_a": items[orig_idx].1,
                        "sentence_b": sentence,
                    }));
                    // delete_ids には追加しない (警告のみ)
                }

                seen.push(idx);
            }
        }

        let similar_count = similar_details.len();
        total_similar += similar_count;

        // 正解分布
        let ans_total: usize = answer_dist.iter().sum();
        let dist = if ans_total > 0 {
            json!({
                "1": format!("{:.0}%", answer_dist[0] as f64 / ans_total as f64 * 100.0),
                "2": format!("{:.0}%", answer_dist[1] as f64 / ans_total as f64 * 100.0),
                "3": format!("{:.0}%", answer_dist[2] as f64 / ans_total as f64 * 100.0),
                "4": format!("{:.0}%", answer_dist[3] as f64 / ans_total as f64 * 100.0),
            })
        } else {
            json!({})
        };

        // カテゴリ別集計
        let mut categories: Vec<serde_json::Value> = category_groups
            .iter()
            .map(|(cat_id, items)| {
                let name = category_names.get(cat_id).cloned().unwrap_or_default();
                json!({ "id": cat_id, "name": name, "sub_question_count": items.len() })
            })
            .collect();
        categories.sort_by_key(|c| {
            c.get("id")
                .and_then(|v| v.as_str())
                .unwrap_or("0")
                .parse::<u32>()
                .unwrap_or(0)
        });

        all_delete_ids.extend(delete_ids);

        level_reports.push(json!({
            "level": format!("N{}", level_id),
            "questions": level_q_count,
            "sub_questions": level_sub_count,
            "duplicates_exact": exact_count,
            "duplicates_key_only": key_only_details.len(),
            "duplicates_similar": similar_count,
            "malformed": malformed_details.len(),
            "skipped_numeric_placeholder": skipped_numeric,
            "skipped_answer_not_in_options": skipped_no_answer,
            "answer_distribution": dist,
            "categories": categories,
            "exact_details": exact_details,
            "key_only_details": key_only_details,
            "similar_details": similar_details,
            "malformed_details": malformed_details,
        }));
    }

    // 削除実行
    let mut deleted_count = 0usize;
    let unique_delete: Vec<String> = {
        let mut set = HashSet::new();
        all_delete_ids
            .into_iter()
            .filter(|id| set.insert(id.clone()))
            .collect()
    };

    if execute && !unique_delete.is_empty() {
        let report = db.delete_many("questions", &unique_delete).await;
        deleted_count = report.deleted.len();
        for qid in &report.deleted {
            info!("削除: {}", qid);
        }
        if !report.failed.is_empty() {
            warn!("削除失敗 {}件: {:?}", report.failed.len(), report.failed);
        }
        info!("{}件削除完了", deleted_count);
    }

    info!(
        "品質監視完了: questions={}, sub_questions={}, exact={}, key_only={} (warn-only), similar={} (warn-only), malformed={}, skipped(numeric={}, no_answer={}), deleted={}",
        total_questions,
        total_sub_questions,
        total_exact,
        total_key_only,
        total_similar,
        total_malformed,
        total_skipped_numeric,
        total_skipped_no_answer,
        deleted_count
    );

    let response_data = json!({
        "summary": {
            "total_questions": total_questions,
            "total_sub_questions": total_sub_questions,
            "duplicates_exact": total_exact,
            "duplicates_key_only": total_key_only,
            "duplicates_similar": total_similar,
            "malformed": total_malformed,
            "skipped_numeric_placeholder": total_skipped_numeric,
            "skipped_answer_not_in_options": total_skipped_no_answer,
            "delete_targets": unique_delete.len(),
            "deleted": deleted_count,
            "executed": execute,
            "dedup_logic": "common::dedup (NFKC + sorted options + answer) and the same NFKC sentence",
            "similar_policy": "warning only (not deleted)",
        },
        "levels": level_reports,
    });

    // Discord Webhook通知
    notify_discord(&response_data).await;

    response_handler(
        StatusCode::OK,
        "success".to_string(),
        Some(response_data),
        None,
    )
}

/// What `scan_exact_duplicates` found in one level.
#[derive(Default)]
struct ExactScan {
    /// Pairs with the same dedup key and the same (NFKC) sentence.
    exact_details: Vec<serde_json::Value>,
    /// Pairs with the same dedup key but a different sentence: the same options and answer
    /// under another question. Reported as a warning, never deleted.
    key_only_details: Vec<serde_json::Value>,
    /// Parent ids of the later question of each exact pair.
    delete_ids: HashSet<String>,
    skipped_numeric: usize,
    skipped_no_answer: usize,
}

/// Find the exact duplicates of one level. A duplicate needs the same dedup key (options and
/// answer) and the same normalized sentence: the key alone also matches different questions
/// that happen to offer the same choices.
fn scan_exact_duplicates(level_id: u32, questions: &[Question]) -> ExactScan {
    let mut scan = ExactScan::default();
    // (dedup_key, normalized sentence) -> (parent_id, sub_id, sentence) of the first one
    let mut seen_exact: HashMap<(String, String), (String, u32, String)> = HashMap::new();
    // dedup_key -> the first one with that key
    let mut seen_keys: HashMap<String, (String, u32, String)> = HashMap::new();

    for q in questions {
        for sub_q in &q.sub_questions {
            let sub_like = SubLike {
                options: sub_q
                    .select_answer
                    .iter()
                    .map(|sa| (sa.key.clone(), sa.value.clone()))
                    .collect(),
                answer: sub_q.answer.clone(),
            };

            let key = match dedup_key(level_id, &sub_like) {
                Ok(key) => key,
                Err(KeySkipReason::NumericPlaceholder) => {
                    scan.skipped_numeric += 1;
                    continue;
                }
                Err(KeySkipReason::AnswerNotInOptions) => {
                    scan.skipped_no_answer += 1;
                    continue;
                }
            };

            let sentence = sub_q.sentence.as_deref().unwrap_or("").trim().to_string();
            let normalized = normalize_text(&sentence);
            let entry = (key.clone(), normalized);
            if let Some((orig_id, orig_sub_id, orig_sentence)) = seen_exact.get(&entry) {
                scan.exact_details.push(json!({
                    "type": "exact",
                    "dedup_key": key,
                    "question_id_a": orig_id,
                    "sub_id_a": orig_sub_id,
                    "sentence_a": orig_sentence,
                    "question_id_b": q.id,
                    "sub_id_b": sub_q.id,
                    "sentence_b": sentence,
                }));
                scan.delete_ids.insert(q.id.clone());
                continue;
            }
            seen_exact.insert(entry, (q.id.clone(), sub_q.id, sentence.clone()));

            if let Some((orig_id, orig_sub_id, orig_sentence)) = seen_keys.get(&key) {
                scan.key_only_details.push(json!({
                    "type": "key_only",
                    "dedup_key": key,
                    "question_id_a": orig_id,
                    "sub_id_a": orig_sub_id,
                    "sentence_a": orig_sentence,
                    "question_id_b": q.id,
                    "sub_id_b": sub_q.id,
                    "sentence_b": sentence,
                }));
            } else {
                seen_keys.insert(key, (q.id.clone(), sub_q.id, sentence));
            }
        }
    }
    scan
}

/// Discord Webhookにレポートを送信
async fn notify_discord(data: &serde_json::Value) {
    let webhook_url = match std::env::var("DISCORD_WEBHOOK_URL") {
        Ok(url) => url,
        Err(_) => {
            info!("DISCORD_WEBHOOK_URL未設定 - 通知スキップ");
            return;
        }
    };

    let summary = &data["summary"];
    let total_q = summary["total_questions"].as_u64().unwrap_or(0);
    let total_sub = summary["total_sub_questions"].as_u64().unwrap_or(0);
    let exact = summary["duplicates_exact"].as_u64().unwrap_or(0);
    let similar = summary["duplicates_similar"].as_u64().unwrap_or(0);
    let malformed = summary["malformed"].as_u64().unwrap_or(0);
    let skipped_numeric = summary["skipped_numeric_placeholder"].as_u64().unwrap_or(0);
    let skipped_no_answer = summary["skipped_answer_not_in_options"]
        .as_u64()
        .unwrap_or(0);
    let deleted = summary["deleted"].as_u64().unwrap_or(0);
    let executed = summary["executed"].as_bool().unwrap_or(false);

    // レベル別サマリー
    let mut level_lines = Vec::new();
    if let Some(levels) = data["levels"].as_array() {
        for lv in levels {
            let name = lv["level"].as_str().unwrap_or("?");
            let q = lv["questions"].as_u64().unwrap_or(0);
            let sub = lv["sub_questions"].as_u64().unwrap_or(0);
            let ex = lv["duplicates_exact"].as_u64().unwrap_or(0);
            let si = lv["duplicates_similar"].as_u64().unwrap_or(0);
            let mal = lv["malformed"].as_u64().unwrap_or(0);
            let dist = &lv["answer_distribution"];
            let d1 = dist["1"].as_str().unwrap_or("-");
            let d2 = dist["2"].as_str().unwrap_or("-");
            let d3 = dist["3"].as_str().unwrap_or("-");
            let d4 = dist["4"].as_str().unwrap_or("-");
            level_lines.push(format!(
                "**{}** : {}問 (sub:{}) | 完全一致:{} 類似:{} 不良:{} | 正解: {}/{}/{}/{}",
                name, q, sub, ex, si, mal, d1, d2, d3, d4
            ));
        }
    }

    // 削除対象は exact + malformed のみ。similar は警告扱い。
    let deletable_issues = exact + malformed;
    let status_emoji = if deletable_issues == 0 && similar == 0 {
        "✅"
    } else if deleted > 0 {
        "🔧"
    } else if similar > 0 && deletable_issues == 0 {
        "👀" // similar warning only
    } else {
        "⚠️"
    };
    let color = if deletable_issues == 0 && similar == 0 {
        3066993 // 緑
    } else if deletable_issues > 0 {
        15844367 // 黄
    } else {
        3447003 // 青 (warning only)
    };
    let now = chrono::Utc::now().format("%Y-%m-%d %H:%M UTC");

    let embed = json!({
        "embeds": [{
            "title": format!("{} JLPT品質監視レポート", status_emoji),
            "description": "判定ロジック: `common::dedup` (NFKC正規化 + 選択肢セット+正解 完全一致) — 類似は警告のみで削除対象外",
            "color": color,
            "fields": [
                {
                    "name": "総問題数",
                    "value": format!("{} 問 ({} sub_questions)", total_q, total_sub),
                    "inline": true
                },
                {
                    "name": "重複(完全一致)",
                    "value": format!("{}件 [削除対象]", exact),
                    "inline": true
                },
                {
                    "name": "類似(警告のみ)",
                    "value": format!("{}件 [削除しない]", similar),
                    "inline": true
                },
                {
                    "name": "品質異常",
                    "value": format!("{}件 [削除対象]", malformed),
                    "inline": true
                },
                {
                    "name": "削除",
                    "value": if executed {
                        format!("{}件 削除済み", deleted)
                    } else {
                        "未実行 (DRY RUN)".to_string()
                    },
                    "inline": true
                },
                {
                    "name": "スキップ(dedup対象外)",
                    "value": format!("並び替え:{} / 正解キー不在:{}", skipped_numeric, skipped_no_answer),
                    "inline": true
                },
                {
                    "name": "レベル別",
                    "value": level_lines.join("\n"),
                    "inline": false
                }
            ],
            "footer": {
                "text": format!("実行時刻: {}", now)
            }
        }]
    });

    // 通知の失敗や遅延で、監視の結果を返せなくならないようにする
    let client = match reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
    {
        Ok(client) => client,
        Err(e) => {
            warn!("Discord通知のクライアント作成失敗: {}", e);
            return;
        }
    };
    match client.post(&webhook_url).json(&embed).send().await {
        Ok(res) => info!("Discord通知送信: status={}", res.status()),
        Err(e) => warn!("Discord通知失敗: {}", e),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::question::{SelectAnswer, SubQuestion};

    fn question(id: &str, sentence: &str, options: [&str; 4], answer: &str) -> Question {
        Question {
            id: id.to_string(),
            level_id: 5,
            sub_questions: vec![SubQuestion {
                id: 1,
                sentence: Some(sentence.to_string()),
                select_answer: options
                    .iter()
                    .enumerate()
                    .map(|(i, v)| SelectAnswer {
                        key: (i + 1).to_string(),
                        value: v.to_string(),
                    })
                    .collect(),
                answer: answer.to_string(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    #[test]
    fn same_choices_with_different_sentences_are_not_deleted_as_duplicates() {
        // n5 cat_15: two listening questions that share their four choices and answer.
        let options = ["1000円", "1500円", "2000円", "2500円"];
        let questions = vec![
            question(
                "q20",
                "男の人は、くつはいくらだと聞きましたか。",
                options,
                "2",
            ),
            question(
                "q23",
                "男の人は、いくらのカバンを買いましたか。",
                options,
                "2",
            ),
        ];

        let scan = scan_exact_duplicates(5, &questions);

        assert!(scan.exact_details.is_empty());
        assert!(scan.delete_ids.is_empty());
        assert_eq!(scan.key_only_details.len(), 1);
        assert_eq!(scan.key_only_details[0]["question_id_a"], "q20");
        assert_eq!(scan.key_only_details[0]["question_id_b"], "q23");
    }

    #[test]
    fn same_choices_and_same_sentence_are_deleted_even_when_widths_differ() {
        let options = ["あ", "い", "う", "え"];
        let questions = vec![
            question("first", "ＡＢＣを読む。", options, "1"),
            question("second", "ABCを読む。", options, "1"),
        ];

        let scan = scan_exact_duplicates(5, &questions);

        assert_eq!(scan.exact_details.len(), 1);
        assert!(scan.key_only_details.is_empty());
        assert_eq!(
            scan.delete_ids
                .iter()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["second"]
        );
    }

    #[test]
    fn full_and_half_width_sentences_compare_as_equal_after_normalizing() {
        let a = normalize_text("ＡＢＣ１２３　です");
        let b = normalize_text("ABC123 です");
        assert_eq!(normalized_similarity(&a, &b), 1.0);
    }

    #[test]
    fn scheduler_secret_must_be_set_long_enough_and_equal() {
        let secret = "0123456789abcdef";
        assert!(secret_matches(Some(secret), secret));
        assert!(!secret_matches(Some(secret), "0123456789abcdeg"));
        assert!(!secret_matches(Some(secret), ""));
        assert!(!secret_matches(Some(secret), "0123456789abcde"));
        // An empty or short secret matches nothing, not even the same short value.
        assert!(!secret_matches(Some(""), ""));
        assert!(!secret_matches(Some("short"), "short"));
        assert!(!secret_matches(None, ""));
    }
}

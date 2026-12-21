//! The questions the API serves.
//!
//! They are built into the binary as a snapshot (`data/questions.json.gz`, written by
//! `curate_new_level_set` in jlpt-app-scripts) and held in memory. The set changes
//! only when a new snapshot is deployed, so serving it needs no database read.
//! Firestore still holds every generated row, including the ones curation left out.

use std::{collections::HashMap, io::Read};

use crate::{
    api::utils::kanji_len,
    models::{
        meta::{CatValue, Meta, Value},
        question::Question,
    },
};

static SNAPSHOT_GZ: &[u8] = include_bytes!("../../data/questions.json.gz");

pub struct QuestionStore {
    questions: Vec<Question>,
    by_id: HashMap<String, usize>,
    by_level: HashMap<u32, Vec<usize>>,
    by_category: HashMap<(u32, String), Vec<usize>>,
    meta: Meta,
}

impl QuestionStore {
    /// Load the snapshot built into this binary.
    pub fn embedded() -> Result<Self, String> {
        let mut json = String::new();
        flate2::read::GzDecoder::new(SNAPSHOT_GZ)
            .read_to_string(&mut json)
            .map_err(|e| format!("question snapshot is not valid gzip: {e}"))?;
        let questions: Vec<Question> = serde_json::from_str(&json)
            .map_err(|e| format!("question snapshot is not valid JSON: {e}"))?;
        if questions.is_empty() {
            return Err("question snapshot is empty".to_string());
        }
        Ok(Self::new(questions))
    }

    pub fn new(questions: Vec<Question>) -> Self {
        let mut by_id = HashMap::new();
        let mut by_level: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut by_category: HashMap<(u32, String), Vec<usize>> = HashMap::new();
        for (idx, question) in questions.iter().enumerate() {
            by_id.insert(question.id.clone(), idx);
            by_level.entry(question.level_id).or_default().push(idx);
            if let Some(category_id) = &question.category_id {
                by_category
                    .entry((question.level_id, category_id.clone()))
                    .or_default()
                    .push(idx);
            }
        }
        let meta = build_meta(&questions, &by_category);
        Self {
            questions,
            by_id,
            by_level,
            by_category,
            meta,
        }
    }

    pub fn len(&self) -> usize {
        self.questions.len()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Question> {
        self.questions.iter()
    }

    pub fn by_id(&self, id: &str) -> Option<&Question> {
        self.by_id.get(id).map(|idx| &self.questions[*idx])
    }

    pub fn in_level(&self, level_id: u32) -> Vec<&Question> {
        self.pick(self.by_level.get(&level_id))
    }

    pub fn in_category(&self, level_id: u32, category_id: u32) -> Vec<&Question> {
        self.pick(self.by_category.get(&(level_id, category_id.to_string())))
    }

    /// Levels and categories that have questions, with the number of questions in each.
    pub fn meta(&self) -> &Meta {
        &self.meta
    }

    fn pick(&self, indices: Option<&Vec<usize>>) -> Vec<&Question> {
        indices
            .map(|indices| indices.iter().map(|idx| &self.questions[*idx]).collect())
            .unwrap_or_default()
    }
}

fn build_meta(questions: &[Question], by_category: &HashMap<(u32, String), Vec<usize>>) -> Meta {
    let mut level_ids: Vec<u32> = questions.iter().map(|q| q.level_id).collect();
    level_ids.sort_unstable();
    level_ids.dedup();
    let levels = level_ids
        .into_iter()
        .map(|id| Value {
            id,
            name: format!("N{id}"),
        })
        .collect();

    let mut categories: Vec<CatValue> = by_category
        .iter()
        .filter_map(|((level_id, category_id), indices)| {
            Some(CatValue {
                level_id: *level_id,
                id: category_id.parse().ok()?,
                name: questions[indices[0]].category_name.clone(),
                reten: Some(indices.len() as u32),
            })
        })
        .collect();
    // Same order the category list has always had (fewest kanji first), made stable.
    categories.sort_by_key(|category| (kanji_len(&category.name), category.level_id, category.id));

    Meta { levels, categories }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::models::question::{SelectAnswer, SubQuestion};

    fn question(id: &str, level_id: u32, category_id: &str, category_name: &str) -> Question {
        Question {
            id: id.to_string(),
            level_id,
            level_name: format!("n{level_id}"),
            category_id: Some(category_id.to_string()),
            category_name: category_name.to_string(),
            sentence: "次の文の（　　）に入る最も適当なものを選びなさい。".to_string(),
            prerequisites: None,
            sub_questions: vec![SubQuestion {
                id: 0,
                sentence: Some("きょうは （　　）が いいですね。".to_string()),
                prerequisites: None,
                select_answer: vec![SelectAnswer {
                    key: "1".to_string(),
                    value: "てんき".to_string(),
                }],
                answer: "1".to_string(),
            }],
            generated_by: None,
            dataset: None,
            quality_status: None,
            audio: None,
        }
    }

    fn store() -> QuestionStore {
        QuestionStore::new(vec![
            question("a", 5, "2", "漢字読み"),
            question("b", 5, "2", "漢字読み"),
            question("c", 5, "3", "表記"),
            question("d", 4, "2", "漢字読み"),
        ])
    }

    fn ids(questions: Vec<&Question>) -> Vec<&str> {
        questions.iter().map(|q| q.id.as_str()).collect()
    }

    #[test]
    fn questions_are_found_by_id_level_and_category() {
        let store = store();

        assert_eq!(store.by_id("c").map(|q| q.id.as_str()), Some("c"));
        assert!(store.by_id("missing").is_none());
        assert_eq!(ids(store.in_level(5)), vec!["a", "b", "c"]);
        assert_eq!(ids(store.in_category(5, 2)), vec!["a", "b"]);
        assert!(store.in_category(5, 9).is_empty());
        assert!(store.in_level(1).is_empty());
    }

    #[test]
    fn meta_lists_each_category_once_with_its_question_count() {
        let store = store();
        let meta = store.meta();

        let levels: Vec<(u32, &str)> = meta
            .levels
            .iter()
            .map(|l| (l.id, l.name.as_str()))
            .collect();
        assert_eq!(levels, vec![(4, "N4"), (5, "N5")]);

        let mut categories: Vec<(u32, u32, &str, Option<u32>)> = meta
            .categories
            .iter()
            .map(|c| (c.level_id, c.id, c.name.as_str(), c.reten))
            .collect();
        categories.sort();
        assert_eq!(
            categories,
            vec![
                (4, 2, "漢字読み", Some(1)),
                (5, 2, "漢字読み", Some(2)),
                (5, 3, "表記", Some(1)),
            ]
        );
    }

    #[test]
    fn embedded_snapshot_loads_and_is_consistent() {
        let store = QuestionStore::embedded().expect("snapshot loads");

        assert!(store.len() > 0);
        let counted: u32 = store.meta().categories.iter().filter_map(|c| c.reten).sum();
        assert_eq!(counted as usize, store.len());
        // Curation is the gate: only approved rows from one dataset may be published, so a
        // snapshot built from the wrong set fails here instead of reaching learners.
        let datasets: std::collections::HashSet<Option<&str>> = store
            .questions
            .iter()
            .map(|q| q.dataset.as_deref())
            .collect();
        assert_eq!(datasets.len(), 1, "datasets: {datasets:?}");
        assert!(
            datasets.iter().all(|d| d.is_some()),
            "rows without a dataset"
        );
        // Duplicate ids would silently overwrite each other in the by-id index.
        let unique_ids: std::collections::HashSet<&str> =
            store.questions.iter().map(|q| q.id.as_str()).collect();
        assert_eq!(unique_ids.len(), store.len());
        for question in &store.questions {
            assert_eq!(
                question.quality_status.as_deref(),
                Some("approved"),
                "{}",
                question.id
            );
            assert!(!question.id.is_empty());
            assert!(!question.sub_questions.is_empty(), "{}", question.id);
            let mut sub_ids: Vec<u32> = question.sub_questions.iter().map(|s| s.id).collect();
            sub_ids.sort_unstable();
            sub_ids.dedup();
            assert_eq!(
                sub_ids.len(),
                question.sub_questions.len(),
                "{}",
                question.id
            );
            for sub in &question.sub_questions {
                assert!(
                    sub.select_answer.iter().any(|a| a.key == sub.answer),
                    "{}",
                    question.id
                );
            }
            // Audio is made only for what the test has learners hear.
            if let Some(audio) = &question.audio {
                assert!(audio.starts_with("https://"), "{}", question.id);
                assert!(audio.ends_with(".mp3"), "{}", question.id);
                assert!(
                    SPEECH_CATEGORIES.contains(&question.category_name.as_str()),
                    "{} has audio but is {}",
                    question.id,
                    question.category_name
                );
            }
        }
    }

    const SPEECH_CATEGORIES: [&str; 5] = [
        "課題理解",
        "ポイント理解",
        "概要理解",
        "発話表現",
        "即時応答",
    ];
}

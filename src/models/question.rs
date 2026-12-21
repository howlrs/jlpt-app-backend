use serde::{Deserialize, Deserializer, Serialize};

#[derive(Clone, Serialize, Debug, Default)]
pub struct Question {
    #[serde(default)]
    pub id: String,
    #[serde(default)]
    pub level_id: u32,
    #[serde(default)]
    pub level_name: String,
    #[serde(default)]
    pub category_id: Option<String>,
    #[serde(default)]
    pub category_name: String,

    #[serde(default)]
    pub sentence: String,
    pub prerequisites: Option<String>,
    pub sub_questions: Vec<SubQuestion>,

    /// 生成に使用したAIモデル名（品質追跡用）
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub generated_by: Option<String>,

    /// 配信対象を安全に切り替えるためのデータセット名
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dataset: Option<String>,

    /// 品質監査で隔離・人手確認になった問題を出題対象から外すための状態
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub quality_status: Option<String>,

    /// 聴解・発話の音声 (MP3) の URL。jlpt-app-scripts の tools/tts_generate.py が一度だけ
    /// 作り、スナップショットに載せる。音声のない問題では None。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub audio: Option<String>,
}

impl Question {
    /// The question as learners see it: without the curation metadata (`generated_by`,
    /// `dataset`, `quality_status`), which only the admin responses carry.
    pub fn public(&self) -> PublicQuestion<'_> {
        PublicQuestion {
            id: &self.id,
            level_id: self.level_id,
            level_name: &self.level_name,
            category_id: self.category_id.as_deref(),
            category_name: &self.category_name,
            sentence: &self.sentence,
            prerequisites: self.prerequisites.as_deref(),
            sub_questions: &self.sub_questions,
            audio: self.audio.as_deref(),
        }
    }
}

/// What the public question endpoints serialize.
#[derive(Serialize, Debug)]
pub struct PublicQuestion<'a> {
    pub id: &'a str,
    pub level_id: u32,
    pub level_name: &'a str,
    pub category_id: Option<&'a str>,
    pub category_name: &'a str,
    pub sentence: &'a str,
    pub prerequisites: Option<&'a str>,
    pub sub_questions: &'a [SubQuestion],
    #[serde(skip_serializing_if = "Option::is_none")]
    pub audio: Option<&'a str>,
}

// QuestionのDeserializeトレイトの実装を拡張
impl<'de> Deserialize<'de> for Question {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        #[derive(Deserialize)]
        struct QuestionHelper {
            #[serde(default)]
            id: Option<String>,
            #[serde(default)]
            level_id: u32,
            #[serde(default)]
            level_name: String,
            #[serde(default)]
            category_id: Option<CategoryId>,
            #[serde(default)]
            category_name: String,
            #[serde(default)]
            sentence: String,
            prerequisites: Option<String>,
            #[serde(default)]
            sub_questions: Vec<SubQuestion>,
            #[serde(default)]
            generated_by: Option<String>,
            #[serde(default)]
            dataset: Option<String>,
            #[serde(default)]
            quality_status: Option<String>,
            #[serde(default)]
            audio: Option<String>,
        }

        #[derive(Deserialize)]
        #[serde(untagged)]
        enum CategoryId {
            String(String),
            Number(u32),
        }

        let helper = QuestionHelper::deserialize(deserializer)?;

        let category_id = match helper.category_id {
            Some(CategoryId::String(s)) => Some(s),
            Some(CategoryId::Number(n)) => Some(n.to_string()),
            None => None,
        };

        Ok(Question {
            id: helper.id.unwrap_or_default(),
            level_id: helper.level_id,
            level_name: helper.level_name,
            category_id,
            category_name: helper.category_name,
            sentence: helper.sentence,
            prerequisites: helper.prerequisites,
            sub_questions: helper.sub_questions,
            generated_by: helper.generated_by,
            dataset: helper.dataset,
            quality_status: helper.quality_status,
            audio: helper.audio,
        })
    }
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct SelectAnswer {
    pub key: String,
    pub value: String,
}

#[derive(Clone, Serialize, Deserialize, Debug, Default)]
pub struct SubQuestion {
    #[serde(default)]
    pub id: u32,

    pub sentence: Option<String>,
    pub prerequisites: Option<String>,
    pub select_answer: Vec<SelectAnswer>,
    pub answer: String,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn audio_reaches_the_public_view_only_when_the_row_has_it() {
        let with_audio: Question = serde_json::from_str(
            r#"{"id": "q1", "sub_questions": [], "audio": "https://example.com/q1.mp3"}"#,
        )
        .unwrap();
        let without: Question =
            serde_json::from_str(r#"{"id": "q2", "sub_questions": []}"#).unwrap();

        let public = serde_json::to_value(with_audio.public()).unwrap();
        assert_eq!(public["audio"], "https://example.com/q1.mp3");
        let public = serde_json::to_value(without.public()).unwrap();
        assert!(public.get("audio").is_none());
    }

    #[test]
    fn public_view_omits_curation_metadata_and_keeps_the_rest() {
        let question = Question {
            id: "q1".to_string(),
            level_id: 5,
            level_name: "n5".to_string(),
            category_id: Some("2".to_string()),
            category_name: "漢字読み".to_string(),
            sentence: "s".to_string(),
            sub_questions: vec![SubQuestion::default()],
            generated_by: Some("model".to_string()),
            dataset: Some("set".to_string()),
            quality_status: Some("approved".to_string()),
            ..Default::default()
        };

        let public = serde_json::to_value(question.public()).unwrap();
        let admin = serde_json::to_value(&question).unwrap();

        for field in ["generated_by", "dataset", "quality_status"] {
            assert!(public.get(field).is_none(), "{field}");
            assert!(admin.get(field).is_some(), "{field}");
        }
        // Everything else is the same, so the frontend sees no difference.
        let mut admin_rest = admin.as_object().unwrap().clone();
        for field in ["generated_by", "dataset", "quality_status"] {
            admin_rest.remove(field);
        }
        assert_eq!(public.as_object().unwrap(), &admin_rest);
    }
}

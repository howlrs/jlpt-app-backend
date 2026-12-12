use std::{collections::HashMap, sync::Arc};

use axum::extract::FromRef;

use crate::{
    common::{database::Database, question_store::QuestionStore},
    models::question::Question,
};

#[derive(Clone)]
pub struct AppState {
    pub db: Arc<Database>,
    pub questions: Arc<QuestionStore>,
}

impl AppState {
    pub fn new(db: Arc<Database>, questions: Arc<QuestionStore>) -> Self {
        Self { db, questions }
    }

    /// The question with this id: from the served set, or, for ids that are no
    /// longer served (answer history keeps them), from Firestore.
    pub async fn find_question(
        &self,
        id: &str,
    ) -> Result<Option<Question>, String> {
        if let Some(question) = self.questions.by_id(id) {
            return Ok(Some(question.clone()));
        }
        self.db.read("questions", id).await
    }

    /// `find_question` for many ids, with one Firestore request for those not served.
    /// Ids that name no question are left out.
    pub async fn find_questions(&self, ids: &[&str]) -> Result<HashMap<String, Question>, String> {
        let (served, others): (Vec<&str>, Vec<&str>) =
            ids.iter().partition(|id| self.questions.by_id(id).is_some());
        let mut found = self.db.read_many::<Question>("questions", others).await?;
        for question in served.iter().filter_map(|id| self.questions.by_id(id)) {
            found.insert(question.id.clone(), question.clone());
        }
        Ok(found)
    }
}

impl FromRef<AppState> for Arc<Database> {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

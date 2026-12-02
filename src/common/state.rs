use std::sync::Arc;

use axum::extract::FromRef;

use crate::common::{database::Database, question_store::QuestionStore};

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
    ) -> Result<Option<crate::models::question::Question>, String> {
        if let Some(question) = self.questions.by_id(id) {
            return Ok(Some(question.clone()));
        }
        self.db.read("questions", id).await
    }
}

impl FromRef<AppState> for Arc<Database> {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

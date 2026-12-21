use std::{collections::HashMap, sync::Arc};

use axum::extract::FromRef;

use crate::{
    common::{
        database::{Database, is_document_id},
        question_store::QuestionStore,
    },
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
    pub async fn find_question(&self, id: &str) -> Result<Option<Question>, String> {
        if let Some(question) = self.questions.by_id(id) {
            return Ok(Some(question.clone()));
        }
        // A string that cannot be a document id names no question, and asking Firestore
        // about it would be an error.
        if !is_document_id(id) {
            return Ok(None);
        }
        self.db.read("questions", id).await
    }

    /// `find_question` for many ids, with one Firestore request for those not served.
    /// Ids that name no question are left out of `found`; `failed` counts documents that
    /// could not be read, so a missing id is only known to be gone when it is 0.
    pub async fn find_questions(&self, ids: &[&str]) -> Result<QuestionLookup, String> {
        let (served, others): (Vec<&str>, Vec<&str>) = ids
            .iter()
            .partition(|id| self.questions.by_id(id).is_some());
        let read = self.db.read_many::<Question>("questions", others).await?;
        let mut found = read.found;
        found.extend(self.served_questions(&served));
        Ok(QuestionLookup {
            found,
            failed: read.failed,
        })
    }

    /// The ids that are in the served set, with their questions. No Firestore read.
    pub fn served_questions(&self, ids: &[&str]) -> HashMap<String, Question> {
        ids.iter()
            .filter_map(|id| self.questions.by_id(id))
            .map(|question| (question.id.clone(), question.clone()))
            .collect()
    }
}

/// The result of `AppState::find_questions`.
pub struct QuestionLookup {
    pub found: HashMap<String, Question>,
    /// Documents that could not be read: ids missing from `found` may still exist.
    pub failed: usize,
}

impl FromRef<AppState> for Arc<Database> {
    fn from_ref(state: &AppState) -> Self {
        state.db.clone()
    }
}

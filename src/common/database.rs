use std::collections::{HashMap, HashSet};
use std::fmt;
use std::time::Duration;

use firestore::{FirestoreDb, FirestoreDbOptions, errors::FirestoreError};
use futures_util::{StreamExt, stream};
use log::error;
use serde::Serialize;

/// How long one Firestore call may take (a query stream, how long it may stall). Without
/// a limit a stalled call holds its request until Cloud Run gives up on it.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(10);

/// How many deletes `delete_many` keeps in flight.
const DELETE_CONCURRENCY: usize = 16;

/// Why `Database::create` did not create the document.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CreateError {
    /// A document with this id already exists.
    AlreadyExists,
    Other(String),
}

impl fmt::Display for CreateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            CreateError::AlreadyExists => write!(f, "document already exists"),
            CreateError::Other(e) => write!(f, "{e}"),
        }
    }
}

/// The result of `Database::read_many`.
#[derive(Debug)]
pub struct ReadMany<T> {
    /// The documents that exist.
    pub found: HashMap<String, T>,
    /// How many documents could not be read (a Firestore error or a document that does not
    /// deserialize). An id missing from `found` is only known to have no document when this
    /// is 0.
    pub failed: usize,
}

/// The result of `Database::delete_many`.
#[derive(Debug, Default)]
pub struct DeleteReport {
    pub deleted: Vec<String>,
    pub failed: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct Database {
    pub client: FirestoreDb,
}

impl Database {
    pub async fn new() -> Self {
        let project_id = std::env::var("PROJECT_ID").expect("PROJECT_ID must be set");
        let mut options = FirestoreDbOptions::new(project_id);
        options.request_timeout = Some(REQUEST_TIMEOUT);
        let client = match FirestoreDb::with_options(options).await {
            Ok(client) => client,
            Err(e) => panic!("Failed to create Firestore client: {}", e),
        };
        Database { client }
    }

    // 型汎用的なCRUDの操作を実装する
    pub async fn create<T>(&self, collection: &str, key: &str, data: T) -> Result<(), CreateError>
    where
        T: serde::Serialize
            + std::fmt::Debug
            + Clone
            + Send
            + Sync
            + Serialize
            + for<'de> serde::Deserialize<'de>,
    {
        match self
            .client
            .fluent()
            .insert()
            .into(collection)
            .document_id(key)
            .object(&data)
            .execute::<T>()
            .await
        {
            Ok(_) => Ok(()),
            Err(FirestoreError::DataConflictError(_)) => Err(CreateError::AlreadyExists),
            Err(e) => Err(CreateError::Other(format!(
                "Failed to create document: {}",
                e
            ))),
        }
    }

    pub async fn read<T>(&self, collection: &str, id: &str) -> Result<Option<T>, String>
    where
        T: serde::de::DeserializeOwned + Send + Sync,
    {
        match self
            .client
            .fluent()
            .select()
            .by_id_in(collection)
            .obj()
            .one(id)
            .await
        {
            Ok(data) => Ok(data),
            Err(e) => Err(format!("Failed to read document: {}", e)),
        }
    }

    /// The documents with these ids, fetched in one request. Ids without a document are
    /// left out, and so are strings that cannot be an id: one of them would fail the
    /// whole request. Documents that fail to read are left out too and counted in
    /// `failed`, so a caller can tell "no such document" from "could not be read".
    pub async fn read_many<T>(
        &self,
        collection: &str,
        ids: impl IntoIterator<Item = &str>,
    ) -> Result<ReadMany<T>, String>
    where
        T: serde::de::DeserializeOwned + Send + Sync,
    {
        let ids: Vec<&str> = ids.into_iter().filter(|id| is_document_id(id)).collect();
        let mut found = HashMap::new();
        let mut failed = 0;
        if ids.is_empty() {
            return Ok(ReadMany { found, failed });
        }
        let mut documents = self
            .client
            .fluent()
            .select()
            .by_id_in(collection)
            .obj::<T>()
            .batch_with_errors(ids)
            .await
            .map_err(|e| format!("Failed to read documents: {}", e))?;
        while let Some(document) = documents.next().await {
            match document {
                Ok((id, Some(data))) => {
                    found.insert(id, data);
                }
                Ok((_, None)) => {}
                Err(e) => {
                    failed += 1;
                    error!("Failed to read a document of {}: {}", collection, e);
                }
            }
        }
        Ok(ReadMany { found, failed })
    }

    pub async fn read_all<T>(
        &self,
        collection: &str,
        limit: Option<usize>,
    ) -> Result<Vec<T>, String>
    where
        T: serde::de::DeserializeOwned + Send + Sync,
    {
        match self
            .client
            .fluent()
            .list()
            .from(collection)
            .obj::<T>()
            .stream_all()
            .await
        {
            Ok(mut data) => {
                let mut result = Vec::new();
                while let Some(item) = data.next().await {
                    if let Some(l) = limit {
                        if result.len() >= l {
                            break;
                        }
                    }
                    result.push(item);
                }
                Ok(result)
            }
            Err(e) => Err(format!("Failed to read documents: {}", e)),
        }
    }

    pub async fn update<T>(&self, collection: &str, id: &str, data: T) -> Result<(), String>
    where
        T: serde::Serialize + Send + Sync + for<'de> serde::Deserialize<'de> + Serialize,
    {
        match self
            .client
            .fluent()
            .update()
            .in_col(collection)
            .document_id(id)
            .object(&data)
            .execute::<T>()
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => Err(format!("Failed to update document: {}", e)),
        }
    }

    pub async fn delete(&self, collection: &str, id: &str) -> Result<(), String> {
        match self
            .client
            .fluent()
            .delete()
            .from(collection)
            .document_id(id)
            .execute()
            .await
        {
            Ok(_) => Ok(()),
            Err(e) => Err(format!("Failed to delete document: {}", e)),
        }
    }

    /// Delete these documents, a bounded number at a time. Repeated ids are deleted
    /// once. Failures are logged and listed, and do not stop the others.
    pub async fn delete_many<I, S>(&self, collection: &str, ids: I) -> DeleteReport
    where
        I: IntoIterator<Item = S>,
        S: AsRef<str>,
    {
        let ids = unique_ids(ids);
        let results: Vec<(String, Result<(), String>)> = stream::iter(ids)
            .map(|id| async move {
                let result = self.delete(collection, &id).await;
                (id, result)
            })
            .buffer_unordered(DELETE_CONCURRENCY)
            .collect()
            .await;

        let mut report = DeleteReport::default();
        for (id, result) in results {
            match result {
                Ok(()) => report.deleted.push(id),
                Err(e) => {
                    error!("Failed to delete {}/{}: {}", collection, id, e);
                    report.failed.push(id);
                }
            }
        }
        report
    }
}

/// The ids without repeats, in their first-seen order.
pub fn unique_ids<I, S>(ids: I) -> Vec<String>
where
    I: IntoIterator<Item = S>,
    S: AsRef<str>,
{
    let mut seen = HashSet::new();
    ids.into_iter()
        .map(|id| id.as_ref().to_string())
        .filter(|id| seen.insert(id.clone()))
        .collect()
}

/// https://firebase.google.com/docs/firestore/quotas#collections_documents_and_fields
pub fn is_document_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && id != "."
        && id != ".."
        && !(id.starts_with("__") && id.ends_with("__"))
}

#[cfg(test)]
mod tests {
    use super::{is_document_id, unique_ids};

    #[test]
    fn unique_ids_keeps_the_first_occurrence_in_order() {
        assert_eq!(unique_ids(["b", "a", "b", "c", "a"]), vec!["b", "a", "c"]);
        assert!(unique_ids(Vec::<String>::new()).is_empty());
    }

    #[test]
    fn strings_that_cannot_be_a_document_id_are_recognised() {
        assert!(is_document_id(
            "new_level_20260529_balanced10x__n3__cat_02___q124"
        ));
        assert!(is_document_id("d3e37e4f-2637-44c9-8802-624b9cb927ab"));
        for id in ["", "a/b", "/", ".", "..", "__x__"] {
            assert!(!is_document_id(id), "{id:?}");
        }
    }
}

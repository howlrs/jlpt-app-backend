use std::collections::HashMap;

use firestore::FirestoreDb;
use log::error;
use serde::Serialize;
use tokio_stream::StreamExt;

#[derive(Debug, Clone)]
pub struct Database {
    pub client: FirestoreDb,
}

impl Database {
    pub async fn new() -> Self {
        let project_id = std::env::var("PROJECT_ID").expect("PROJECT_ID must be set");
        let client = match FirestoreDb::new(&project_id).await {
            Ok(client) => client,
            Err(e) => panic!("Failed to create Firestore client: {}", e),
        };
        Database { client }
    }

    // 型汎用的なCRUDの操作を実装する
    pub async fn create<T>(&self, collection: &str, key: &str, data: T) -> Result<(), String>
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
            Err(e) => Err(format!("Failed to create document: {}", e)),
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
    /// whole request.
    pub async fn read_many<T>(
        &self,
        collection: &str,
        ids: impl IntoIterator<Item = &str>,
    ) -> Result<HashMap<String, T>, String>
    where
        T: serde::de::DeserializeOwned + Send + Sync,
    {
        let ids: Vec<&str> = ids.into_iter().filter(|id| is_document_id(id)).collect();
        let mut found = HashMap::new();
        if ids.is_empty() {
            return Ok(found);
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
                Err(e) => error!("Failed to read a document of {}: {}", collection, e),
            }
        }
        Ok(found)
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
}

/// https://firebase.google.com/docs/firestore/quotas#collections_documents_and_fields
fn is_document_id(id: &str) -> bool {
    !id.is_empty()
        && !id.contains('/')
        && id != "."
        && id != ".."
        && !(id.starts_with("__") && id.ends_with("__"))
}

#[cfg(test)]
mod tests {
    use super::is_document_id;

    #[test]
    fn strings_that_cannot_be_a_document_id_are_recognised() {
        assert!(is_document_id("new_level_20260529_balanced10x__n3__cat_02___q124"));
        assert!(is_document_id("d3e37e4f-2637-44c9-8802-624b9cb927ab"));
        for id in ["", "a/b", "/", ".", "..", "__x__"] {
            assert!(!is_document_id(id), "{id:?}");
        }
    }
}

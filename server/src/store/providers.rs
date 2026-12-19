//! Explicit shared connection management. Protocol and generation options belong to models.
use super::{credentials::Connection, model_file::Document, Store};
use crate::{
    model::{hidden_headers, normalize_backup_api_keys, normalize_request_url},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredProvider {
    pub id: String,
    pub name: String,
    pub connection: Connection,
}
#[derive(Deserialize)]
pub struct ProviderInput {
    pub name: String,
    pub base_url: String,
    #[serde(default)]
    pub use_full_url: bool,
    #[serde(default)]
    pub api_key: String,
    pub backup_api_keys: Option<Vec<String>>,
    pub max_concurrency_per_key: Option<u32>,
    pub custom_headers_enabled: Option<bool>,
    pub custom_headers: Option<Value>,
}
#[derive(Serialize, Clone, Debug)]
pub struct ProviderConnection {
    pub id: String,
    pub name: String,
    pub base_url: String,
    pub use_full_url: bool,
    pub backup_api_key_count: usize,
    pub max_concurrency_per_key: u32,
    pub custom_headers_enabled: bool,
    pub has_headers: bool,
    pub model_count: usize,
}
impl Document {
    pub fn provider(&self, id: &str) -> Result<&StoredProvider> {
        self.providers
            .iter()
            .find(|p| p.id == id)
            .ok_or_else(|| Error::Config("provider not found".into()))
    }
}
impl StoredProvider {
    fn view(&self, doc: &Document) -> ProviderConnection {
        let c = &self.connection;
        ProviderConnection {
            id: self.id.clone(),
            name: self.name.clone(),
            base_url: c.base_url.clone(),
            use_full_url: c.use_full_url,
            backup_api_key_count: c.secrets.backup_api_keys.len(),
            max_concurrency_per_key: c.max_concurrency_per_key,
            custom_headers_enabled: c.custom_headers_enabled,
            has_headers: c.secrets.headers != json!({}),
            model_count: doc
                .models
                .iter()
                .filter(|m| m.provider_id.as_ref() == Some(&self.id))
                .count(),
        }
    }
}
impl Store {
    pub async fn provider_connections(&self) -> Result<Vec<ProviderConnection>> {
        let doc = self.model_file.current.read();
        Ok(doc.providers.iter().map(|p| p.view(&doc)).collect())
    }
    pub(crate) fn restore_discovery(
        &self,
        hash: &str,
        input: &mut crate::control::ModelDiscoveryInput,
    ) -> Result<()> {
        let doc = self.model_file.current.read();
        let c = doc.models[doc.model_index(hash)?].effective(&doc)?;
        c.restore(
            &mut input.base_url,
            &mut input.api_key,
            &mut input.custom_headers,
        )
    }
    pub(crate) fn provider_discovery(
        &self,
        id: &str,
        model_type: crate::model::ModelType,
    ) -> Result<crate::control::ModelDiscoveryInput> {
        let doc = self.model_file.current.read();
        let c = &doc.provider(id)?.connection;
        Ok(crate::control::ModelDiscoveryInput {
            model_type,
            base_url: c.url().into(),
            use_full_url: c.use_full_url,
            api_key: c.secrets.api_key.clone(),
            custom_headers_enabled: c.custom_headers_enabled,
            custom_headers: c.secrets.headers.clone(),
        })
    }
    pub async fn save_provider_connection(
        &self,
        id: Option<&str>,
        mut input: ProviderInput,
    ) -> Result<ProviderConnection> {
        self.change_models(|doc| {
            let name = input.name.trim().to_owned();
            let previous = id
                .map(|id| doc.provider(id).map(|p| &p.connection))
                .transpose()?;
            let mut headers = input.custom_headers.take().unwrap_or_else(|| {
                if previous.is_some() {
                    hidden_headers()
                } else {
                    json!({})
                }
            });
            if let Some(c) = previous {
                c.restore(&mut input.base_url, &mut input.api_key, &mut headers)?;
                if (input.base_url != c.url() || input.use_full_url != c.use_full_url)
                    && !c.secrets.backup_api_keys.is_empty()
                    && input.backup_api_keys.is_none()
                {
                    return Err(Error::Config(
                        "changing endpoint requires explicit backup_api_keys".into(),
                    ));
                }
                input
                    .backup_api_keys
                    .get_or_insert_with(|| c.secrets.backup_api_keys.clone());
                input
                    .max_concurrency_per_key
                    .get_or_insert(c.max_concurrency_per_key);
                input
                    .custom_headers_enabled
                    .get_or_insert(c.custom_headers_enabled);
            }
            let key = input.api_key.trim().to_owned();
            if name.is_empty()
                || key.is_empty()
                || headers == hidden_headers()
                || input.base_url.ends_with("/[redacted]")
            {
                return Err(Error::Config(
                    "provider name, endpoint and credentials are required".into(),
                ));
            }
            let backups = normalize_backup_api_keys(input.backup_api_keys.as_deref(), &key)?
                .unwrap_or_default();
            let connection = Connection::new(
                &normalize_request_url(&input.base_url)?,
                input.use_full_url,
                key,
                backups,
                input.max_concurrency_per_key.unwrap_or_default(),
                input.custom_headers_enabled.unwrap_or_default(),
                headers,
            )?;
            let id = id
                .map(str::to_owned)
                .unwrap_or_else(|| Uuid::new_v4().to_string());
            let provider = StoredProvider {
                id: id.clone(),
                name,
                connection,
            };
            if let Some(old) = doc.providers.iter_mut().find(|p| p.id == id) {
                *old = provider;
                for m in doc
                    .models
                    .iter_mut()
                    .filter(|m| m.provider_id.as_ref() == Some(&id))
                {
                    m.touch();
                }
            } else {
                doc.providers.push(provider)
            }
            Ok(doc.provider(&id)?.view(doc))
        })
        .await
    }
    pub async fn delete_provider_connection(&self, id: &str) -> Result<()> {
        self.change_models(|doc| {
            if doc.provider(id)?.view(doc).model_count != 0 {
                return Err(Error::Config(
                    "provider is still referenced by models".into(),
                ));
            }
            doc.providers.retain(|p| p.id != id);
            Ok(())
        })
        .await
    }
}

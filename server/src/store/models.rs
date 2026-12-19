//! Model CRUD and resolution of shared connections. A link never overwrites a saved standalone connection.
use super::{credentials::Connection, model_file::Document, now_ms, Store};
use crate::{
    model::{
        hidden_headers, model_hash, normalize_model_input, BackupApiKeys, ModelConfig,
        ModelConfigInput, ModelType,
    },
    Error, Result,
};
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use std::{collections::HashSet, str::FromStr};

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct StoredModel {
    pub provider_id: Option<String>,
    pub connection: Option<Connection>,
    pub sort_order: i64,
    pub display_name: String,
    pub group_name: Option<String>,
    pub model_type: ModelType,
    pub tooltip_data: String,
    pub model_id: String,
    pub reasoning_effort: Option<String>,
    pub openai_endpoint: String,
    pub openai_extra_params_enabled: bool,
    pub openai_extra_params: serde_json::Value,
    pub anthropic_extra_params_enabled: bool,
    pub anthropic_extra_params: serde_json::Value,
    pub context_window_tokens: Option<u64>,
    pub max_completion_tokens: Option<u64>,
    pub anthropic_max_tokens: Option<u64>,
    pub anthropic_thinking_effort: Option<String>,
    pub thinking_budget_tokens: Option<u64>,
    pub model_hash: String,
    pub enabled: bool,
    pub auto_disable: bool,
    pub disabled_reason: Option<String>,
    pub disabled_at_ms: Option<i64>,
    pub created_at_ms: i64,
    pub updated_at_ms: i64,
}
impl StoredModel {
    fn legacy(m: ModelConfig) -> Result<Self> {
        let connection = Connection::new(
            &m.base_url,
            m.use_full_url,
            m.api_key,
            m.backup_api_keys.as_slice().to_vec(),
            m.max_concurrency_per_key,
            m.custom_headers_enabled,
            m.custom_headers,
        )?;
        Ok(Self {
            provider_id: None,
            connection: Some(connection),
            sort_order: m.sort_order,
            display_name: m.display_name,
            group_name: m.group_name,
            model_type: m.model_type,
            tooltip_data: m.tooltip_data,
            model_id: m.model_id,
            reasoning_effort: m.reasoning_effort,
            openai_endpoint: m.openai_endpoint,
            openai_extra_params_enabled: m.openai_extra_params_enabled,
            openai_extra_params: m.openai_extra_params,
            anthropic_extra_params_enabled: m.anthropic_extra_params_enabled,
            anthropic_extra_params: m.anthropic_extra_params,
            context_window_tokens: m.context_window_tokens,
            max_completion_tokens: m.max_completion_tokens,
            anthropic_max_tokens: m.anthropic_max_tokens,
            anthropic_thinking_effort: m.anthropic_thinking_effort,
            thinking_budget_tokens: m.thinking_budget_tokens,
            model_hash: m.model_hash,
            enabled: m.enabled,
            auto_disable: m.auto_disable,
            disabled_reason: m.disabled_reason,
            disabled_at_ms: m.disabled_at_ms,
            created_at_ms: m.created_at_ms,
            updated_at_ms: m.updated_at_ms,
        })
    }
    pub fn effective<'a>(&'a self, doc: &'a Document) -> Result<&'a Connection> {
        match &self.provider_id {
            Some(id) => Ok(&doc.provider(id)?.connection),
            None => self
                .connection
                .as_ref()
                .ok_or_else(|| Error::Config("model has no connection".into())),
        }
    }
    pub fn resolve(&self, doc: &Document) -> Result<ModelConfig> {
        let c = self.effective(doc)?;
        Ok(ModelConfig {
            provider_id: self.provider_id.clone(),
            base_url: c.url().into(),
            use_full_url: c.use_full_url,
            api_key: c.secrets.api_key.clone(),
            backup_api_keys: BackupApiKeys::from_strings(c.secrets.backup_api_keys.clone()),
            max_concurrency_per_key: c.max_concurrency_per_key,
            custom_headers_enabled: c.custom_headers_enabled,
            custom_headers: c.secrets.headers.clone(),
            sort_order: self.sort_order,
            display_name: self.display_name.clone(),
            group_name: self.group_name.clone(),
            model_type: self.model_type,
            tooltip_data: self.tooltip_data.clone(),
            model_id: self.model_id.clone(),
            reasoning_effort: self.reasoning_effort.clone(),
            openai_endpoint: self.openai_endpoint.clone(),
            openai_extra_params_enabled: self.openai_extra_params_enabled,
            openai_extra_params: self.openai_extra_params.clone(),
            anthropic_extra_params_enabled: self.anthropic_extra_params_enabled,
            anthropic_extra_params: self.anthropic_extra_params.clone(),
            context_window_tokens: self.context_window_tokens,
            max_completion_tokens: self.max_completion_tokens,
            anthropic_max_tokens: self.anthropic_max_tokens,
            anthropic_thinking_effort: self.anthropic_thinking_effort.clone(),
            thinking_budget_tokens: self.thinking_budget_tokens,
            model_hash: self.model_hash.clone(),
            enabled: self.enabled,
            auto_disable: self.auto_disable,
            disabled_reason: self.disabled_reason.clone(),
            disabled_at_ms: self.disabled_at_ms,
            created_at_ms: self.created_at_ms,
            updated_at_ms: self.updated_at_ms,
        })
    }
    fn build(
        doc: &Document,
        mut input: ModelConfigInput,
        previous: Option<&Self>,
        link: Option<&str>,
        copy: Option<&Self>,
    ) -> Result<Self> {
        let source = previous.or(copy);
        let provider_id = link
            .or_else(|| source.and_then(|m| m.provider_id.as_deref()))
            .filter(|id| !id.is_empty())
            .map(str::to_owned);
        let mut connection = source.and_then(|m| m.connection.clone());
        if copy.is_some() {
            if let Some(c) = &mut connection {
                c.credential_ref = uuid::Uuid::new_v4().to_string();
            }
        }
        let detach = provider_id.is_none() && source.is_some_and(|m| m.provider_id.is_some());
        if let Some(id) = &provider_id {
            let c = &doc.provider(id)?.connection;
            use_connection(&mut input, c);
        } else if detach || copy.is_some() {
            let c = match connection.as_ref() {
                Some(c) => c,
                None => source.expect("source for detached model").effective(doc)?,
            };
            use_connection(&mut input, c);
        } else if let Some(m) = previous {
            let c = m.effective(doc)?;
            c.restore(
                &mut input.base_url,
                &mut input.api_key,
                &mut input.custom_headers,
            )?;
            let normalized = normalize_model_input(&input)?;
            let current = m.resolve(doc)?;
            if !current.backup_api_keys().is_empty()
                && input.backup_api_keys.is_none()
                && (current.request_url()? != normalized.request_url()?
                    || current.provider_type() != normalized.provider_type())
            {
                return Err(Error::Config(
                    "changing endpoint requires explicit backup_api_keys; send [] to clear".into(),
                ));
            }
            input
                .backup_api_keys
                .get_or_insert_with(|| c.secrets.backup_api_keys.clone());
            input
                .max_concurrency_per_key
                .get_or_insert(c.max_concurrency_per_key);
        }
        if input.custom_headers == hidden_headers() || input.base_url.ends_with("/[redacted]") {
            return Err(Error::Config("missing original model credentials".into()));
        }
        let input = normalize_model_input(&input)?;
        let hash = match previous {
            Some(m)
                if (m.provider_id.is_some()
                    || provider_id.is_some()
                    || (m.effective(doc)?.secrets.api_key == input.api_key
                        && m.resolve(doc)?.request_url()? == input.request_url()?))
                    && m.model_id == input.model_id
                    && m.display_name == input.display_name
                    && m.model_type == input.model_type
                    && m.openai_endpoint == input.openai_endpoint =>
            {
                m.model_hash.clone()
            }
            _ => model_hash(&input)?,
        };
        if provider_id.is_none() {
            let mut c = Connection::new(
                &input.base_url,
                input.use_full_url,
                input.api_key,
                input.backup_api_keys.unwrap_or_default(),
                input.max_concurrency_per_key.unwrap_or(0),
                input.custom_headers_enabled,
                input.custom_headers,
            )?;
            if let Some(old) = connection.filter(|old| old.secrets == c.secrets) {
                c.credential_ref = old.credential_ref;
            }
            connection = Some(c);
        }
        let now = now_ms();
        Ok(Self {
            provider_id,
            connection,
            model_hash: hash,
            created_at_ms: previous.map_or(now, |m| m.created_at_ms),
            updated_at_ms: previous.map_or(now, |m| now.max(m.updated_at_ms.saturating_add(1))),
            enabled: previous.is_none_or(|m| m.enabled),
            auto_disable: input
                .auto_disable
                .unwrap_or_else(|| previous.is_some_and(|m| m.auto_disable)),
            disabled_reason: previous.and_then(|m| m.disabled_reason.clone()),
            disabled_at_ms: previous.and_then(|m| m.disabled_at_ms),
            sort_order: input.sort_order,
            display_name: input.display_name,
            group_name: input.group_name,
            model_type: input.model_type,
            tooltip_data: input.tooltip_data,
            model_id: input.model_id,
            reasoning_effort: input.reasoning_effort,
            openai_endpoint: input.openai_endpoint,
            openai_extra_params_enabled: input.openai_extra_params_enabled,
            openai_extra_params: input.openai_extra_params,
            anthropic_extra_params_enabled: input.anthropic_extra_params_enabled,
            anthropic_extra_params: input.anthropic_extra_params,
            context_window_tokens: input.context_window_tokens,
            max_completion_tokens: input.max_completion_tokens,
            anthropic_max_tokens: input.anthropic_max_tokens,
            anthropic_thinking_effort: input.anthropic_thinking_effort,
            thinking_budget_tokens: input.thinking_budget_tokens,
        })
    }
    pub fn touch(&mut self) {
        self.updated_at_ms = now_ms().max(self.updated_at_ms.saturating_add(1));
    }
}
fn use_connection(input: &mut ModelConfigInput, c: &Connection) {
    input.base_url = c.url().into();
    input.use_full_url = c.use_full_url;
    input.api_key = c.secrets.api_key.clone();
    input.backup_api_keys = Some(c.secrets.backup_api_keys.clone());
    input.max_concurrency_per_key = Some(c.max_concurrency_per_key);
    input.custom_headers_enabled = c.custom_headers_enabled;
    input.custom_headers = c.secrets.headers.clone();
}

impl Document {
    pub fn model_index(&self, hash: &str) -> Result<usize> {
        self.models
            .iter()
            .position(|m| m.model_hash == hash)
            .ok_or_else(|| Error::RunNotFound(format!("model {hash}")))
    }
}

#[derive(Deserialize, Clone)]
pub(crate) struct ModelEdit {
    #[serde(flatten)]
    pub input: ModelConfigInput,
    #[serde(default, deserialize_with = "provider_selection")]
    pub provider_id: Option<String>,
    pub copy_from: Option<String>,
}
// An omitted provider_id leaves the association alone. Explicit null detaches it.
fn provider_selection<'de, D: serde::Deserializer<'de>>(
    d: D,
) -> std::result::Result<Option<String>, D::Error> {
    Ok(Some(Option::<String>::deserialize(d)?.unwrap_or_default()))
}
impl From<&ModelConfigInput> for ModelEdit {
    fn from(input: &ModelConfigInput) -> Self {
        Self {
            input: input.clone(),
            provider_id: None,
            copy_from: None,
        }
    }
}
impl Store {
    pub async fn models(&self) -> Result<Vec<ModelConfig>> {
        let doc = self.model_file.current.read();
        doc.models.iter().map(|m| m.resolve(&doc)).collect()
    }
    pub async fn enabled_models(&self) -> Result<Vec<ModelConfig>> {
        Ok(self
            .models()
            .await?
            .into_iter()
            .filter(|m| m.enabled)
            .collect())
    }
    pub async fn model(&self, hash: &str) -> Result<Option<ModelConfig>> {
        let doc = self.model_file.current.read();
        doc.models
            .iter()
            .find(|m| m.model_hash == hash)
            .map(|m| m.resolve(&doc))
            .transpose()
    }
    pub async fn create_model(&self, input: &ModelConfigInput) -> Result<ModelConfig> {
        Ok(self
            .create_models(std::slice::from_ref(input))
            .await?
            .remove(0))
    }
    pub async fn create_models(&self, inputs: &[ModelConfigInput]) -> Result<Vec<ModelConfig>> {
        self.create_model_edits(
            &inputs.iter().map(ModelEdit::from).collect::<Vec<_>>(),
            false,
        )
        .await
    }
    pub(super) async fn create_models_if_missing(
        &self,
        inputs: &[ModelConfigInput],
    ) -> Result<usize> {
        if inputs.is_empty() {
            return Ok(0);
        }
        Ok(self
            .create_model_edits(
                &inputs.iter().map(ModelEdit::from).collect::<Vec<_>>(),
                true,
            )
            .await?
            .len())
    }
    pub(crate) async fn create_model_edits(
        &self,
        edits: &[ModelEdit],
        skip: bool,
    ) -> Result<Vec<ModelConfig>> {
        if edits.is_empty() {
            return Err(Error::Config("at least one model is required".into()));
        }
        self.change_models(|doc| {
            let mut saved = vec![];
            for edit in edits {
                let copy = edit
                    .copy_from
                    .as_deref()
                    .map(|h| doc.model_index(h).map(|i| &doc.models[i]))
                    .transpose()?;
                let m = StoredModel::build(
                    doc,
                    edit.input.clone(),
                    None,
                    edit.provider_id.as_deref(),
                    copy,
                )?;
                if skip
                    && doc
                        .models
                        .iter()
                        .any(|existing| existing.model_hash == m.model_hash)
                {
                    continue;
                }
                saved.push(m.resolve(doc)?);
                doc.models.push(m);
            }
            Ok(saved)
        })
        .await
    }
    pub async fn update_model(&self, hash: &str, input: &ModelConfigInput) -> Result<ModelConfig> {
        self.update_model_edit(hash, &input.into()).await
    }
    pub(crate) async fn update_model_edit(
        &self,
        hash: &str,
        edit: &ModelEdit,
    ) -> Result<ModelConfig> {
        self.change_models(|doc| {
            let i = doc.model_index(hash)?;
            let next = StoredModel::build(
                doc,
                edit.input.clone(),
                Some(&doc.models[i]),
                edit.provider_id.as_deref(),
                None,
            )?;
            doc.models[i] = next;
            doc.models[i].resolve(doc)
        })
        .await
    }
    pub async fn set_model_enabled(&self, hash: &str, enabled: bool) -> Result<ModelConfig> {
        self.change_models(|doc| {
            let i = doc.model_index(hash)?;
            let m = &mut doc.models[i];
            m.enabled = enabled;
            if enabled {
                m.disabled_at_ms = None;
                m.disabled_reason = None;
            }
            m.touch();
            doc.models[i].resolve(doc)
        })
        .await
    }
    pub async fn disable_model_if_unchanged(
        &self,
        hash: &str,
        expected_updated_at_ms: i64,
        reason: &str,
    ) -> Result<bool> {
        self.change_models(|doc| {
            let Ok(i) = doc.model_index(hash) else {
                return Ok(false);
            };
            let m = &doc.models[i];
            if !m.enabled
                || !m.auto_disable
                || m.updated_at_ms != expected_updated_at_ms
                || !m.effective(doc)?.secrets.backup_api_keys.is_empty()
            {
                return Ok(false);
            }
            let m = &mut doc.models[i];
            m.enabled = false;
            m.disabled_reason = Some(reason.into());
            m.disabled_at_ms = Some(now_ms());
            m.touch();
            Ok(true)
        })
        .await
    }
    pub async fn delete_model(&self, hash: &str) -> Result<()> {
        self.change_models(|doc| {
            let i = doc.model_index(hash)?;
            doc.models.remove(i);
            Ok(())
        })
        .await
    }
    pub async fn reorder_models(&self, hashes: &[String]) -> Result<Vec<ModelConfig>> {
        self.change_models(|doc| {
            if hashes.len() != doc.models.len()
                || hashes.iter().collect::<HashSet<_>>().len() != hashes.len()
            {
                return Err(Error::Config(
                    "model configuration changed; refresh and try sorting again".into(),
                ));
            }
            let mut result = Vec::new();
            for (index, h) in hashes.iter().enumerate() {
                let i = doc.model_index(h)?;
                let m = &mut doc.models[i];
                m.sort_order = (index + 1) as i64;
                m.touch();
                result.push(doc.models[i].resolve(doc)?);
            }
            Ok(result)
        })
        .await
    }
}

const MODEL_COLUMNS: &str = r#"
    model_hash, sort_order, display_name, group_name, model_type, base_url, use_full_url, api_key, tooltip_data,
    model_id, reasoning_effort, openai_endpoint, openai_extra_params_enabled,
    openai_extra_params_json, custom_headers_enabled, custom_headers_json,
    anthropic_extra_params_enabled, anthropic_extra_params_json, context_window_tokens,
    max_completion_tokens, anthropic_max_tokens, anthropic_thinking_effort,
    thinking_budget_tokens, backup_api_keys_json, max_concurrency_per_key,
    enabled, auto_disable, disabled_reason, disabled_at_ms,
    created_at_ms, updated_at_ms
"#;

pub(super) async fn legacy_models(pool: &SqlitePool) -> Result<Vec<StoredModel>> {
    let query =
        format!("SELECT {MODEL_COLUMNS} FROM model_configs ORDER BY sort_order, display_name");
    sqlx::query(&query)
        .fetch_all(pool)
        .await?
        .into_iter()
        .map(|row| StoredModel::legacy(model_from_row(row)?))
        .collect()
}
fn model_from_row(row: sqlx::sqlite::SqliteRow) -> Result<ModelConfig> {
    Ok(ModelConfig {
        provider_id: None,
        model_hash: row.try_get("model_hash")?,
        sort_order: row.try_get("sort_order")?,
        display_name: row.try_get("display_name")?,
        group_name: row.try_get("group_name")?,
        model_type: ModelType::from_str(row.try_get("model_type")?)?,
        base_url: row.try_get("base_url")?,
        use_full_url: row.try_get("use_full_url")?,
        api_key: row.try_get("api_key")?,
        backup_api_keys: BackupApiKeys::from_strings(serde_json::from_str(
            row.try_get::<String, _>("backup_api_keys_json")?.as_str(),
        )?),
        max_concurrency_per_key: u32::try_from(row.try_get::<i64, _>("max_concurrency_per_key")?)
            .map_err(|_| {
            Error::Config("max_concurrency_per_key is out of range".into())
        })?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        auto_disable: row.try_get::<i64, _>("auto_disable")? != 0,
        disabled_reason: row.try_get("disabled_reason")?,
        disabled_at_ms: row.try_get("disabled_at_ms")?,
        tooltip_data: row.try_get("tooltip_data")?,
        model_id: row.try_get("model_id")?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        openai_endpoint: row.try_get("openai_endpoint")?,
        openai_extra_params_enabled: row.try_get("openai_extra_params_enabled")?,
        openai_extra_params: serde_json::from_str(
            row.try_get::<String, _>("openai_extra_params_json")?
                .as_str(),
        )?,
        custom_headers_enabled: row.try_get("custom_headers_enabled")?,
        custom_headers: serde_json::from_str(
            row.try_get::<String, _>("custom_headers_json")?.as_str(),
        )?,
        anthropic_extra_params_enabled: row.try_get("anthropic_extra_params_enabled")?,
        anthropic_extra_params: serde_json::from_str(
            row.try_get::<String, _>("anthropic_extra_params_json")?
                .as_str(),
        )?,
        context_window_tokens: optional_u64(&row, "context_window_tokens")?,
        max_completion_tokens: optional_u64(&row, "max_completion_tokens")?,
        anthropic_max_tokens: optional_u64(&row, "anthropic_max_tokens")?,
        anthropic_thinking_effort: row.try_get("anthropic_thinking_effort")?,
        thinking_budget_tokens: optional_u64(&row, "thinking_budget_tokens")?,
        created_at_ms: row.try_get("created_at_ms")?,
        updated_at_ms: row.try_get("updated_at_ms")?,
    })
}

fn optional_u64(row: &sqlx::sqlite::SqliteRow, column: &str) -> Result<Option<u64>> {
    row.try_get::<Option<i64>, _>(column)?
        .map(|value| {
            u64::try_from(value).map_err(|_| Error::Config(format!("{column} cannot be negative")))
        })
        .transpose()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn model_input(group_name: Option<&str>) -> ModelConfigInput {
        ModelConfigInput {
            sort_order: 0,
            display_name: "Test Model".into(),
            group_name: group_name.map(String::from),
            model_type: ModelType::OpenAi,
            base_url: "https://example.com/v1/chat/completions".into(),
            use_full_url: true,
            api_key: "test-key".into(),
            backup_api_keys: None,
            max_concurrency_per_key: None,
            tooltip_data: "Test Model".into(),
            model_id: "test-model".into(),
            reasoning_effort: None,
            openai_endpoint: crate::model::OPENAI_CHAT_ENDPOINT.into(),
            openai_extra_params_enabled: false,
            openai_extra_params: serde_json::json!({}),
            custom_headers_enabled: false,
            custom_headers: serde_json::json!({}),
            anthropic_extra_params_enabled: false,
            anthropic_extra_params: serde_json::json!({}),
            context_window_tokens: None,
            max_completion_tokens: None,
            anthropic_max_tokens: None,
            anthropic_thinking_effort: None,
            thinking_budget_tokens: None,
            auto_disable: None,
        }
    }

    /// 分组名是纯展示字段:入库时去除首尾空白、空串归一为 NULL,
    /// 更新分组名不得改变模型身份哈希。
    #[tokio::test]
    async fn group_name_round_trips_without_changing_model_identity() {
        let directory = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            directory.path().join("test.db").display()
        ))
        .await
        .unwrap();

        let created = store
            .create_model(&model_input(Some("  My Group  ")))
            .await
            .unwrap();
        assert_eq!(created.group_name.as_deref(), Some("My Group"));

        let renamed = store
            .update_model(&created.model_hash, &model_input(Some("Renamed")))
            .await
            .unwrap();
        assert_eq!(renamed.model_hash, created.model_hash);
        assert_eq!(renamed.group_name.as_deref(), Some("Renamed"));

        let cleared = store
            .update_model(&created.model_hash, &model_input(Some("   ")))
            .await
            .unwrap();
        assert_eq!(cleared.model_hash, created.model_hash);
        assert_eq!(cleared.group_name, None);
    }

    #[tokio::test]
    async fn shared_provider_rotation_and_detach_preserve_standalone_credentials() {
        let directory = tempfile::tempdir().unwrap();
        let url = format!("sqlite://{}", directory.path().join("test.db").display());
        let store = Store::connect(&url).await.unwrap();
        let mut local = model_input(None);
        local.backup_api_keys = Some(vec!["standalone-backup".into()]);
        local.auto_disable = Some(true);
        let original = store.create_model(&local).await.unwrap();
        let provider_input = serde_json::json!({
            "name":"gateway", "base_url":"https://gateway.test/v1?key=private-query",
            "api_key":"shared-one", "backup_api_keys":["shared-backup"],
            "max_concurrency_per_key":3, "custom_headers_enabled":true,
            "custom_headers":{"x-tenant":"private-header"}
        });
        let provider = store
            .save_provider_connection(None, serde_json::from_value(provider_input).unwrap())
            .await
            .unwrap();
        let mut edit = ModelEdit::from(&local);
        edit.provider_id = Some(provider.id.clone());
        let first = store
            .update_model_edit(&original.model_hash, &edit)
            .await
            .unwrap();
        assert_eq!(first.model_hash, original.model_hash);
        assert!(first.auto_disable);
        assert_eq!(first.api_key, "shared-one");
        edit.input.model_id = "gemini-model".into();
        edit.input.model_type = ModelType::Gemini;
        edit.input.reasoning_effort = Some("high".into());
        edit.input.context_window_tokens = Some(8192);
        let second = store
            .create_model_edits(&[edit], false)
            .await
            .unwrap()
            .remove(0);
        assert_eq!(second.max_concurrency_per_key, 3);
        assert_eq!(second.custom_headers["x-tenant"], "private-header");
        assert!(store
            .delete_provider_connection(&provider.id)
            .await
            .is_err());
        let mut rotation = serde_json::to_value(&provider).unwrap();
        rotation["api_key"] = "shared-two".into();
        store
            .save_provider_connection(
                Some(&provider.id),
                serde_json::from_value(rotation).unwrap(),
            )
            .await
            .unwrap();
        let file = std::fs::read_to_string(directory.path().join("models.json")).unwrap();
        for secret in [
            "shared-one",
            "shared-two",
            "shared-backup",
            "private-header",
            "private-query",
            "standalone-backup",
        ] {
            assert!(!file.contains(secret));
        }
        store.pool.close().await;
        let store = Store::connect(&url).await.unwrap();
        let models = store.models().await.unwrap();
        assert_eq!(models.len(), 2);
        for model in models {
            assert_eq!(model.api_key, "shared-two");
            assert_eq!(model.backup_api_keys(), ["shared-backup"]);
        }
        assert_eq!(
            store
                .model(&second.model_hash)
                .await
                .unwrap()
                .unwrap()
                .context_window_tokens,
            Some(8192)
        );
        let mut detach = ModelEdit::from(&local);
        detach.provider_id = Some(String::new());
        let restored = store
            .update_model_edit(&first.model_hash, &detach)
            .await
            .unwrap();
        assert_eq!(restored.api_key, local.api_key);
        assert_eq!(restored.backup_api_keys(), ["standalone-backup"]);
        store.delete_model(&second.model_hash).await.unwrap();
        store
            .delete_provider_connection(&provider.id)
            .await
            .unwrap();
        let count: i64 = sqlx::query_scalar("SELECT count(*) FROM model_credentials")
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(count, 1);
    }
}

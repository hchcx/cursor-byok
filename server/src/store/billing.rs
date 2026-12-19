use super::{now_ms, Store};
use crate::{model::pricing::Price, Result};
use serde::{de::DeserializeOwned, Serialize};
use sqlx::Row;
use std::collections::BTreeMap;
use url::Url;

#[derive(Default, Serialize)]
pub(crate) struct UsageRow {
    pub provider: String,
    pub model: String,
    pub calls: i64,
    pub missing_usage: i64,
    pub tokens: [i64; 4],
    pub price: Option<Price>,
    pub usd: Option<f64>,
}

impl Store {
    pub(crate) async fn billing_setting<T: DeserializeOwned>(
        &self,
        key: &str,
    ) -> Result<Option<(T, i64)>> {
        let row = sqlx::query_as::<_, (String, i64)>(
            "SELECT value_json,updated_at_ms FROM service_settings WHERE setting_key=?",
        )
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        row.map(|(s, time)| Ok((serde_json::from_str(&s)?, time)))
            .transpose()
    }
    pub(crate) async fn save_billing_setting<T: Serialize>(
        &self,
        key: &str,
        value: &T,
    ) -> Result<()> {
        let json = serde_json::to_string(value)?;
        let _guard = self.writes.lock().await;
        sqlx::query("INSERT INTO service_settings(setting_key,value_json,updated_at_ms) VALUES(?,?,?) ON CONFLICT(setting_key) DO UPDATE SET value_json=excluded.value_json,updated_at_ms=excluded.updated_at_ms").bind(key).bind(json).bind(now_ms()).execute(&self.pool).await?;
        Ok(())
    }
    pub(crate) async fn billed_usage(
        &self,
        start: i64,
        end: i64,
        models: Option<&str>,
        call: Option<&str>,
    ) -> Result<Vec<UsageRow>> {
        let filter = if call.is_some() {
            "call_id=?"
        } else {
            "created_at_ms>=? AND created_at_ms<? AND (? IS NULL OR model_hash IN (SELECT value FROM json_each(?)))"
        };
        let sql=format!("SELECT provider_type,provider_url,model_id,COUNT(*) AS calls,
            SUM(input_tokens IS NULL AND output_tokens IS NULL AND cache_read_tokens IS NULL AND cache_write_tokens IS NULL) AS missing,
            SUM({}) AS fresh, SUM(MAX(0,COALESCE(cache_read_tokens,0))) AS reads,
            SUM(MAX(0,COALESCE(cache_write_tokens,0))) AS writes, SUM(MAX(0,COALESCE(output_tokens,0))) AS outputs
            FROM llm_calls WHERE {filter} GROUP BY provider_type,provider_url,model_id",super::overview::fresh_input_sql());
        let query = sqlx::query(&sql);
        let query = if let Some(id) = call {
            query.bind(id)
        } else {
            query.bind(start).bind(end).bind(models).bind(models)
        };
        let mut groups = BTreeMap::new();
        for row in query.fetch_all(&self.pool).await? {
            // Use the effective historical endpoint, never current settings or a URL containing credentials.
            let provider = Url::parse(row.try_get("provider_url")?)
                .ok()
                .and_then(|url| match url.scheme() {
                    "http" | "https" => Some(url.origin().ascii_serialization()),
                    "plugin" => Some(format!(
                        "plugin://{}/{}",
                        url.host_str()?,
                        url.path_segments()?.next()?
                    )),
                    _ => None,
                })
                .unwrap_or(row.try_get("provider_type")?);
            let model: String = row.try_get("model_id")?;
            let item = groups
                .entry((provider.clone(), model.clone()))
                .or_insert_with(|| UsageRow {
                    provider,
                    model,
                    ..Default::default()
                });
            item.calls += row.try_get::<i64, _>("calls")?;
            item.missing_usage += row.try_get::<i64, _>("missing")?;
            for (count, key) in item
                .tokens
                .iter_mut()
                .zip(["fresh", "reads", "writes", "outputs"])
            {
                *count += row.try_get::<i64, _>(key)?;
            }
        }
        Ok(groups.into_values().collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn monthly_tokens_split_cache_once_and_hide_url_secrets() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::connect(&format!(
            "sqlite://{}",
            dir.path().join("test.db").display()
        ))
        .await
        .unwrap();
        for (i, protocol) in ["openai", "anthropic", "openai"].iter().enumerate() {
            sqlx::query("INSERT INTO llm_calls(call_id,run_id,conversation_id,provider_call_index,provider_type,provider_url,request_type,request_url,model_id,display_name,status,created_at_ms,message_count,tool_count,detailed,input_tokens,cache_read_tokens,cache_write_tokens,output_tokens) VALUES (?, 'r','c',0,'p','https://user:secret@example.com/v1?key=x',?,'','m','m','completed',?,1,0,0,100,30,10,5)").bind(i.to_string()).bind(protocol).bind(i as i64).execute(store.pool()).await.unwrap();
        }
        let rows = store.billed_usage(0, 2, None, None).await.unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].tokens, [160, 60, 20, 10]);
        assert_eq!(rows[0].provider, "https://example.com");
    }
}

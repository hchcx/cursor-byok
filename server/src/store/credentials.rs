//! Immutable SQLite secrets. Only random references and public URLs enter models.json.
use crate::{
    model::{hidden_headers, normalize_request_url, public_url},
    Error, Result,
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::{Sqlite, Transaction};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize, Default, PartialEq)]
pub(super) struct Secrets {
    pub api_key: String,
    pub backup_api_keys: Vec<String>,
    pub headers: Value,
    private_url: Option<String>,
    origin: String,
}

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Connection {
    pub credential_ref: String,
    pub base_url: String,
    pub use_full_url: bool,
    pub max_concurrency_per_key: u32,
    pub custom_headers_enabled: bool,
    #[serde(skip)]
    pub secrets: Secrets,
}

impl Connection {
    pub fn new(
        url: &str,
        full: bool,
        key: String,
        backups: Vec<String>,
        limit: u32,
        enabled: bool,
        headers: Value,
    ) -> Result<Self> {
        let base_url = public_url(url);
        let secrets = Secrets {
            api_key: key,
            backup_api_keys: backups,
            headers,
            private_url: (base_url != url).then(|| url.to_owned()),
            origin: origin(url)?,
        };
        Ok(Self {
            credential_ref: Uuid::new_v4().to_string(),
            base_url,
            use_full_url: full,
            max_concurrency_per_key: limit,
            custom_headers_enabled: enabled,
            secrets,
        })
    }

    pub fn url(&self) -> &str {
        self.secrets
            .private_url
            .as_deref()
            .unwrap_or(&self.base_url)
    }

    pub fn validate(&self) -> Result<()> {
        if self.secrets.api_key.trim().is_empty()
            || self.base_url != public_url(self.url())
            || self.secrets.origin != origin(self.url())?
        {
            return Err(Error::Config(
                "invalid model credential reference or endpoint".into(),
            ));
        }
        crate::model::validate_headers(&self.secrets.headers)?;
        crate::model::normalize_max_concurrency_per_key(Some(self.max_concurrency_per_key))?;
        Ok(())
    }

    /// Empty primary and an opaque header marker preserve the current values, never redirect them.
    pub fn restore(&self, url: &mut String, key: &mut String, headers: &mut Value) -> Result<()> {
        if url.trim() == self.base_url {
            *url = self.url().to_owned();
        }
        let same = origin(url)? == self.secrets.origin;
        if key.trim().is_empty() {
            if !same {
                return Err(Error::Config(
                    "a new endpoint requires an explicit API key".into(),
                ));
            }
            *key = self.secrets.api_key.clone();
        }
        if *headers == hidden_headers() {
            if !same {
                return Err(Error::Config(
                    "a new endpoint requires explicit custom headers".into(),
                ));
            }
            *headers = self.secrets.headers.clone();
        }
        Ok(())
    }

    pub async fn insert(&self, tx: &mut Transaction<'_, Sqlite>) -> Result<()> {
        sqlx::query("INSERT INTO model_credentials(id, secret_json) VALUES (?, ?)")
            .bind(&self.credential_ref)
            .bind(serde_json::to_string(&self.secrets)?)
            .execute(&mut **tx)
            .await?;
        Ok(())
    }
}

fn origin(url: &str) -> Result<String> {
    let url = normalize_request_url(url)?;
    Ok(url::Url::parse(&url)
        .map_err(|_| Error::Config("invalid model URL".into()))?
        .origin()
        .ascii_serialization())
}

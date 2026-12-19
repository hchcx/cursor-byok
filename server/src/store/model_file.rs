//! Versioned, non-secret model document. Writers always mutate a private snapshot.
use super::{
    credentials::Connection,
    models::{legacy_models, StoredModel},
    providers::StoredProvider,
    Store,
};
use crate::{Error, Result};
use parking_lot::RwLock;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    path::{Path, PathBuf},
};
use uuid::Uuid;

#[derive(Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Document {
    version: u32,
    pub models: Vec<StoredModel>,
    pub providers: Vec<StoredProvider>,
    #[serde(skip)]
    digest: String,
}

impl Document {
    fn connections(&self) -> impl Iterator<Item = &Connection> {
        self.providers
            .iter()
            .map(|p| &p.connection)
            .chain(self.models.iter().filter_map(|m| m.connection.as_ref()))
    }
    fn ids(&self) -> HashSet<String> {
        self.connections()
            .map(|c| c.credential_ref.clone())
            .collect()
    }
    fn validate(&mut self) -> Result<()> {
        if self.version != 1 {
            return Err(Error::Config("unsupported models.json version".into()));
        }
        let mut providers = HashSet::new();
        for p in &self.providers {
            if p.name.trim().is_empty() || p.id.is_empty() || !providers.insert(&p.id) {
                return Err(Error::Config("invalid or duplicate provider".into()));
            }
        }
        for c in self.connections() {
            c.validate()?;
        }
        let mut hashes = HashSet::new();
        for m in &self.models {
            if m.model_hash.is_empty() || !hashes.insert(&m.model_hash) {
                return Err(Error::Config("model configurations must be unique".into()));
            }
            m.resolve(self)?.request_url()?;
        }
        self.models.sort_by(|a, b| {
            a.sort_order
                .cmp(&b.sort_order)
                .then_with(|| a.display_name.cmp(&b.display_name))
        });
        Ok(())
    }
    async fn load(pool: &SqlitePool, bytes: &[u8]) -> Result<Self> {
        let mut doc: Self = serde_json::from_slice(bytes)
            .map_err(|_| Error::Config("invalid models.json; refusing to overwrite it".into()))?;
        doc.digest = digest(bytes);
        let rows: HashMap<String, String> =
            sqlx::query_as::<_, (String, String)>("SELECT id, secret_json FROM model_credentials")
                .fetch_all(pool)
                .await?
                .into_iter()
                .collect();
        for c in doc
            .providers
            .iter_mut()
            .map(|p| &mut p.connection)
            .chain(doc.models.iter_mut().filter_map(|m| m.connection.as_mut()))
        {
            let raw = rows.get(&c.credential_ref).ok_or_else(|| {
                Error::Config("models.json references missing credentials".into())
            })?;
            c.secrets = serde_json::from_str(raw)
                .map_err(|_| Error::Config("invalid model credentials".into()))?;
        }
        doc.validate()?;
        Ok(doc)
    }
}

pub(super) struct ModelFile {
    path: PathBuf,
    pub current: RwLock<Document>,
}

fn digest(bytes: &[u8]) -> String {
    hex::encode(Sha256::digest(bytes))
}
fn conflict() -> Error {
    Error::Config(
        "models.json already exists or changed externally; refusing to overwrite it".into(),
    )
}

// Protect the gap between committing new SQLite credentials and publishing the
// new file, including against a concurrent startup's orphan collection. Lock a
// stable sidecar rather than the file being replaced (Windows rename semantics).
fn lock_document(path: &Path) -> Result<fs::File> {
    let file = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .open(path.with_file_name(".models.lock"))?;
    file.try_lock()
        .map_err(|_| Error::Config("model configuration is being updated".into()))?;
    Ok(file)
}

impl ModelFile {
    pub async fn open(pool: &SqlitePool, database: &Path) -> Result<Self> {
        if database == Path::new(":memory:") || database.as_os_str().is_empty() {
            return Err(Error::Config(
                "model storage requires a file database".into(),
            ));
        }
        let path = database.with_file_name("models.json");
        let _lock = lock_document(&path)?;
        let (completed, pending): (bool, Option<String>) = sqlx::query_as(
            "SELECT completed, pending_digest FROM model_file_state WHERE singleton = 1",
        )
        .fetch_one(pool)
        .await?;
        if !completed && !path.try_exists()? {
            let mut doc = Document {
                version: 1,
                models: legacy_models(pool).await?,
                providers: vec![],
                digest: String::new(),
            };
            doc.validate()?;
            let bytes = serde_json::to_vec_pretty(&doc)?;
            let mut tx = pool.begin().await?;
            let claim = sqlx::query(
                "UPDATE model_file_state SET pending_digest = ?
                 WHERE singleton = 1 AND completed = 0 AND pending_digest IS ?",
            )
            .bind(digest(&bytes))
            .bind(&pending)
            .execute(&mut *tx)
            .await?;
            if claim.rows_affected() != 1 || path.try_exists()? {
                return Err(conflict());
            }
            for c in doc.connections() {
                c.insert(&mut tx).await?;
            }
            tx.commit().await?;
            write_document(&path, &bytes, None)?;
        }
        let bytes = fs::read(&path)?;
        if !completed {
            let expected: Option<String> = sqlx::query_scalar(
                "SELECT pending_digest FROM model_file_state WHERE singleton = 1",
            )
            .fetch_one(pool)
            .await?;
            if expected.as_deref() != Some(&digest(&bytes)) {
                return Err(conflict());
            }
        }
        let doc = Document::load(pool, &bytes).await?;
        if !completed {
            let mut tx = pool.begin().await?;
            let done = sqlx::query(
                "UPDATE model_file_state SET completed = 1, pending_digest = NULL
                 WHERE singleton = 1 AND pending_digest = ?",
            )
            .bind(&doc.digest)
            .execute(&mut *tx)
            .await?;
            if done.rows_affected() != 1 {
                return Err(conflict());
            }
            sqlx::query("DROP TABLE model_configs")
                .execute(&mut *tx)
                .await?;
            tx.commit().await?;
        }
        // Only after a successful read-back. A failed or interrupted edit may have
        // committed a new credential but never published its file reference.
        let mut cleanup = pool.begin().await?;
        if digest(&fs::read(&path)?) != doc.digest {
            return Err(conflict());
        }
        let ids = doc.ids();
        for id in sqlx::query_scalar::<_, String>("SELECT id FROM model_credentials")
            .fetch_all(&mut *cleanup)
            .await?
        {
            if !ids.contains(&id) {
                sqlx::query("DELETE FROM model_credentials WHERE id = ?")
                    .bind(id)
                    .execute(&mut *cleanup)
                    .await?;
            }
        }
        cleanup.commit().await?;
        Ok(Self {
            path,
            current: RwLock::new(doc),
        })
    }
}

impl Store {
    pub(super) async fn change_models<T>(
        &self,
        edit: impl FnOnce(&mut Document) -> Result<T>,
    ) -> Result<T> {
        let _writer = self.writes.lock().await;
        let file = &self.model_file;
        let _lock = lock_document(&file.path)?;
        let mut next = file.current.read().clone();
        let old = next.ids();
        let result = edit(&mut next)?;
        next.validate()?;
        let bytes = serde_json::to_vec_pretty(&next)?;
        let mut tx = self.pool.begin().await?;
        for c in next
            .connections()
            .filter(|c| !old.contains(&c.credential_ref))
        {
            c.insert(&mut tx).await?;
        }
        tx.commit().await?;
        // No await between publishing the file and swapping the cache (including cancellation).
        let current_ids = next.ids();
        if let Err(error) = write_document(&file.path, &bytes, Some(&next.digest)) {
            for id in current_ids.difference(&old) {
                let _ = sqlx::query("DELETE FROM model_credentials WHERE id = ?")
                    .bind(id)
                    .execute(&self.pool)
                    .await;
            }
            return Err(error);
        }
        next.digest = digest(&bytes);
        *file.current.write() = next;
        for id in old.difference(&current_ids) {
            if sqlx::query("DELETE FROM model_credentials WHERE id = ?")
                .bind(id)
                .execute(&self.pool)
                .await
                .is_err()
            {
                tracing::warn!("model credential cleanup deferred");
            }
        }
        Ok(result)
    }
}

fn write_document(path: &Path, bytes: &[u8], previous: Option<&str>) -> Result<()> {
    let tmp = path.with_file_name(format!(".models-{}.tmp", Uuid::new_v4()));
    let mut file = fs::OpenOptions::new()
        .create_new(true)
        .write(true)
        .open(&tmp)?;
    let result = (|| -> Result<()> {
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        if fs::read(&tmp)? != bytes {
            return Err(Error::Config("models.json verification failed".into()));
        }
        if let Some(expected) = previous {
            if digest(&fs::read(path)?) != expected {
                return Err(conflict());
            }
            fs::rename(&tmp, path)?;
        } else {
            // Atomically create without replacing an unrelated file, including on Windows.
            fs::hard_link(&tmp, path)?;
        }
        #[cfg(unix)]
        if let Some(parent) = path.parent() {
            let _ = fs::File::open(parent).and_then(|dir| dir.sync_all());
        }
        Ok(())
    })();
    let _ = fs::remove_file(tmp);
    result
}

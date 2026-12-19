//! Initializes and configures SQLite storage.
use std::{path::PathBuf, str::FromStr, sync::Arc, time::Duration};

use sqlx::{
    sqlite::{
        SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions,
        SqliteSynchronous,
    },
    SqlitePool,
};

use crate::Result;

use super::{migrations, storage::StorageMaintenance, writer::WriteCoordinator};

#[derive(Clone)]
pub struct Store {
    pub(super) model_file: Arc<super::model_file::ModelFile>,
    pub(crate) pool: SqlitePool,
    pub(crate) writes: WriteCoordinator,
    pub(crate) database_path: PathBuf,
    /// 后台压缩状态,供设置页轮询。
    pub(crate) maintenance: Arc<StorageMaintenance>,
}

impl Store {
    pub async fn connect(database_url: &str) -> Result<Self> {
        let options = SqliteConnectOptions::from_str(database_url)?
            .create_if_missing(true)
            .foreign_keys(true)
            .journal_mode(SqliteJournalMode::Wal)
            // 增量回收:删除的页在下一次 VACUUM 之后可以归还给文件系统,
            // 而不是永久留在 freelist 里让数据库只增不减。
            .auto_vacuum(SqliteAutoVacuum::Incremental)
            .synchronous(SqliteSynchronous::Full)
            .busy_timeout(Duration::from_secs(5));
        let database_path = options.get_filename().to_owned();
        let pool = SqlitePoolOptions::new()
            .max_connections(8)
            .connect_with(options)
            .await?;
        migrations::run(&pool, &database_path).await?;
        // 旧版本压缩后没有截断 WAL,遗留的 WAL 会一直占着磁盘;
        // 启动时做一次 checkpoint 把它合并回主文件并清空。
        if let Err(error) = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&pool)
            .await
        {
            tracing::warn!(%error, "WAL truncate on startup failed");
        }
        let model_file = super::model_file::ModelFile::open(&pool, &database_path).await?;
        Ok(Self {
            model_file: Arc::new(model_file),
            pool,
            writes: WriteCoordinator::default(),
            database_path,
            maintenance: Arc::default(),
        })
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

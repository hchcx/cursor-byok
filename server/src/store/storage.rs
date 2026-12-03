//! Row accounting and cleanup for disposable observability data.

use std::fs;

use serde::{Deserialize, Serialize};
use tokio::sync::Mutex;

use crate::Result;

use super::{now_ms, Store};

const MILLISECONDS_PER_DAY: i64 = 86_400_000;

#[derive(Clone, Copy, Debug, Default, Serialize)]
pub struct StatisticsStorage {
    pub call_count: i64,
    pub trace_count: i64,
    /// 数据库主文件当前字节数;清理后用它确认空间是否真的归还给了磁盘。
    pub database_bytes: u64,
    /// 回收站里可恢复的行数。
    pub trashed_count: i64,
    /// 是否还有压缩任务在后台运行。
    pub compacting: bool,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, Eq, PartialEq)]
#[serde(rename_all = "snake_case")]
pub enum StatisticsStorageScope {
    #[default]
    Details,
    All,
}

#[derive(Default)]
pub struct StorageMaintenance {
    state: Mutex<CompactionState>,
}

#[derive(Default)]
struct CompactionState {
    running: bool,
    /// 压缩期间又发生了删除,结束后需要再压缩一次。
    pending: bool,
}

impl StorageMaintenance {
    /// 请求压缩。返回 `true` 表示本次请求应该启动后台任务。
    async fn request(&self) -> bool {
        let mut state = self.state.lock().await;
        if state.running {
            state.pending = true;
            return false;
        }
        state.running = true;
        true
    }

    /// 结束一轮压缩。返回 `true` 表示还有未处理的删除,需要再做一轮。
    async fn next_round(&self) -> bool {
        let mut state = self.state.lock().await;
        if state.pending {
            state.pending = false;
            return true;
        }
        state.running = false;
        false
    }

    async fn is_compacting(&self) -> bool {
        self.state.lock().await.running
    }
}

impl Store {
    pub async fn statistics_storage(&self) -> Result<StatisticsStorage> {
        let (call_count, trace_count, trashed_count) = sqlx::query_as::<_, (i64, i64, i64)>(
            "SELECT (SELECT COUNT(*) FROM llm_calls),
                    (SELECT COUNT(*) FROM cursor_run_traces),
                    (SELECT COUNT(*) FROM trashed_llm_calls)
                      + (SELECT COUNT(*) FROM trashed_cursor_run_traces)",
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(StatisticsStorage {
            call_count,
            trace_count,
            database_bytes: self.database_bytes(),
            trashed_count,
            compacting: self.maintenance.is_compacting().await,
        })
    }

    /// 清空详细记录:请求/响应正文与追踪附件,保留调用与追踪统计行。
    pub async fn clear_statistics_storage(&self) -> Result<StatisticsStorage> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        Self::delete_details_tx(&mut transaction).await?;
        transaction.commit().await?;
        self.reclaim().await;
        self.statistics_storage().await
    }

    /// 清空全部统计数据,整体删除(不进回收站)。
    pub async fn clear_all_statistics_storage(&self) -> Result<StatisticsStorage> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        Self::stage_trace_artifact_blobs_tx(&mut transaction, None).await?;
        Self::delete_trace_rows_tx(&mut transaction, None).await?;
        sqlx::query("DELETE FROM llm_calls")
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        self.reclaim().await;
        self.statistics_storage().await
    }

    /// 只删除早于 `retention_days` 天的调用与追踪统计,最近的数据保持不动。
    pub async fn clear_statistics_storage_before(
        &self,
        retention_days: i64,
    ) -> Result<StatisticsStorage> {
        let cutoff_ms = cutoff_ms(retention_days)?;
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        Self::stage_trace_artifact_blobs_tx(&mut transaction, Some(cutoff_ms)).await?;
        Self::delete_trace_rows_tx(&mut transaction, Some(cutoff_ms)).await?;
        sqlx::query("DELETE FROM llm_calls WHERE created_at_ms < ?")
            .bind(cutoff_ms)
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        self.reclaim().await;
        self.statistics_storage().await
    }

    /// 把早于 `retention_days` 天的统计数据移入回收站,之后可以恢复。
    pub async fn trash_statistics_storage_before(
        &self,
        retention_days: i64,
    ) -> Result<StatisticsStorage> {
        let cutoff_ms = cutoff_ms(retention_days)?;
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        // 先搬移再删除;两张回收站表与源表列结构一致,可以直接 SELECT *。
        sqlx::query(
            "INSERT INTO trashed_llm_calls SELECT * FROM llm_calls WHERE created_at_ms < ?",
        )
        .bind(cutoff_ms)
        .execute(&mut *transaction)
        .await?;
        sqlx::query("DELETE FROM llm_calls WHERE created_at_ms < ?")
            .bind(cutoff_ms)
            .execute(&mut *transaction)
            .await?;
        Self::stage_trace_artifact_blobs_tx(&mut transaction, Some(cutoff_ms)).await?;
        sqlx::query(
            "INSERT INTO trashed_cursor_run_traces
             SELECT * FROM cursor_run_traces WHERE received_at_ms < ?",
        )
        .bind(cutoff_ms)
        .execute(&mut *transaction)
        .await?;
        sqlx::query("DELETE FROM cursor_run_traces WHERE received_at_ms < ?")
            .bind(cutoff_ms)
            .execute(&mut *transaction)
            .await?;
        // 追踪行移出后附件被级联删除,它们独占的 blob 也一并释放;恢复只还原汇总行。
        Self::delete_unreferenced_staged_blobs_tx(&mut transaction).await?;
        transaction.commit().await?;
        // 数据仍在回收站里,这里不压缩,避免把可恢复的内容反复搬动。
        self.statistics_storage().await
    }

    /// 把回收站里的统计数据放回统计表。
    pub async fn restore_trashed_statistics(&self) -> Result<StatisticsStorage> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        sqlx::query("INSERT OR IGNORE INTO llm_calls SELECT * FROM trashed_llm_calls")
            .execute(&mut *transaction)
            .await?;
        sqlx::query("DELETE FROM trashed_llm_calls")
            .execute(&mut *transaction)
            .await?;
        sqlx::query(
            "INSERT OR IGNORE INTO cursor_run_traces SELECT * FROM trashed_cursor_run_traces",
        )
        .execute(&mut *transaction)
        .await?;
        sqlx::query("DELETE FROM trashed_cursor_run_traces")
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        self.statistics_storage().await
    }

    /// 彻底删除回收站内容;空间在后台压缩时归还。
    pub async fn purge_trashed_statistics(&self) -> Result<StatisticsStorage> {
        let _write = self.writes.lock().await;
        let mut transaction = self.pool.begin().await?;
        sqlx::query("DELETE FROM trashed_llm_calls")
            .execute(&mut *transaction)
            .await?;
        sqlx::query("DELETE FROM trashed_cursor_run_traces")
            .execute(&mut *transaction)
            .await?;
        transaction.commit().await?;
        self.reclaim().await;
        self.statistics_storage().await
    }

    fn database_bytes(&self) -> u64 {
        fs::metadata(&self.database_path)
            .map(|metadata| metadata.len())
            .unwrap_or_default()
    }

    /// 删除详细记录:请求/响应正文与追踪附件,统计行保留。
    async fn delete_details_tx(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<()> {
        sqlx::query("DELETE FROM llm_call_requests")
            .execute(&mut **transaction)
            .await?;
        sqlx::query("DELETE FROM llm_call_response_chunks")
            .execute(&mut **transaction)
            .await?;
        Self::stage_trace_artifact_blobs_tx(transaction, None).await?;
        sqlx::query("DELETE FROM cursor_run_trace_artifacts")
            .execute(&mut **transaction)
            .await?;
        Self::delete_unreferenced_staged_blobs_tx(transaction).await?;
        Ok(())
    }

    /// 提交后在后台把删除释放的空间归还给磁盘。
    ///
    /// 库开启了 `auto_vacuum=incremental`,删除的页留在 freelist 里;只有压缩才能缩小文件。
    /// 大库上压缩要几秒到几分钟,所以放到后台,接口立即返回,前端用 `compacting` 轮询进度。
    async fn reclaim(&self) {
        if !self.maintenance.request().await {
            return;
        }
        let maintenance = self.maintenance.clone();
        let pool = self.pool.clone();
        let path = self.database_path.clone();
        tokio::spawn(async move {
            loop {
                if let Err(error) = compact(&pool, &path).await {
                    tracing::warn!(%error, "storage compaction failed");
                }
                if !maintenance.next_round().await {
                    break;
                }
            }
        });
    }

    /// 按截止时间删除追踪行及其附件。
    ///
    /// 先暂存附件 blob,再删行:追踪行删除会级联删掉 `cursor_run_trace_artifacts`,
    /// 之后就没有记录能说明哪些 blob 只被这些附件引用。
    async fn delete_trace_rows_tx(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        cutoff_ms: Option<i64>,
    ) -> Result<()> {
        Self::delete_cursor_traces_tx(transaction, cutoff_ms).await?;
        Self::delete_unreferenced_staged_blobs_tx(transaction).await
    }

    async fn delete_cursor_traces_tx(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        cutoff_ms: Option<i64>,
    ) -> Result<()> {
        match cutoff_ms {
            Some(cutoff_ms) => {
                sqlx::query("DELETE FROM cursor_run_traces WHERE received_at_ms < ?")
                    .bind(cutoff_ms)
                    .execute(&mut **transaction)
                    .await?;
            }
            None => {
                sqlx::query("DELETE FROM cursor_run_traces")
                    .execute(&mut **transaction)
                    .await?;
            }
        }
        Ok(())
    }

    /// 记录即将被删除的追踪附件 blob。`cutoff_ms` 只收集该时间点之前的附件。
    async fn stage_trace_artifact_blobs_tx(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
        cutoff_ms: Option<i64>,
    ) -> Result<()> {
        sqlx::query(
            "CREATE TEMP TABLE IF NOT EXISTS clear_statistics_blob_ids(
                blob_id BLOB PRIMARY KEY
             )",
        )
        .execute(&mut **transaction)
        .await?;
        sqlx::query("DELETE FROM clear_statistics_blob_ids")
            .execute(&mut **transaction)
            .await?;
        match cutoff_ms {
            Some(cutoff_ms) => {
                sqlx::query(
                    "INSERT OR IGNORE INTO clear_statistics_blob_ids(blob_id)
                     SELECT a.blob_id
                     FROM cursor_run_trace_artifacts a
                     JOIN cursor_run_traces t ON t.request_id = a.request_id
                     WHERE t.received_at_ms < ?",
                )
                .bind(cutoff_ms)
                .execute(&mut **transaction)
                .await?;
            }
            None => {
                sqlx::query(
                    "INSERT OR IGNORE INTO clear_statistics_blob_ids(blob_id)
                     SELECT blob_id FROM cursor_run_trace_artifacts",
                )
                .execute(&mut **transaction)
                .await?;
            }
        }
        Ok(())
    }

    async fn delete_unreferenced_staged_blobs_tx(
        transaction: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    ) -> Result<()> {
        sqlx::query(
            "DELETE FROM blobs
             WHERE blob_id IN (SELECT blob_id FROM clear_statistics_blob_ids)
               AND NOT EXISTS (
                   SELECT 1 FROM cursor_run_trace_artifacts a WHERE a.blob_id = blobs.blob_id
               )
               AND NOT EXISTS (
                   SELECT 1 FROM blob_edges e
                   WHERE e.parent_blob_id = blobs.blob_id OR e.child_blob_id = blobs.blob_id
               )",
        )
        .execute(&mut **transaction)
        .await?;
        sqlx::query("DROP TABLE clear_statistics_blob_ids")
            .execute(&mut **transaction)
            .await?;
        Ok(())
    }
}

/// 压缩数据库:重写主库后立刻截断 WAL,把删除释放的空间真正还给磁盘。
///
/// WAL 模式下 `VACUUM` 会先把整个新库写进 WAL,磁盘峰值约等于两份库;
/// 所以执行完必须 `wal_checkpoint(TRUNCATE)`,否则 WAL 会一直占着几 GB。
/// `VACUUM` 是原子事务:中途因磁盘不足失败会整体回滚,不会损坏数据。
async fn compact(pool: &sqlx::SqlitePool, path: &std::path::Path) -> Result<()> {
    let started = std::time::Instant::now();
    let before = file_bytes(path);
    let mut connection = pool.acquire().await?;
    let freelist: i64 = sqlx::query_scalar("PRAGMA freelist_count")
        .fetch_one(&mut *connection)
        .await?;
    if freelist == 0 {
        return Ok(());
    }
    sqlx::query("VACUUM").execute(&mut *connection).await?;
    drop(connection);
    if let Err(error) = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
        .execute(pool)
        .await
    {
        tracing::warn!(%error, "wal truncate after compaction failed");
    }
    tracing::info!(
        before,
        after = file_bytes(path),
        elapsed_ms = started.elapsed().as_millis() as u64,
        "storage compacted"
    );
    Ok(())
}

fn file_bytes(path: &std::path::Path) -> u64 {
    fs::metadata(path).map(|m| m.len()).unwrap_or_default()
}

fn cutoff_ms(retention_days: i64) -> Result<i64> {
    if retention_days <= 0 {
        return Err(crate::Error::Protocol(
            "retention_days must be positive".into(),
        ));
    }
    Ok(now_ms() - retention_days.saturating_mul(MILLISECONDS_PER_DAY))
}

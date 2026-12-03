//! Verifies retention cleanup only removes aged statistics.
#[path = "support/fixtures.rs"]
mod fixtures;

use cursor_server::store::Store;

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap()
        .as_millis() as i64
}

async fn insert_call(store: &Store, call_id: &str, created_at_ms: i64) {
    sqlx::query(
        "INSERT INTO llm_calls(
            call_id, run_id, conversation_id, provider_call_index, provider_type,
            provider_url, request_type, request_url, model_id, display_name,
            status, created_at_ms, message_count, tool_count, detailed
         ) VALUES (?, 'run', 'conversation', 0, 'openai', 'https://example.test',
                   'openai', 'https://example.test', 'model', 'Model', 'succeeded', ?, 0, 0, 0)",
    )
    .bind(call_id)
    .bind(created_at_ms)
    .execute(store.pool())
    .await
    .unwrap();
}

async fn insert_trace(store: &Store, request_id: &str, received_at_ms: i64) {
    sqlx::query(
        "INSERT INTO cursor_run_traces(request_id, conversation_id, route, status, received_at_ms)
         VALUES (?, 'conversation', 'local_byok', 'completed', ?)",
    )
    .bind(request_id)
    .bind(received_at_ms)
    .execute(store.pool())
    .await
    .unwrap();
}

#[tokio::test]
async fn retention_cleanup_removes_only_aged_statistics() {
    let (_directory, store) = fixtures::temp_store().await;
    let now = now_ms();
    let ninety_days_ms = 90 * 86_400_000;
    insert_call(&store, "aged-call", now - ninety_days_ms - 86_400_000).await;
    insert_call(&store, "recent-call", now).await;
    insert_trace(&store, "aged-trace", now - ninety_days_ms - 86_400_000).await;
    insert_trace(&store, "recent-trace", now).await;

    let storage = store.clear_statistics_storage_before(90).await.unwrap();
    assert_eq!(storage.call_count, 1);
    assert_eq!(storage.trace_count, 1);
    assert!(storage.database_bytes > 0);

    let remaining: Vec<String> = sqlx::query_scalar("SELECT call_id FROM llm_calls")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(remaining, ["recent-call"]);
    let traces: Vec<String> = sqlx::query_scalar("SELECT request_id FROM cursor_run_traces")
        .fetch_all(store.pool())
        .await
        .unwrap();
    assert_eq!(traces, ["recent-trace"]);
}

#[tokio::test]
async fn retention_cleanup_rejects_non_positive_days() {
    let (_directory, store) = fixtures::temp_store().await;
    assert!(store.clear_statistics_storage_before(0).await.is_err());
    assert!(store.clear_statistics_storage_before(-1).await.is_err());
}

#[tokio::test]
async fn clearing_all_statistics_reports_the_database_size() {
    let (_directory, store) = fixtures::temp_store().await;
    insert_call(&store, "call-1", now_ms()).await;
    let storage = store.clear_all_statistics_storage().await.unwrap();
    assert_eq!(storage.call_count, 0);
    assert_eq!(storage.trace_count, 0);
    assert!(storage.database_bytes > 0);
}

#[tokio::test]
async fn trashed_statistics_survive_until_restored_or_purged() {
    let (_directory, store) = fixtures::temp_store().await;
    let now = now_ms();
    let ninety_days_ms = 90 * 86_400_000;
    insert_call(&store, "aged-call", now - ninety_days_ms - 86_400_000).await;
    insert_call(&store, "recent-call", now).await;
    insert_trace(&store, "aged-trace", now - ninety_days_ms - 86_400_000).await;

    let trashed = store.trash_statistics_storage_before(90).await.unwrap();
    assert_eq!(trashed.call_count, 1);
    assert_eq!(trashed.trace_count, 0);
    assert_eq!(trashed.trashed_count, 2);

    let restored = store.restore_trashed_statistics().await.unwrap();
    assert_eq!(restored.call_count, 2);
    assert_eq!(restored.trace_count, 1);
    assert_eq!(restored.trashed_count, 0);

    let trashed_again = store.trash_statistics_storage_before(90).await.unwrap();
    assert_eq!(trashed_again.trashed_count, 2);
    let purged = store.purge_trashed_statistics().await.unwrap();
    assert_eq!(purged.trashed_count, 0);
    assert_eq!(purged.call_count, 1);
}

#[tokio::test]
async fn compaction_truncates_the_wal_instead_of_doubling_the_database() {
    let (directory, store) = fixtures::temp_store().await;
    insert_call(&store, "call-1", now_ms()).await;
    store.clear_all_statistics_storage().await.unwrap();
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(10);
    while store.statistics_storage().await.unwrap().compacting {
        assert!(
            std::time::Instant::now() < deadline,
            "compaction did not finish"
        );
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }
    // 压缩后 WAL 必须被截断,否则整个库会额外占一份磁盘。
    let wal = directory.path().join("test.db-wal");
    assert!(!wal.exists() || std::fs::metadata(&wal).unwrap().len() == 0);
}

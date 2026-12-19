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
async fn gzip_upgrade_reads_legacy_payloads_alongside_new_chunks() {
    use cursor_server::store::BlobId;
    use sqlx::migrate::Migrator;
    let directory = tempfile::tempdir().unwrap();
    let url = format!("sqlite://{}", directory.path().join("test.db").display());
    let pool = sqlx::SqlitePool::connect(&format!("{url}?mode=rwc"))
        .await
        .unwrap();
    let migrations = sqlx::migrate!("./migrations");
    Migrator {
        migrations: std::borrow::Cow::Owned(
            migrations
                .iter()
                .filter(|m| m.version <= 13)
                .cloned()
                .collect(),
        ),
        ..Migrator::DEFAULT
    }
    .run(&pool)
    .await
    .unwrap();
    sqlx::raw_sql(
        "INSERT INTO llm_calls(call_id, run_id, conversation_id, provider_call_index, provider_type,
           provider_url, request_type, request_url, model_id, display_name, status, created_at_ms,
           message_count, tool_count, detailed)
         VALUES ('legacy','r','c',0,'test','test','test','test','m','m','completed',1,0,0,1);
         INSERT INTO llm_call_requests(call_id, headers_json, body_json, byte_count)
         VALUES ('legacy', '{}', '[42]', 4);
         INSERT INTO llm_call_response_chunks(call_id, seq, received_offset_ms, data, byte_count)
         VALUES ('legacy', 0, 0, X'6162', 2);",
    ).execute(&pool).await.unwrap();
    let payload = "legacy".repeat(1024);
    let id = BlobId::digest(payload.as_bytes());
    sqlx::query("INSERT INTO blobs(blob_id, data, created_at_ms) VALUES (?, ?, 1)")
        .bind(id.as_bytes().as_slice())
        .bind(payload.as_bytes())
        .execute(&pool)
        .await
        .unwrap();
    pool.close().await;
    let store = Store::connect(&url).await.unwrap();
    let request = store.llm_call_request("legacy").await.unwrap().unwrap();
    assert_eq!(request.body, serde_json::json!([42]));
    assert_eq!(request.headers, serde_json::json!({}));
    assert_eq!(store.put_blob(payload.as_bytes(), &[]).await.unwrap(), id);
    assert_eq!(
        store.get_blob(&id).await.unwrap().unwrap(),
        payload.as_bytes()
    );
    let encoding: String = sqlx::query_scalar("SELECT encoding FROM blobs WHERE blob_id = ?")
        .bind(id.as_bytes().as_slice())
        .fetch_one(store.pool())
        .await
        .unwrap();
    assert_eq!(encoding, "raw");
    store
        .record_llm_chunk("legacy", 1, 1, payload.as_bytes(), true)
        .await
        .unwrap();
    let chunks = store.llm_call_chunks("legacy").await.unwrap();
    assert_eq!(chunks[0].data, "ab");
    assert_eq!(chunks[1].data, payload);
    assert_eq!(chunks[1].byte_count, payload.len() as i64);
}

#[tokio::test]
async fn gzip_details_preserve_original_counts_and_summary_only_trash_semantics() {
    let (_directory, store) = fixtures::temp_store().await;
    let payload = "测试".repeat(1024);
    let headers = serde_json::json!({"x-test": payload});
    let body = serde_json::json!({"message": payload});
    for (id, timestamp) in [("old", 1), ("recent", now_ms())] {
        insert_call(&store, id, timestamp).await;
        insert_trace(&store, id, timestamp).await;
        store
            .record_llm_request(id, &headers, &body, true)
            .await
            .unwrap();
        store
            .record_llm_chunk(id, 0, 5, payload.as_bytes(), true)
            .await
            .unwrap();
        store
            .add_cursor_trace_response_chunk(id, "byok_server", payload.as_bytes())
            .await
            .unwrap();
    }
    let encodings: (String, String, String) = sqlx::query_as(
        "SELECT headers_encoding, body_encoding, encoding FROM llm_call_requests
         JOIN llm_call_response_chunks USING(call_id) WHERE call_id = 'old'",
    )
    .fetch_one(store.pool())
    .await
    .unwrap();
    assert_eq!(encodings, ("gzip".into(), "gzip".into(), "gzip".into()));
    let trashed = store.trash_statistics_storage_before(90).await.unwrap();
    assert_eq!(trashed.trashed_count, 2);
    let restored = store.restore_trashed_statistics().await.unwrap();
    assert_eq!(
        (
            restored.call_count,
            restored.trace_count,
            restored.trashed_count
        ),
        (2, 2, 0)
    );
    let summary = store.llm_call("old").await.unwrap().unwrap();
    assert_eq!(summary.request_bytes, Some(body.to_string().len() as i64));
    assert_eq!(summary.response_bytes, payload.len() as i64);
    assert_eq!(
        store
            .cursor_trace("old")
            .await
            .unwrap()
            .unwrap()
            .response_bytes,
        payload.len() as i64
    );
    assert!(store.llm_call_request("old").await.unwrap().is_none());
    assert!(store.llm_call_chunks("old").await.unwrap().is_empty());
    assert!(store
        .cursor_trace_artifacts("old")
        .await
        .unwrap()
        .is_empty());
    let request = store.llm_call_request("recent").await.unwrap().unwrap();
    assert_eq!(request.headers, headers);
    assert_eq!(request.body, body);
    assert_eq!(
        store.llm_call_chunks("recent").await.unwrap()[0].data,
        payload
    );
    assert_eq!(
        store.cursor_trace_artifacts("recent").await.unwrap()[0].data,
        payload.as_bytes()
    );

    sqlx::query("UPDATE llm_call_response_chunks SET data = X'00'")
        .execute(store.pool())
        .await
        .unwrap();
    sqlx::query("UPDATE blobs SET data = X'00'")
        .execute(store.pool())
        .await
        .unwrap();
    assert!(store.llm_call_chunks("recent").await.is_err());
    assert!(store.cursor_trace_artifacts("recent").await.is_err());
    assert_eq!(store.llm_calls(10).await.unwrap().len(), 2);
    assert!(store.cursor_trace("recent").await.unwrap().is_some());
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

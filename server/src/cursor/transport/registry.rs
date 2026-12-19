//! Maps request IDs to active transport handles.

use std::{
    collections::HashMap,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc,
    },
};

use tokio::sync::{mpsc, Mutex, Notify};

use crate::{
    cursor::{
        conversation::ConversationRegistry,
        inference::{self, InferenceSessionHandle, ReplayStateCache},
        prompting::PromptCompiler,
        services::observability::CursorTraceService,
    },
    plugin::PluginRegistry,
    provider::Provider,
    search::WebCache,
    store::Store,
    Error, Result,
};

use super::{OutputHub, TransportHandle};

#[derive(Clone)]
pub struct TransportRegistry {
    inner: Arc<RegistryInner>,
}

struct RegistryInner {
    local: Mutex<HashMap<String, LocalTransport>>,
    local_inference: Mutex<HashMap<String, LocalInferenceTransport>>,
    next_generation: AtomicU64,
    upstream: Mutex<HashMap<String, UpstreamRoute>>,
    route_changed: Notify,
    store: Store,
    provider: Arc<dyn Provider>,
    traces: CursorTraceService,
    web_cache: WebCache,
    plugins: Option<PluginRegistry>,
    local_rules_dir: Option<std::path::PathBuf>,
    conversations: ConversationRegistry,
}

#[derive(Clone)]
struct LocalTransport {
    generation: u64,
    handle: TransportHandle,
}

#[derive(Clone)]
struct LocalInferenceTransport {
    generation: u64,
    handle: InferenceSessionHandle,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpstreamKind {
    Agent,
    Inference,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct UpstreamRoute {
    pub kind: UpstreamKind,
    pub generation: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TransportRoute {
    Local,
    LocalInference,
    Upstream(UpstreamRoute),
}

impl TransportRegistry {
    pub fn new(store: Store, provider: Arc<dyn Provider>, compiler: PromptCompiler) -> Self {
        Self::with_web_cache(store, provider, compiler, WebCache::default())
    }

    pub fn with_web_cache(
        store: Store,
        provider: Arc<dyn Provider>,
        compiler: PromptCompiler,
        web_cache: WebCache,
    ) -> Self {
        Self::build(store, provider, compiler, web_cache, None, None)
    }

    /// 附带本地 rules 目录的构造;编译请求上下文时会合并该目录下的 md 规则。
    pub fn with_local_rules(
        store: Store,
        provider: Arc<dyn Provider>,
        compiler: PromptCompiler,
        local_rules_dir: std::path::PathBuf,
    ) -> Self {
        Self::build(
            store,
            provider,
            compiler,
            WebCache::default(),
            None,
            Some(local_rules_dir),
        )
    }

    pub fn with_plugins(
        store: Store,
        provider: Arc<dyn Provider>,
        compiler: PromptCompiler,
        web_cache: WebCache,
        plugins: PluginRegistry,
        local_rules_dir: std::path::PathBuf,
    ) -> Self {
        Self::build(
            store,
            provider,
            compiler,
            web_cache,
            Some(plugins),
            Some(local_rules_dir),
        )
    }

    fn build(
        store: Store,
        provider: Arc<dyn Provider>,
        compiler: PromptCompiler,
        web_cache: WebCache,
        plugins: Option<PluginRegistry>,
        local_rules_dir: Option<std::path::PathBuf>,
    ) -> Self {
        Self {
            inner: Arc::new(RegistryInner {
                local: Mutex::new(HashMap::new()),
                local_inference: Mutex::new(HashMap::new()),
                next_generation: AtomicU64::new(1),
                upstream: Mutex::new(HashMap::new()),
                route_changed: Notify::new(),
                traces: CursorTraceService::new(store.clone()),
                conversations: ConversationRegistry::new(
                    store.clone(),
                    provider.clone(),
                    compiler,
                    web_cache.clone(),
                    local_rules_dir.clone(),
                ),
                store,
                provider,
                web_cache,
                plugins,
                local_rules_dir,
            }),
        }
    }

    pub fn store(&self) -> &Store {
        &self.inner.store
    }

    pub fn trace(
        &self,
        request_id: &str,
    ) -> crate::cursor::services::observability::CursorTraceRecorder {
        self.inner.traces.recorder(request_id)
    }

    pub fn web_cache(&self) -> &WebCache {
        &self.inner.web_cache
    }

    pub fn plugins(&self) -> Option<&PluginRegistry> {
        self.inner.plugins.as_ref()
    }

    pub fn conversations(&self) -> &ConversationRegistry {
        &self.inner.conversations
    }

    pub async fn get_or_create(&self, request_id: &str) -> Result<TransportHandle> {
        self.get_or_create_for_append(request_id, false).await
    }

    pub(crate) async fn get_or_create_for_append(
        &self,
        request_id: &str,
        replace_closing: bool,
    ) -> Result<TransportHandle> {
        let mut local = self.inner.local.lock().await;
        if let Some(transport) = local.get(request_id) {
            if transport.handle.accepting_appends() || !replace_closing {
                return Ok(transport.handle.clone());
            }
        }
        if self.upstream(request_id).await || self.local_inference(request_id).await.is_some() {
            return Err(Error::Protocol(
                "local Agent cannot reuse an active request_id".into(),
            ));
        }
        let replaced = local.remove(request_id);
        let (commands, receiver) = mpsc::channel(128);
        let output = Arc::new(OutputHub::default());
        let trace = self.inner.traces.recorder(request_id);
        trace.resume();
        let handle = TransportHandle::new(request_id.into(), commands, output, trace);
        let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed);
        local.insert(
            request_id.into(),
            LocalTransport {
                generation,
                handle: handle.clone(),
            },
        );
        drop(local);
        if let Some(previous) = replaced {
            previous.handle.disconnect().await;
        }
        self.inner.route_changed.notify_waiters();
        self.inner
            .conversations
            .bind_transport(handle.clone(), receiver);

        let registry = Arc::downgrade(&self.inner);
        let request_id = request_id.to_string();
        let lifecycle = handle.clone();
        tokio::spawn(async move {
            lifecycle.wait_transport_closed().await;
            if let Some(registry) = registry.upgrade() {
                let mut local = registry.local.lock().await;
                if local
                    .get(&request_id)
                    .is_some_and(|transport| transport.generation == generation)
                {
                    local.remove(&request_id);
                }
            }
        });
        Ok(handle)
    }

    pub async fn local(&self, request_id: &str) -> Option<TransportHandle> {
        self.inner
            .local
            .lock()
            .await
            .get(request_id)
            .map(|transport| transport.handle.clone())
    }

    pub async fn open_local_inference(&self, request_id: &str) -> Result<InferenceSessionHandle> {
        if request_id.is_empty() {
            return Err(Error::Protocol(
                "local RunInference requires a nonempty request_id".into(),
            ));
        }
        let local = self.inner.local.lock().await;
        let mut local_inference = self.inner.local_inference.lock().await;
        let upstream = self.inner.upstream.lock().await;
        if let Some(existing) = local_inference.get(request_id) {
            if existing.handle.accepting_appends() {
                return Ok(existing.handle.clone());
            }
        }
        if local.contains_key(request_id) || upstream.contains_key(request_id) {
            return Err(Error::Protocol(
                "local RunInference cannot reuse an active request_id".into(),
            ));
        }
        let replaced = local_inference.remove(request_id);
        let trace = self.inner.traces.recorder(request_id);
        trace.resume();
        let handle = inference::spawn_session(
            request_id.to_owned(),
            self.inner.store.clone(),
            self.inner.provider.clone(),
            self.inner.plugins.clone(),
            self.inner.local_rules_dir.clone(),
            Arc::new(ReplayStateCache::default()),
            trace,
        );
        let generation = self.inner.next_generation.fetch_add(1, Ordering::Relaxed);
        local_inference.insert(
            request_id.to_owned(),
            LocalInferenceTransport {
                generation,
                handle: handle.clone(),
            },
        );
        drop(upstream);
        drop(local_inference);
        drop(local);
        if let Some(previous) = replaced {
            previous.handle.disconnect();
        }
        self.inner.route_changed.notify_waiters();

        let registry = Arc::downgrade(&self.inner);
        let request_id_owned = request_id.to_owned();
        let lifecycle = handle.clone();
        tokio::spawn(async move {
            lifecycle.wait_closed().await;
            if let Some(registry) = registry.upgrade() {
                let mut map = registry.local_inference.lock().await;
                if map
                    .get(&request_id_owned)
                    .is_some_and(|entry| entry.generation == generation)
                {
                    map.remove(&request_id_owned);
                }
            }
        });
        Ok(handle)
    }

    pub async fn local_inference(&self, request_id: &str) -> Option<InferenceSessionHandle> {
        self.inner
            .local_inference
            .lock()
            .await
            .get(request_id)
            .map(|transport| transport.handle.clone())
    }

    pub async fn mark_upstream(
        &self,
        request_id: &str,
        kind: UpstreamKind,
    ) -> Result<UpstreamRoute> {
        let local = self.inner.local.lock().await;
        let local_inference = self.inner.local_inference.lock().await;
        let mut upstream = self.inner.upstream.lock().await;
        if request_id.is_empty()
            || local.contains_key(request_id)
            || local_inference.contains_key(request_id)
            || upstream
                .get(request_id)
                .is_some_and(|route| route.kind != kind)
        {
            return Err(Error::Protocol(
                "upstream stream cannot reuse this request_id".into(),
            ));
        }
        if let Some(route) = upstream.get(request_id) {
            return Ok(*route);
        }
        let route = UpstreamRoute {
            kind,
            generation: self.inner.next_generation.fetch_add(1, Ordering::Relaxed),
        };
        upstream.insert(request_id.into(), route);
        self.inner.route_changed.notify_waiters();
        Ok(route)
    }

    pub async fn upstream(&self, request_id: &str) -> bool {
        self.upstream_route(request_id).await.is_some()
    }

    pub async fn upstream_route(&self, request_id: &str) -> Option<UpstreamRoute> {
        self.inner.upstream.lock().await.get(request_id).copied()
    }

    pub async fn wait_route(&self, request_id: &str) -> TransportRoute {
        loop {
            let changed = self.inner.route_changed.notified();
            tokio::pin!(changed);
            changed.as_mut().enable();
            if self.inner.local.lock().await.contains_key(request_id) {
                return TransportRoute::Local;
            }
            if self
                .inner
                .local_inference
                .lock()
                .await
                .contains_key(request_id)
            {
                return TransportRoute::LocalInference;
            }
            if let Some(route) = self.upstream_route(request_id).await {
                return TransportRoute::Upstream(route);
            }
            changed.await;
        }
    }

    pub fn finish_upstream(&self, request_id: String, generation: u64) {
        let registry = Arc::downgrade(&self.inner);
        tokio::spawn(async move {
            let Some(registry) = registry.upgrade() else {
                return;
            };
            let mut upstream = registry.upstream.lock().await;
            if upstream
                .get(&request_id)
                .is_some_and(|route| route.generation == generation)
            {
                upstream.remove(&request_id);
            }
        });
    }

    pub async fn shutdown(&self) {
        self.inner.conversations.shutdown().await;
        let handles = std::mem::take(&mut *self.inner.local.lock().await);
        let inference_handles = std::mem::take(&mut *self.inner.local_inference.lock().await);
        self.inner.upstream.lock().await.clear();
        for transport in handles.into_values() {
            transport.handle.disconnect().await;
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                transport.handle.wait_transport_closed(),
            )
            .await;
        }
        for transport in inference_handles.into_values() {
            transport.handle.disconnect();
            let _ = tokio::time::timeout(
                std::time::Duration::from_secs(2),
                transport.handle.wait_closed(),
            )
            .await;
        }
    }
}

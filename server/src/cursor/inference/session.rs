use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    time::Duration,
};

use bytes::Bytes;
use prost::Message;
use tokio::sync::{mpsc, Mutex, Notify};
use tokio_util::sync::CancellationToken;

use crate::{
    cursor::{
        protocol::{
            connect::{self, ConnectCode, ConnectStreamError},
            inference::{
                run_inference_client_message::Message as ClientPayload,
                run_inference_server_message::Message as ServerPayload, InferenceRequestedModel,
                RunInferenceClientMessage, RunInferenceHeartbeat, RunInferenceInvocationEnd,
                RunInferenceInvocationError, RunInferenceInvokeModel, RunInferenceRunRequest,
                RunInferenceServerMessage, REFUSAL_UNSPECIFIED,
            },
        },
        services::observability::CursorTraceRecorder,
        transport::{OrderedInbox, OutputHub},
    },
    plugin::PluginRegistry,
    provider::Provider,
    store::Store,
    Error, Result,
};

use super::{
    request::{build_model_invocation, ReplayStateCache},
    response::stream_provider_invocation,
    run_ready::{build_run_ready, resolve_model, resolve_subagent_models, ResolvedInferenceModel},
};

const HEARTBEAT_INTERVAL: Duration = Duration::from_secs(15);

#[derive(Clone)]
pub struct InferenceSessionHandle {
    inner: Arc<SessionHandleInner>,
}

struct SessionHandleInner {
    request_id: String,
    inbox: Mutex<OrderedInbox<Bytes>>,
    commands: mpsc::UnboundedSender<Bytes>,
    output: Arc<OutputHub>,
    cancel: CancellationToken,
    closed: AtomicBool,
    subscribed: AtomicBool,
    closed_notify: Notify,
    trace: CursorTraceRecorder,
}

impl InferenceSessionHandle {
    pub fn request_id(&self) -> &str {
        &self.inner.request_id
    }

    pub fn trace(&self) -> &CursorTraceRecorder {
        &self.inner.trace
    }

    pub fn subscribe(&self) -> mpsc::UnboundedReceiver<Bytes> {
        self.inner.subscribed.store(true, Ordering::Release);
        self.inner.output.subscribe()
    }

    pub fn accepting_appends(&self) -> bool {
        !self.inner.closed.load(Ordering::Acquire) && !self.inner.cancel.is_cancelled()
    }

    pub async fn append(&self, seqno: i64, payload: Bytes) -> Result<()> {
        if seqno < 0 {
            return Err(Error::Protocol(
                "RunInference append_seqno cannot be negative".into(),
            ));
        }
        if !self.accepting_appends() {
            return Err(Error::Protocol("RunInference session is closed".into()));
        }
        let mut inbox = self.inner.inbox.lock().await;
        for (sequence, ready) in inbox.push(seqno, payload) {
            self.inner.trace.request("bidi_request", ready.clone(), serde_json::json!({"append_seqno":sequence,"accepted":true,"route_outcome":"local","protocol":"RunInference"}));
            self.inner
                .commands
                .send(ready)
                .map_err(|_| Error::Protocol("RunInference session channel closed".into()))?;
        }
        Ok(())
    }

    pub fn disconnect(&self) {
        self.inner.cancel.cancel();
    }

    pub async fn wait_closed(&self) {
        let closed = self.inner.closed_notify.notified();
        if !self.inner.closed.load(Ordering::Acquire) {
            closed.await;
        }
    }

    fn mark_closed(&self) {
        if !self.inner.closed.swap(true, Ordering::AcqRel) {
            self.inner.output.close();
            self.inner.closed_notify.notify_waiters();
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub fn spawn_session(
    request_id: String,
    store: Store,
    provider: Arc<dyn Provider>,
    plugins: Option<PluginRegistry>,
    local_rules_dir: Option<PathBuf>,
    replay_cache: Arc<ReplayStateCache>,
    trace: CursorTraceRecorder,
) -> InferenceSessionHandle {
    let (tx, rx) = mpsc::unbounded_channel();
    let output = Arc::new(OutputHub::default());
    let cancel = CancellationToken::new();
    let handle = InferenceSessionHandle {
        inner: Arc::new(SessionHandleInner {
            request_id: request_id.clone(),
            inbox: Mutex::new(OrderedInbox::starting_at(0)),
            commands: tx,
            output,
            cancel,
            closed: AtomicBool::new(false),
            subscribed: AtomicBool::new(false),
            closed_notify: Notify::new(),
            trace,
        }),
    };

    let runner = handle.clone();
    tokio::spawn(async move {
        run_session(
            runner,
            rx,
            store,
            provider,
            plugins,
            local_rules_dir,
            replay_cache,
        )
        .await;
    });

    handle
}

struct SessionEmitter {
    output: Arc<OutputHub>,
    next_seq: parking_lot::Mutex<u64>,
    last_client_seq: AtomicU64,
}

impl SessionEmitter {
    fn new(output: Arc<OutputHub>) -> Self {
        Self {
            output,
            next_seq: parking_lot::Mutex::new(1),
            last_client_seq: AtomicU64::new(0),
        }
    }

    fn record_client_seq(&self, seq: u64) {
        if seq > 0 {
            self.last_client_seq.fetch_max(seq, Ordering::AcqRel);
        }
    }

    fn emit_message(&self, payload: ServerPayload) -> bool {
        // Serialize sequence allocation with delivery across parallel invocations.
        let mut next = self.next_seq.lock();
        let seq = *next;
        *next += 1;
        let message = RunInferenceServerMessage {
            message: Some(payload),
            seq,
        };
        match connect::encode_message(&message) {
            Ok(frame) => self.output.emit(frame),
            Err(_) => false,
        }
    }

    fn emit_heartbeat(&self) -> bool {
        self.emit_message(ServerPayload::Heartbeat(RunInferenceHeartbeat {
            accepts_speculative_invocations: false,
            accepts_compressed_speculative_invocations: false,
            client_seq_acked: self.last_client_seq.load(Ordering::Acquire),
        }))
    }

    fn finish_ok(&self) {
        let _seq = self.next_seq.lock();
        let _ = self.output.emit(connect::encode_end_stream());
        self.output.close();
    }

    fn finish_error(&self, code: ConnectCode, message: String) {
        let _seq = self.next_seq.lock();
        let error = ConnectStreamError {
            code,
            message,
            details: Vec::new(),
        };
        if let Ok(frame) = connect::encode_error_end_stream(&error) {
            let _ = self.output.emit(frame);
        }
        self.output.close();
    }
}

async fn run_session(
    handle: InferenceSessionHandle,
    mut rx: mpsc::UnboundedReceiver<Bytes>,
    store: Store,
    provider: Arc<dyn Provider>,
    plugins: Option<PluginRegistry>,
    local_rules_dir: Option<PathBuf>,
    replay_cache: Arc<ReplayStateCache>,
) {
    let emitter = Arc::new(SessionEmitter::new(handle.inner.output.clone()));
    // The session owns all child tokens. Register before spawning so a queued
    // cancellation cannot overtake its invocation. Keep IDs until FinishRun
    // to suppress duplicate requests even after their stream has ended.
    let mut invocations = HashMap::new();
    let mut resolved_model: Option<ResolvedInferenceModel> = None;
    let mut conversation_id = String::new();
    let mut call_counter = 0;

    let heartbeat_emitter = emitter.clone();
    let heartbeat_cancel = handle.inner.cancel.clone();
    let heartbeat_task = tokio::spawn(async move {
        let mut interval = tokio::time::interval(HEARTBEAT_INTERVAL);
        interval.tick().await;
        loop {
            tokio::select! {
                _ = heartbeat_cancel.cancelled() => break,
                _ = interval.tick() => {
                    if !heartbeat_emitter.emit_heartbeat() {
                        break;
                    }
                }
            }
        }
    });

    let subscribe_deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let raw = tokio::select! {
            biased;
            _ = handle.inner.cancel.cancelled() => {
                break;
            }
            _ = tokio::time::sleep_until(subscribe_deadline), if !handle.inner.subscribed.load(Ordering::Acquire) => {
                if !handle.inner.subscribed.load(Ordering::Acquire) { break; }
                continue;
            },
            msg = rx.recv() => match msg {
                Some(bytes) => bytes,
                None => break,
            }
        };

        let client_msg = match RunInferenceClientMessage::decode(raw.as_ref()) {
            Ok(msg) => msg,
            Err(error) => {
                tracing::warn!(
                    request_id = handle.request_id(),
                    %error,
                    "failed to decode RunInferenceClientMessage"
                );
                emitter.finish_error(
                    ConnectCode::InvalidArgument,
                    format!("invalid RunInferenceClientMessage: {error}"),
                );
                break;
            }
        };

        emitter.record_client_seq(client_msg.append_seq);

        match client_msg.message {
            Some(ClientPayload::RunRequest(_)) if resolved_model.is_some() => {
                emitter.finish_error(ConnectCode::InvalidArgument, "duplicate RunRequest".into());
                break;
            }
            Some(ClientPayload::RunRequest(req)) => {
                match handle_run_request(
                    &req,
                    &store,
                    plugins.as_ref(),
                    local_rules_dir.as_deref(),
                    &emitter,
                )
                .await
                {
                    Ok(resolved) => {
                        conversation_id = req.conversation_id;
                        resolved_model = Some(resolved);
                    }
                    Err(error) => {
                        let code = match &error {
                            Error::RunNotFound(_) => ConnectCode::NotFound,
                            Error::Protocol(_) | Error::Config(_) => ConnectCode::InvalidArgument,
                            _ => ConnectCode::Internal,
                        };
                        emitter.finish_error(code, error.to_string());
                        break;
                    }
                }
            }
            Some(ClientPayload::InvokeModel(invoke)) => {
                let Some(parent) = resolved_model.clone() else {
                    emitter.emit_message(ServerPayload::InvocationEnd(RunInferenceInvocationEnd {
                        invocation_id: invoke.invocation_id,
                        error: Some(RunInferenceInvocationError {
                            code: 9,
                            message: "RunInference InvokeModel received before RunRequest".into(),
                            details: Vec::new(),
                            refusal: REFUSAL_UNSPECIFIED,
                        }),
                        delta_refused: None,
                    }));
                    continue;
                };
                if invoke.invocation_id.is_empty() {
                    emitter
                        .finish_error(ConnectCode::InvalidArgument, "missing invocation_id".into());
                    break;
                }
                let std::collections::hash_map::Entry::Vacant(slot) =
                    invocations.entry(invoke.invocation_id.clone())
                else {
                    continue;
                };
                let child_cancel = handle.inner.cancel.child_token();
                slot.insert(child_cancel.clone());
                call_counter += 1;
                let call_index = call_counter;
                spawn_invocation(
                    handle.request_id().to_owned(),
                    conversation_id.clone(),
                    call_index,
                    invoke,
                    parent,
                    store.clone(),
                    provider.clone(),
                    plugins.clone(),
                    replay_cache.clone(),
                    emitter.clone(),
                    child_cancel,
                );
            }
            Some(ClientPayload::CancelInvocation(cancel)) => {
                if let Some(token) = invocations.get(&cancel.invocation_id) {
                    token.cancel();
                }
            }
            Some(ClientPayload::ResolveSubagentModels(req)) => {
                if let Some(parent) = &resolved_model {
                    match resolve_subagent_models(&req, parent, &store).await {
                        Ok(resolved) => {
                            let _ = emitter
                                .emit_message(ServerPayload::SubagentModelsResolved(resolved));
                        }
                        Err(error) => {
                            tracing::warn!(
                                request_id = handle.request_id(),
                                %error,
                                "failed to resolve subagent models"
                            );
                        }
                    }
                }
            }
            Some(ClientPayload::ClientHeartbeat(_)) => {
                let _ = emitter.emit_heartbeat();
            }
            Some(ClientPayload::FinishRun(_)) => {
                handle.inner.cancel.cancel();
                emitter.finish_ok();
                break;
            }
            Some(
                ClientPayload::AgentEvent(_)
                | ClientPayload::RunRequestLog(_)
                | ClientPayload::ClientFirstCallTimings(_)
                | ClientPayload::DeltaBaseSeed(_)
                | ClientPayload::Resume(_),
            )
            | None => {}
        }
    }

    heartbeat_task.abort();
    handle.inner.cancel.cancel();
    handle.mark_closed();
}

async fn handle_run_request(
    req: &RunInferenceRunRequest,
    store: &Store,
    plugins: Option<&PluginRegistry>,
    local_rules_dir: Option<&Path>,
    emitter: &SessionEmitter,
) -> Result<ResolvedInferenceModel> {
    let requested = req.requested_model.as_ref().ok_or_else(|| {
        Error::Protocol("RunInferenceRunRequest is missing requested_model".into())
    })?;
    let resolved = resolve_model(requested, store, plugins).await?;
    let ready = build_run_ready(requested, &resolved, store, local_rules_dir).await?;
    if !emitter.emit_message(ServerPayload::RunReady(Box::new(ready))) {
        return Err(Error::Protocol(
            "failed to emit RunInferenceRunReady on closed output".into(),
        ));
    }
    Ok(resolved)
}

#[allow(clippy::too_many_arguments)]
fn spawn_invocation(
    run_id: String,
    conversation_id: String,
    call_index: u64,
    invoke: RunInferenceInvokeModel,
    parent: ResolvedInferenceModel,
    store: Store,
    provider: Arc<dyn Provider>,
    plugins: Option<PluginRegistry>,
    replay_cache: Arc<ReplayStateCache>,
    emitter: Arc<SessionEmitter>,
    child_cancel: CancellationToken,
) {
    let invocation_id = invoke.invocation_id.clone();
    tokio::spawn(async move {
        let mut invoke = invoke;
        let effective = async {
            invoke.request = crate::cursor::protocol::inference::decode_stream_request(
                invoke.request.take(),
                invoke.compressed_request.take().as_ref(),
            )?;
            resolve_invocation_model(&invoke, &parent, &store, plugins.as_ref()).await
        }
        .await;
        match effective {
            Ok(resolved) => {
                match build_model_invocation(
                    &run_id,
                    &conversation_id,
                    call_index,
                    &invoke,
                    &resolved,
                    &replay_cache,
                ) {
                    Ok(model_invocation) => {
                        let stream: crate::provider::ProviderStream = if child_cancel.is_cancelled()
                        {
                            Box::pin(futures_util::stream::empty())
                        } else {
                            provider.stream(model_invocation, child_cancel.clone())
                        };
                        let emit_handle = emitter.clone();
                        stream_provider_invocation(
                            invocation_id.clone(),
                            resolved.model_hash.clone(),
                            resolved.context_window_tokens,
                            stream,
                            replay_cache,
                            move |payload| emit_handle.emit_message(payload),
                            child_cancel,
                        )
                        .await;
                    }
                    Err(error) => {
                        let _ = emitter.emit_message(ServerPayload::InvocationEnd(
                            RunInferenceInvocationEnd {
                                invocation_id: invocation_id.clone(),
                                error: Some(RunInferenceInvocationError {
                                    code: 3,
                                    message: error.to_string(),
                                    details: Vec::new(),
                                    refusal: REFUSAL_UNSPECIFIED,
                                }),
                                delta_refused: None,
                            },
                        ));
                    }
                }
            }
            Err(error) => {
                let _ =
                    emitter.emit_message(ServerPayload::InvocationEnd(RunInferenceInvocationEnd {
                        invocation_id: invocation_id.clone(),
                        error: Some(RunInferenceInvocationError {
                            code: 5,
                            message: error.to_string(),
                            details: Vec::new(),
                            refusal: REFUSAL_UNSPECIFIED,
                        }),
                        delta_refused: None,
                    }));
            }
        }
    });
}

async fn resolve_invocation_model(
    invoke: &RunInferenceInvokeModel,
    parent: &ResolvedInferenceModel,
    store: &Store,
    plugins: Option<&PluginRegistry>,
) -> Result<ResolvedInferenceModel> {
    let override_req = invoke
        .request
        .as_ref()
        .and_then(|req| {
            req.requested_model.clone().or_else(|| {
                req.model_id
                    .as_deref()
                    .filter(|id| !id.is_empty() && *id != parent.model_hash)
                    .map(|id| InferenceRequestedModel {
                        model_id: id.to_owned(),
                        max_mode: false,
                        parameters: Vec::new(),
                        built_in_model: false,
                    })
            })
        })
        .filter(|req| !req.model_id.is_empty() && req.model_id != parent.model_hash);

    if let Some(requested) = override_req {
        if super::is_local_model_id(&requested.model_id, store).await? {
            return resolve_model(&requested, store, plugins).await;
        }
    }
    Ok(parent.clone())
}

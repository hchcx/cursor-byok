//! Runs isolated, text-only local Tasks for the Cursor agent.
//!
//! A local Task answers exactly one prompt with the model the user already
//! configured. It reuses the parent Run's identity and the existing provider
//! stream: the provider call is recorded under the parent Run with its own
//! unique `call_id`, and no persisted Run is created. Nothing here can reach a
//! shell, the filesystem, MCP, the browser, a nested Task, or an external CLI,
//! and there is no automatic retry.
use std::{sync::Arc, time::Duration};

use futures_util::StreamExt;
use tokio::sync::{OwnedSemaphorePermit, Semaphore};
use tokio_util::sync::CancellationToken;

use crate::{
    model::{
        ContentPart, ModelInvocation, ModelRequest, ModelSpec, ProjectedContent, ProjectedMessage,
        PromptSpec, Role,
    },
    provider::{ModelEvent, Provider},
};

/// Hard ceiling for one local Task prompt.
const MAX_PROMPT_BYTES: usize = 64 * 1024;
/// Hard ceiling for the text handed back to the parent tool result.
const MAX_OUTPUT_BYTES: usize = 64 * 1024;
/// Single fixed budget covering both the in-flight slot wait and model streaming.
const TASK_TIMEOUT: Duration = Duration::from_secs(180);
const TRUNCATION_MARKER: &str = "\n...[truncated]";

const CANCELLED: &str = "local task was cancelled";
const TIMED_OUT: &str = "local task timed out";
const MODEL_FAILED: &str = "local task model call failed";
const TOOL_CALL: &str = "local task expected a text answer but the model requested a tool call";
const NO_END: &str = "local task ended without a final response";
const EMPTY_OUTPUT: &str = "local task produced no text";
const PROMPT_EMPTY: &str = "local task prompt is empty";
const MODEL_MISSING: &str = "local task model is not configured";

/// Everything a local Task needs from its parent. The caller fills all five
/// fields: the parent Run identity, the unique `call_id` used for the recorded
/// provider call, the selected configured model, and the prompt to analyse.
pub(crate) struct LocalTaskInput {
    pub run_id: String,
    pub conversation_id: String,
    pub call_id: String,
    pub model_id: String,
    pub prompt: String,
}

/// Bounds queued and in-flight local Tasks and runs them against a provider.
///
/// `admit` reserves an outstanding-task slot without waiting. `run` holds it
/// through completion and acquires a worker slot before touching the model.
/// At most `concurrency` Tasks run and another `concurrency` can be queued.
/// Every guard is released on completion, cancellation, or timeout.
#[derive(Clone)]
pub(crate) struct LocalTaskScheduler {
    provider: Arc<dyn Provider>,
    queued: Arc<Semaphore>,
    inflight: Arc<Semaphore>,
}

impl LocalTaskScheduler {
    pub fn new(provider: Arc<dyn Provider>, concurrency: usize) -> Self {
        // A zero limit would reject every task; keep at least one usable slot.
        let concurrency = concurrency.max(1);
        Self {
            provider,
            queued: Arc::new(Semaphore::new(concurrency * 2)),
            inflight: Arc::new(Semaphore::new(concurrency)),
        }
    }

    /// Reserves a queue slot without waiting. `None` means the scheduler is
    /// full and the caller must reject or retry the task itself.
    pub fn admit(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.queued).try_acquire_owned().ok()
    }

    /// Runs one text-only local Task and returns its trimmed answer.
    ///
    /// The admission guard is held for the entire task. Cancellation wins over
    /// model progress, and the same fixed deadline covers the in-flight wait and
    /// streaming. Errors are deliberately coarse: provider failures never leak
    /// credentials or HTTP response bodies into the parent tool result.
    pub async fn run(
        &self,
        input: LocalTaskInput,
        admission: OwnedSemaphorePermit,
        cancellation: CancellationToken,
    ) -> Result<String, String> {
        let _admission = admission;
        let prompt = validate(&input)?;
        let invocation = build_invocation(&input, prompt);

        // A child token aborts this task's own provider stream without
        // cancelling the parent Run.
        let local_cancellation = cancellation.child_token();
        let deadline = tokio::time::Instant::now() + TASK_TIMEOUT;
        let result = tokio::select! {
            biased;
            _ = cancellation.cancelled() => Err(CANCELLED.to_owned()),
            result = self.run_until(deadline, invocation, &local_cancellation) => result,
        };
        local_cancellation.cancel();
        result
    }

    async fn run_until(
        &self,
        deadline: tokio::time::Instant,
        invocation: ModelInvocation,
        cancellation: &CancellationToken,
    ) -> Result<String, String> {
        let _inflight =
            match tokio::time::timeout_at(deadline, Arc::clone(&self.inflight).acquire_owned())
                .await
            {
                Ok(Ok(permit)) => permit,
                Ok(Err(_)) => return Err(MODEL_FAILED.to_owned()),
                Err(_) => return Err(TIMED_OUT.to_owned()),
            };

        let stream = self.provider.stream(invocation, cancellation.clone());
        futures_util::pin_mut!(stream);
        let mut text = String::new();
        let mut truncated = false;
        let mut finished = false;
        loop {
            let next = tokio::select! {
                biased;
                _ = cancellation.cancelled() => return Err(CANCELLED.to_owned()),
                next = tokio::time::timeout_at(deadline, stream.next()) => match next {
                    Ok(next) => next,
                    Err(_) => return Err(TIMED_OUT.to_owned()),
                },
            };
            match next {
                None => break,
                Some(Err(_)) => return Err(MODEL_FAILED.to_owned()),
                Some(Ok(_)) if finished => {}
                Some(Ok(ModelEvent::TextDelta(delta))) => {
                    if !truncated {
                        truncated = append_capped(&mut text, &delta);
                    }
                }
                Some(Ok(
                    ModelEvent::ToolCallStart { .. }
                    | ModelEvent::ToolCallArgumentsDelta { .. }
                    | ModelEvent::ToolCallEnd { .. },
                )) => return Err(TOOL_CALL.to_owned()),
                // Poll through EOF so the provider can finalize the call after Done.
                Some(Ok(ModelEvent::Done(_))) => finished = true,
                Some(Ok(_)) => {}
            }
        }
        if !finished {
            return Err(NO_END.to_owned());
        }
        let mut output = text.trim().to_owned();
        if output.is_empty() {
            return Err(EMPTY_OUTPUT.to_owned());
        }
        if truncated {
            output.push_str(TRUNCATION_MARKER);
        }
        Ok(output)
    }
}

fn validate(input: &LocalTaskInput) -> Result<&str, String> {
    let prompt = input.prompt.trim();
    if prompt.is_empty() {
        return Err(PROMPT_EMPTY.to_owned());
    }
    if prompt.len() > MAX_PROMPT_BYTES {
        return Err(format!(
            "local task prompt exceeds the {MAX_PROMPT_BYTES} byte limit"
        ));
    }
    if input.model_id.trim().is_empty() {
        return Err(MODEL_MISSING.to_owned());
    }
    Ok(prompt)
}

fn build_invocation(input: &LocalTaskInput, prompt: &str) -> ModelInvocation {
    ModelInvocation {
        call_id: input.call_id.clone(),
        run_id: input.run_id.clone(),
        conversation_id: input.conversation_id.clone(),
        provider_call_index: 0,
        request: ModelRequest {
            prompt: PromptSpec {
                instructions: String::new(),
                tools: Vec::new(),
            },
            model: ModelSpec::new(input.model_id.trim().to_owned()),
            history: vec![ProjectedMessage {
                message_id: format!("local-task:{}", input.call_id),
                role: Role::User,
                content: ProjectedContent::Parts(vec![ContentPart::Text {
                    text: prompt.to_owned(),
                }]),
            }],
        },
    }
}

/// Appends `delta` while keeping room for the truncation marker.
/// Returns `true` once the budget is exhausted.
fn append_capped(buffer: &mut String, delta: &str) -> bool {
    let budget = MAX_OUTPUT_BYTES.saturating_sub(TRUNCATION_MARKER.len());
    let remaining = budget.saturating_sub(buffer.len());
    if remaining == 0 {
        return true;
    }
    if delta.len() <= remaining {
        buffer.push_str(delta);
        false
    } else {
        let end = floor_char_boundary(delta, remaining);
        buffer.push_str(&delta[..end]);
        true
    }
}

/// Largest char boundary of `value` that does not exceed `max` bytes.
fn floor_char_boundary(value: &str, max: usize) -> usize {
    if max >= value.len() {
        return value.len();
    }
    let mut end = max;
    while end > 0 && !value.is_char_boundary(end) {
        end -= 1;
    }
    end
}

#[cfg(test)]
mod tests {
    use std::sync::{
        atomic::{AtomicBool, Ordering},
        Mutex,
    };

    use tokio::sync::Barrier;

    use crate::{
        provider::{FinishReason, ProviderStream},
        Error,
    };

    use super::*;

    #[derive(Clone)]
    enum Behavior {
        Text(String),
        TextWithTail(Arc<AtomicBool>),
        ToolCall,
        EndWithoutDone,
        Pending,
        Failure,
        Barrier(Arc<BarrierProbe>),
    }

    struct BarrierProbe {
        barrier: Barrier,
        reached: AtomicBool,
    }

    struct FakeProvider {
        behavior: Behavior,
        captured: Arc<Mutex<Option<ModelInvocation>>>,
    }

    impl FakeProvider {
        fn new(behavior: Behavior) -> (Arc<Self>, Arc<Mutex<Option<ModelInvocation>>>) {
            let captured = Arc::new(Mutex::new(None));
            (
                Arc::new(Self {
                    behavior,
                    captured: Arc::clone(&captured),
                }),
                captured,
            )
        }
    }

    impl Provider for FakeProvider {
        fn stream(
            &self,
            invocation: ModelInvocation,
            cancellation: CancellationToken,
        ) -> ProviderStream {
            *self.captured.lock().unwrap() = Some(invocation);
            let behavior = self.behavior.clone();
            Box::pin(async_stream::stream! {
                match behavior {
                    Behavior::Text(text) => {
                        yield Ok(ModelEvent::TextDelta(text));
                        yield Ok(ModelEvent::Done(FinishReason::Stop));
                    }
                    Behavior::TextWithTail(finalized) => {
                        yield Ok(ModelEvent::TextDelta("finished".into()));
                        yield Ok(ModelEvent::Done(FinishReason::Stop));
                        assert!(!cancellation.is_cancelled());
                        finalized.store(true, Ordering::SeqCst);
                    }
                    Behavior::ToolCall => {
                        yield Ok(ModelEvent::ToolCallStart {
                            index: 0,
                            call_id: "call-1".into(),
                            name: "run_terminal_cmd".into(),
                        });
                    }
                    Behavior::EndWithoutDone => {}
                    Behavior::Pending => {
                        cancellation.cancelled().await;
                    }
                    Behavior::Failure => {
                        yield Err(Error::Provider(
                            "HTTP 401 Authorization: Bearer secret-key".into(),
                        ));
                    }
                    Behavior::Barrier(probe) => {
                        let released = tokio::time::timeout(
                            Duration::from_secs(5),
                            probe.barrier.wait(),
                        )
                        .await;
                        if released.is_ok() {
                            probe.reached.store(true, Ordering::SeqCst);
                            yield Ok(ModelEvent::TextDelta("parallel".into()));
                            yield Ok(ModelEvent::Done(FinishReason::Stop));
                        } else {
                            yield Err(Error::Provider("barrier timeout".into()));
                        }
                    }
                }
            })
        }
    }

    fn input(prompt: &str) -> LocalTaskInput {
        LocalTaskInput {
            run_id: "run-1".into(),
            conversation_id: "conversation-1".into(),
            call_id: "call-1".into(),
            model_id: "model-hash".into(),
            prompt: prompt.into(),
        }
    }

    #[tokio::test]
    async fn runs_text_only_prompt_under_the_parent_run_identity() {
        let (provider, captured) = FakeProvider::new(Behavior::Text("  analysis result  ".into()));
        let scheduler = LocalTaskScheduler::new(provider, 1);

        let output = scheduler
            .run(
                input("summarise"),
                scheduler.admit().expect("capacity available"),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert_eq!(output, "analysis result");
        let invocation = captured.lock().unwrap().clone().unwrap();
        assert_eq!(invocation.call_id, "call-1");
        assert_eq!(invocation.run_id, "run-1");
        assert_eq!(invocation.conversation_id, "conversation-1");
        assert_eq!(invocation.provider_call_index, 0);
        assert_eq!(invocation.request.model.model_id, "model-hash");
        assert!(invocation.request.prompt.instructions.is_empty());
        assert!(invocation.request.prompt.tools.is_empty());
        assert_eq!(invocation.request.history.len(), 1);
        assert_eq!(invocation.request.history[0].role, Role::User);
        assert_eq!(
            invocation.request.history[0].content,
            ProjectedContent::Parts(vec![ContentPart::Text {
                text: "summarise".into()
            }])
        );
    }

    #[tokio::test]
    async fn polls_the_provider_tail_before_reporting_success() {
        let finalized = Arc::new(AtomicBool::new(false));
        let (provider, _) = FakeProvider::new(Behavior::TextWithTail(Arc::clone(&finalized)));
        let scheduler = LocalTaskScheduler::new(provider, 1);
        let output = scheduler
            .run(
                input("tail"),
                scheduler.admit().unwrap(),
                CancellationToken::new(),
            )
            .await
            .unwrap();
        assert_eq!(output, "finished");
        assert!(finalized.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn admission_never_waits_and_bounds_pending_tasks() {
        let (provider, _) = FakeProvider::new(Behavior::Text("unused".into()));
        let scheduler = LocalTaskScheduler::new(provider, 2);

        let pending: Vec<_> = (0..4).map(|_| scheduler.admit().expect("slot")).collect();
        assert!(scheduler.admit().is_none());

        let mut pending = pending;
        drop(pending.pop());
        assert!(scheduler.admit().is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn runs_in_flight_tasks_in_parallel_up_to_the_limit() {
        let probe = Arc::new(BarrierProbe {
            barrier: Barrier::new(2),
            reached: AtomicBool::new(false),
        });
        let (provider, _) = FakeProvider::new(Behavior::Barrier(Arc::clone(&probe)));
        let scheduler = LocalTaskScheduler::new(provider, 2);

        let first = scheduler.clone();
        let second = scheduler.clone();
        let a = tokio::spawn(async move {
            let admission = first.admit().expect("first slot");
            first
                .run(input("first"), admission, CancellationToken::new())
                .await
        });
        let b = tokio::spawn(async move {
            let admission = second.admit().expect("second slot");
            second
                .run(input("second"), admission, CancellationToken::new())
                .await
        });

        assert_eq!(a.await.unwrap().unwrap(), "parallel");
        assert_eq!(b.await.unwrap().unwrap(), "parallel");
        assert!(probe.reached.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn queued_task_does_not_contact_the_provider_until_a_worker_is_free() {
        let (provider, captured) = FakeProvider::new(Behavior::Text("finished".into()));
        let scheduler = LocalTaskScheduler::new(provider, 1);
        let running = Arc::clone(&scheduler.inflight)
            .acquire_owned()
            .await
            .unwrap();
        let queued = scheduler.run(
            input("wait"),
            scheduler.admit().unwrap(),
            CancellationToken::new(),
        );
        tokio::pin!(queued);
        assert!(futures_util::poll!(queued.as_mut()).is_pending());
        assert!(captured.lock().unwrap().is_none());
        drop(running);
        assert_eq!(queued.await.unwrap(), "finished");
    }

    #[tokio::test]
    async fn cancellation_wins_and_releases_the_slot() {
        let (provider, _) = FakeProvider::new(Behavior::Pending);
        let scheduler = LocalTaskScheduler::new(provider, 1);
        let cancellation = CancellationToken::new();
        let runner = scheduler.clone();
        let token = cancellation.clone();

        let task = tokio::spawn(async move {
            let admission = runner.admit().expect("slot");
            runner.run(input("wait"), admission, token).await
        });
        tokio::time::sleep(Duration::from_millis(20)).await;
        cancellation.cancel();

        assert_eq!(task.await.unwrap().unwrap_err(), CANCELLED);
        assert!(scheduler.admit().is_some());
    }

    #[tokio::test]
    async fn tool_events_fail_the_local_task() {
        let (provider, _) = FakeProvider::new(Behavior::ToolCall);
        let scheduler = LocalTaskScheduler::new(provider, 1);

        let error = scheduler
            .run(
                input("go"),
                scheduler.admit().expect("slot"),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();

        assert_eq!(error, TOOL_CALL);
    }

    #[tokio::test]
    async fn streams_ending_without_done_fail_the_local_task() {
        let (provider, _) = FakeProvider::new(Behavior::EndWithoutDone);
        let scheduler = LocalTaskScheduler::new(provider, 1);

        let error = scheduler
            .run(
                input("go"),
                scheduler.admit().expect("slot"),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();

        assert_eq!(error, NO_END);
    }

    #[tokio::test]
    async fn provider_failures_do_not_leak_http_or_credentials() {
        let (provider, _) = FakeProvider::new(Behavior::Failure);
        let scheduler = LocalTaskScheduler::new(provider, 1);

        let error = scheduler
            .run(
                input("go"),
                scheduler.admit().expect("slot"),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();

        assert_eq!(error, MODEL_FAILED);
        assert!(!error.contains("secret-key"));
        assert!(!error.contains("Authorization"));
    }

    #[tokio::test]
    async fn oversized_prompts_are_rejected_before_the_model_call() {
        let (provider, captured) = FakeProvider::new(Behavior::Text("unused".into()));
        let scheduler = LocalTaskScheduler::new(provider, 1);
        let prompt = "a".repeat(MAX_PROMPT_BYTES + 1);

        let error = scheduler
            .run(
                input(&prompt),
                scheduler.admit().expect("slot"),
                CancellationToken::new(),
            )
            .await
            .unwrap_err();

        assert!(error.contains("prompt"));
        assert!(captured.lock().unwrap().is_none());
    }

    #[tokio::test]
    async fn output_is_capped_at_the_byte_budget() {
        let (provider, _) = FakeProvider::new(Behavior::Text("x".repeat(MAX_OUTPUT_BYTES * 2)));
        let scheduler = LocalTaskScheduler::new(provider, 1);

        let output = scheduler
            .run(
                input("summarise"),
                scheduler.admit().expect("slot"),
                CancellationToken::new(),
            )
            .await
            .unwrap();

        assert!(output.len() <= MAX_OUTPUT_BYTES);
        assert!(output.ends_with(TRUNCATION_MARKER));
    }

    #[test]
    fn utf8_truncation_keeps_char_boundaries() {
        assert_eq!(floor_char_boundary("中a", 1), 0);
        assert_eq!(floor_char_boundary("中a", 3), 3);
        assert_eq!(floor_char_boundary("abc", 99), 3);

        let mut buffer = String::new();
        assert!(append_capped(&mut buffer, &"中".repeat(MAX_OUTPUT_BYTES)));
        assert!(buffer.len() <= MAX_OUTPUT_BYTES - TRUNCATION_MARKER.len());
    }
}

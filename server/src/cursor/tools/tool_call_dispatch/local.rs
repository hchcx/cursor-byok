//! Dispatches server-local Tool calls.

use crate::{model::ToolCall, Error, Result};

use super::ToolStart;
use crate::cursor::{
    protocol::proto::agent::v1 as pb,
    tools::{
        compat,
        local_task::{LocalTaskInput, LocalTaskScheduler},
        runtime::{now_ms, CursorToolRuntime, ExecContext, ExecStage, PendingExec},
        tool_call_result::{self as result, ToolCompletion, ToolResultSender},
    },
};

pub(super) fn start(call: &ToolCall, message_index: usize) -> Result<ToolStart> {
    Ok(ToolStart {
        messages: Vec::new(),
        completion: Some(result::local(call, message_index)?),
    })
}

pub(super) fn subagents_disabled(call: &ToolCall) -> Result<ToolStart> {
    Ok(ToolStart {
        messages: Vec::new(),
        completion: Some(result::subagents_disabled(call)?),
    })
}

pub(in crate::cursor::tools) fn is_local_task(call: &ToolCall) -> bool {
    call.name.eq_ignore_ascii_case("Task")
        && call
            .arguments
            .get("executor")
            .and_then(serde_json::Value::as_str)
            == Some("local")
}

pub(in crate::cursor::tools) async fn start_local_task(
    runtime: &CursorToolRuntime,
    results: &ToolResultSender,
    scheduler: Option<&LocalTaskScheduler>,
    call: &ToolCall,
    context: &ExecContext,
    message_index: usize,
) -> Result<Option<ToolStart>> {
    let (Some(scheduler), Some(run_id)) = (scheduler, context.local_task_run_id.as_deref()) else {
        return Err(Error::Protocol(
            "local Task is available only in Multitask with CURSOR_BYOK_LOCAL_TASK_WORKERS enabled"
                .into(),
        ));
    };
    if call
        .arguments
        .get("run_in_background")
        .is_some_and(|value| value.as_bool() != Some(false))
    {
        return Err(Error::Protocol(
            "local Task must run in the foreground".into(),
        ));
    }
    if call
        .arguments
        .get("resume")
        .is_some_and(|value| value.as_str() != Some(""))
        || call
            .arguments
            .get("file_attachments")
            .is_some_and(|value| !value.as_array().is_some_and(Vec::is_empty))
    {
        return Err(Error::Protocol(
            "local Task accepts only text; resume and file attachments are unavailable".into(),
        ));
    }
    let prompt = call
        .arguments
        .get("prompt")
        .and_then(serde_json::Value::as_str)
        .filter(|prompt| !prompt.trim().is_empty())
        .ok_or_else(|| Error::Protocol("local Task is missing a prompt".into()))?;
    let model_id = call
        .arguments
        .get("model")
        .and_then(serde_json::Value::as_str)
        .filter(|id| !id.trim().is_empty())
        .ok_or_else(|| Error::Protocol("local Task has no configured model".into()))?;

    let Some((id, cancellation)) = runtime
        .reserve_local_task(&call.call_id, message_index)
        .await?
    else {
        return Ok(None);
    };
    let pending = PendingExec {
        call: call.clone(),
        context: context.clone(),
        started_at_ms: now_ms(),
        stdout: String::new(),
        stderr: String::new(),
        stage: ExecStage::Direct,
    };
    let Some(admission) = scheduler.admit() else {
        let completion = runtime
            .finish_local_task(&call.call_id, message_index, id)
            .await
            .map(|cancelled| {
                complete_task(
                    pending,
                    id,
                    Err(if cancelled {
                        "local task was cancelled".into()
                    } else {
                        "local Task queue is full".into()
                    }),
                )
            });
        return Ok(completion.map(|completion| ToolStart {
            messages: Vec::new(),
            completion: Some(completion),
        }));
    };
    let input = LocalTaskInput {
        run_id: run_id.to_owned(),
        conversation_id: context.conversation_id.clone(),
        call_id: format!("{run_id}:local-task:{id}"),
        model_id: model_id.to_owned(),
        prompt: prompt.to_owned(),
    };
    let scheduler = scheduler.clone();
    let runtime = runtime.clone();
    let results = results.clone();
    tokio::spawn(async move {
        let result = scheduler.run(input, admission, cancellation).await;
        if let Some(cancelled) = runtime
            .finish_local_task(&pending.call.call_id, message_index, id)
            .await
        {
            let result = if cancelled {
                Err("local task was cancelled".into())
            } else {
                result
            };
            results.send(complete_task(pending, id, result));
        }
    });
    Ok(Some(ToolStart {
        messages: Vec::new(),
        completion: None,
    }))
}

fn complete_task(pending: PendingExec, id: u32, outcome: Result<String, String>) -> ToolCompletion {
    let call = pending.call.clone();
    let result = match outcome {
        Ok(text) => pb::subagent_result::Result::Success(pb::SubagentSuccess {
            agent_id: format!("local:{id}"),
            final_message: Some(text),
            ..Default::default()
        }),
        Err(error) => pb::subagent_result::Result::Error(pb::SubagentError {
            agent_id: None,
            error,
        }),
    };
    result::from_exec(
        pending,
        &pb::exec_client_message::Message::SubagentResult(pb::SubagentResult {
            result: Some(result),
        }),
    )
    .unwrap_or_else(|_| {
        compat::failure_with_message(&call, "could not deliver local Task result".into())
    })
}

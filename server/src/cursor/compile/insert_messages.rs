//! Compiles non-interrupting runtime information into append-only Messages.
use std::collections::BTreeMap;

use crate::cursor::protocol::proto::agent::v1 as pb;

pub(super) const FOLLOW_UP: &str = concat!(
    "Perform any necessary follow-up actions in response to the subagent completion above. ",
    "If no follow-up work is needed, no further action is required. ",
    "If you mention an agent or subagent in your response, link it with the `[Name](id)` ",
    "Don't use generic label such as `[agent]`, `[worker]`, or `[subagent]`. ",
    "For cloud subagents, when the agent has edited code, link to `[Review](bc-id#changes)`, ",
    "or, if you know the exact added and deleted line counts, `[Review +A −D](bc-id#changes)`, ",
    "replacing A and D with those counts. Never write A or D literally. ",
    "Use `[Try Live](bc-id#desktop)` only when the agent used computer use. ",
    "Don't repeat the same confirmation every time."
);

pub(super) const SHELL_FOLLOW_UP: &str = concat!(
    "Briefly inform the user about the task result and perform any follow-up actions (if needed). ",
    "If there's no follow-ups needed, don't explicitly say that."
);

#[derive(Debug)]
pub(super) struct Projection {
    pub context: String,
    pub turn_user: pb::UserMessage,
}

pub(super) fn project(
    action: &pb::BackgroundTaskCompletionAction,
    mode: i32,
) -> Option<Projection> {
    if action.completions.is_empty() {
        tracing::debug!("ignoring empty background task completion action");
        return None;
    }

    let mut completions = BTreeMap::new();
    let mut has_shell = false;
    let mut has_subagent = false;
    for completion in &action.completions {
        let kind = match pb::BackgroundTaskKind::try_from(completion.kind) {
            Ok(kind) if kind != pb::BackgroundTaskKind::Unspecified => kind,
            _ => {
                tracing::warn!(
                    kind = completion.kind,
                    "ignoring background completion with unknown kind"
                );
                continue;
            }
        };
        let reason = match pb::BackgroundTaskCompletionReason::try_from(completion.reason) {
            Ok(reason) => reason,
            Err(_) => {
                tracing::warn!(
                    reason = completion.reason,
                    "ignoring background completion with unknown reason"
                );
                continue;
            }
        };
        if reason != pb::BackgroundTaskCompletionReason::TaskFinished {
            tracing::debug!(task_id = %completion.task_id, "ignoring non-terminal background completion");
            continue;
        }
        if completion.task_id.is_empty() || completion.title.is_empty() {
            tracing::warn!("ignoring incomplete background task completion");
            continue;
        }
        let status = match pb::BackgroundTaskStatus::try_from(completion.status) {
            Ok(status) if status != pb::BackgroundTaskStatus::Unspecified => status,
            _ => {
                tracing::warn!(
                    status = completion.status,
                    "ignoring background completion with unknown status"
                );
                continue;
            }
        };
        let agent_id = match kind {
            pb::BackgroundTaskKind::Shell => None,
            pb::BackgroundTaskKind::Subagent => {
                let Some(agent_id) = completion
                    .subagent_id
                    .as_deref()
                    .filter(|id| !id.is_empty())
                else {
                    tracing::warn!(task_id = %completion.task_id, "ignoring subagent completion without subagent_id");
                    continue;
                };
                Some(agent_id)
            }
            pb::BackgroundTaskKind::Unspecified => unreachable!(),
        };
        let Some(tool_call_id) = completion
            .tool_call_id
            .as_deref()
            .filter(|id| !id.is_empty())
        else {
            tracing::warn!(task_id = %completion.task_id, "ignoring background completion without tool_call_id");
            continue;
        };
        has_shell |= kind == pb::BackgroundTaskKind::Shell;
        has_subagent |= kind == pb::BackgroundTaskKind::Subagent;
        let task_identity = agent_id.unwrap_or(&completion.task_id);
        let identity = format!("{}:{task_identity}:{tool_call_id}", kind.as_str_name());
        let context = completion_context(completion, kind, agent_id, status);
        // A late duplicate of the same finish notification must be idempotent:
        // keep the newest payload and still emit exactly one completion entry.
        if completions
            .insert(identity.clone(), (completion, context))
            .is_some()
        {
            tracing::warn!(identity, "overriding duplicate background task completion");
        }
    }

    let Some((first, _)) = completions.values().next() else {
        tracing::debug!("ignoring background task notification without a terminal completion");
        return None;
    };
    let text = match (has_shell, has_subagent) {
        (true, false) => SHELL_FOLLOW_UP.into(),
        (false, true) => FOLLOW_UP.into(),
        (true, true) => format!("{SHELL_FOLLOW_UP}\n\n{FOLLOW_UP}"),
        (false, false) => unreachable!(),
    };
    Some(Projection {
        context: completions
            .values()
            .map(|(_, context)| context.as_str())
            .collect::<Vec<_>>()
            .join("\n\n"),
        turn_user: pb::UserMessage {
            text,
            message_id: format!(
                "background-completed:{}",
                completions.keys().cloned().collect::<Vec<_>>().join(":")
            ),
            mode,
            is_simulated_msg: Some(true),
            simulated_msg_reason: Some(pb::SimulatedMsgReason::BackgroundTaskCompletion as i32),
            simulated_message_metadata: Some(pb::user_message::SimulatedMessageMetadata {
                title: Some(first.title.clone()),
                task_id: Some(first.task_id.clone()),
                ..Default::default()
            }),
            ..Default::default()
        },
    })
}

fn completion_context(
    completion: &pb::BackgroundTaskCompletion,
    kind: pb::BackgroundTaskKind,
    agent_id: Option<&str>,
    status: pb::BackgroundTaskStatus,
) -> String {
    let mut fields = vec![
        format!(
            "kind: {}",
            match kind {
                pb::BackgroundTaskKind::Shell => "shell",
                pb::BackgroundTaskKind::Subagent => "subagent",
                pb::BackgroundTaskKind::Unspecified => unreachable!(),
            }
        ),
        format!("status: {}", status_name(status)),
        format!("task_id: {}", completion.task_id),
        format!("title: {}", completion.title),
    ];
    optional_field(
        &mut fields,
        "tool_call_id",
        completion.tool_call_id.as_deref(),
    );
    optional_field(&mut fields, "agent_id", agent_id);
    optional_field(&mut fields, "detail", completion.detail.as_deref());
    optional_field(
        &mut fields,
        "output_path",
        completion.output_path.as_deref(),
    );
    optional_field(&mut fields, "thread_id", completion.thread_id.as_deref());
    format!(
        "<system_notification>\nThe following task has finished. If you were already aware, ignore this notification and do not restate prior responses.\n\n<task>\n{}\n</task>\n</system_notification>",
        fields.join("\n")
    )
}

fn optional_field(fields: &mut Vec<String>, name: &str, value: Option<&str>) {
    if let Some(value) = value.filter(|value| !value.is_empty()) {
        fields.push(format!("{name}: {value}"));
    }
}

fn status_name(status: pb::BackgroundTaskStatus) -> &'static str {
    match status {
        pb::BackgroundTaskStatus::Success => "success",
        pb::BackgroundTaskStatus::Error => "error",
        pb::BackgroundTaskStatus::Aborted => "aborted",
        pb::BackgroundTaskStatus::Unspecified => unreachable!(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn completion(
        kind: pb::BackgroundTaskKind,
        status: pb::BackgroundTaskStatus,
        task_id: &str,
        agent_id: Option<&str>,
        tool_call_id: &str,
        detail: &str,
    ) -> pb::BackgroundTaskCompletion {
        pb::BackgroundTaskCompletion {
            task_id: task_id.into(),
            kind: kind as i32,
            status: status as i32,
            title: format!("title {task_id}"),
            detail: Some(detail.into()),
            reason: pb::BackgroundTaskCompletionReason::TaskFinished as i32,
            subagent_id: agent_id.map(str::to_string),
            tool_call_id: Some(tool_call_id.into()),
            ..Default::default()
        }
    }

    #[test]
    fn finished_completions_keep_status_and_a_stable_identity() {
        let action = pb::BackgroundTaskCompletionAction {
            request_context: None,
            completions: vec![
                completion(
                    pb::BackgroundTaskKind::Subagent,
                    pb::BackgroundTaskStatus::Success,
                    "child-a",
                    Some("agent-a"),
                    "call-a",
                    "child a done",
                ),
                completion(
                    pb::BackgroundTaskKind::Subagent,
                    pb::BackgroundTaskStatus::Error,
                    "child-b",
                    Some("agent-b"),
                    "call-b",
                    "child b failed",
                ),
                completion(
                    pb::BackgroundTaskKind::Shell,
                    pb::BackgroundTaskStatus::Aborted,
                    "shell-c",
                    None,
                    "call-c",
                    "terminated_by_user",
                ),
            ],
        };

        let projection = project(&action, pb::AgentMode::Multitask as i32).unwrap();
        assert_eq!(
            projection.turn_user.message_id,
            concat!(
                "background-completed:",
                "BACKGROUND_TASK_KIND_SHELL:shell-c:call-c:",
                "BACKGROUND_TASK_KIND_SUBAGENT:agent-a:call-a:",
                "BACKGROUND_TASK_KIND_SUBAGENT:agent-b:call-b"
            )
        );
        assert!(projection.context.contains("status: success"));
        assert!(projection.context.contains("status: error"));
        assert!(projection.context.contains("status: aborted"));
        assert!(projection.context.contains("agent_id: agent-a"));
        assert!(projection.context.contains("agent_id: agent-b"));
        assert!(projection.context.contains("task_id: shell-c"));
        assert!(!projection.context.contains("agent_id: shell-c"));

        let retry = project(&action, pb::AgentMode::Multitask as i32).unwrap();
        assert_eq!(retry.turn_user.message_id, projection.turn_user.message_id);
        assert_eq!(retry.context, projection.context);
    }

    #[test]
    fn duplicate_finish_notifications_are_projected_once() {
        let duplicate = completion(
            pb::BackgroundTaskKind::Subagent,
            pb::BackgroundTaskStatus::Success,
            "child-a",
            Some("agent-a"),
            "call-a",
            "child a done",
        );
        let action = pb::BackgroundTaskCompletionAction {
            request_context: None,
            completions: vec![duplicate.clone(), duplicate],
        };

        let projection = project(&action, pb::AgentMode::Agent as i32).unwrap();
        assert_eq!(
            projection.turn_user.message_id,
            "background-completed:BACKGROUND_TASK_KIND_SUBAGENT:agent-a:call-a"
        );
        assert_eq!(projection.context.matches("task_id: child-a").count(), 1);
    }

    #[test]
    fn task_progress_is_not_a_finished_completion() {
        let mut progress = completion(
            pb::BackgroundTaskKind::Subagent,
            pb::BackgroundTaskStatus::Success,
            "child-a",
            Some("agent-a"),
            "call-a",
            "still working",
        );
        progress.reason = pb::BackgroundTaskCompletionReason::TaskProgress as i32;
        let action = pb::BackgroundTaskCompletionAction {
            request_context: None,
            completions: vec![progress],
        };

        assert!(project(&action, pb::AgentMode::Multitask as i32).is_none());
    }
}

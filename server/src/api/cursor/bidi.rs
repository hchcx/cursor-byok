//! Accepts ordered Cursor Bidi append requests and routes them by request_id.
use std::borrow::Cow;

use bytes::Bytes;
use prost::Message;

use crate::{
    cursor::{
        conversation::TransportCommand,
        protocol::{
            events,
            inference::{
                run_inference_client_message::Message as InferenceClientPayload,
                RunInferenceClientMessage, RunInferenceRunRequest,
            },
            proto::{agent::v1 as agent, aiserver::v1 as ai},
        },
        transport::{TransportParent, TransportRegistry},
    },
    Error, Result,
};

pub struct DecodedAppend {
    pub request_id: String,
    pub seqno: i64,
    pub message: agent::AgentClientMessage,
}

impl DecodedAppend {
    pub fn model_id(&self) -> Option<&str> {
        let agent::agent_client_message::Message::RunRequest(request) =
            self.message.message.as_ref()?
        else {
            return None;
        };
        request
            .requested_model
            .as_ref()
            .map(|model| model.model_id.as_str())
            .filter(|model| !model.is_empty())
            .or_else(|| {
                request
                    .model_details
                    .as_ref()
                    .map(|model| model.model_id.as_str())
                    .filter(|model| !model.is_empty())
            })
    }

    pub fn conversation_id(&self) -> Option<&str> {
        let agent::agent_client_message::Message::RunRequest(request) =
            self.message.message.as_ref()?
        else {
            return None;
        };
        request.conversation_id.as_deref()
    }

    pub fn is_background_task_completion(&self) -> bool {
        let Some(agent::agent_client_message::Message::RunRequest(request)) =
            self.message.message.as_ref()
        else {
            return false;
        };
        matches!(
            request
                .action
                .as_ref()
                .and_then(|action| action.action.as_ref()),
            Some(agent::conversation_action::Action::BackgroundTaskCompletionAction(_))
        )
    }

    pub fn trace_metadata(&self) -> serde_json::Value {
        let Some(message) = self.message.message.as_ref() else {
            return serde_json::json!({
                "append_seqno": self.seqno,
                "message_type": "empty",
            });
        };
        let agent::agent_client_message::Message::RunRequest(request) = message else {
            return serde_json::json!({
                "append_seqno": self.seqno,
                "message_type": client_message_type(message),
            });
        };
        let (action_type, history_messages, history_images) = request
            .action
            .as_ref()
            .and_then(|action| action.action.as_ref())
            .map(|action| match action {
                agent::conversation_action::Action::UserMessageAction(action) => {
                    let history = action.conversation_history.as_ref();
                    (
                        "user_message",
                        history.map_or(0, |history| history.messages.len()),
                        history.map_or(0, history_image_count),
                    )
                }
                agent::conversation_action::Action::BackgroundTaskCompletionAction(_) => {
                    ("background_task_completion", 0, 0)
                }
                agent::conversation_action::Action::ExecutePlanAction(_) => ("execute_plan", 0, 0),
                agent::conversation_action::Action::SummarizeAction(_) => ("summarize", 0, 0),
                _ => ("other", 0, 0),
            })
            .unwrap_or(("none", 0, 0));
        let state = request.conversation_state.as_ref();
        serde_json::json!({
            "append_seqno": self.seqno,
            "message_type": "run_request",
            "conversation_id": request.conversation_id,
            "model_id": self.model_id(),
            "action_type": action_type,
            "conversation_history_messages": history_messages,
            "conversation_history_images": history_images,
            "root_message_count": state.map_or(0, |state| state.root_prompt_messages_json.len()),
            "turn_count": state.map_or(0, |state| state.turns.len()),
            "prefetched_blob_count": request.pre_fetched_blobs.len(),
        })
    }
}

fn client_message_type(message: &agent::agent_client_message::Message) -> &'static str {
    use agent::agent_client_message::Message;
    match message {
        Message::RunRequest(_) => "run_request",
        Message::ExecClientMessage(_) => "exec_client_message",
        Message::ExecClientControlMessage(_) => "exec_client_control_message",
        Message::KvClientMessage(_) => "kv_client_message",
        Message::ConversationAction(_) => "conversation_action",
        Message::InteractionResponse(_) => "interaction_response",
        Message::ClientHeartbeat(_) => "client_heartbeat",
        Message::PrewarmRequest(_) => "prewarm_request",
    }
}

fn history_image_count(history: &agent::ConversationHistory) -> usize {
    use agent::{
        conversation_history_message::Message,
        conversation_history_tool_result_content::Content as ToolContent,
        conversation_history_user_content::Content as UserContent,
    };
    history
        .messages
        .iter()
        .map(|message| match message.message.as_ref() {
            Some(Message::User(user)) => user
                .content
                .iter()
                .filter(|content| matches!(content.content, Some(UserContent::Image(_))))
                .count(),
            Some(Message::Tool(tool)) => tool
                .content
                .iter()
                .filter(|content| matches!(content.content, Some(ToolContent::Image(_))))
                .count(),
            _ => 0,
        })
        .sum()
}

pub fn request_id(request: &ai::BidiAppendRequest) -> Result<&str> {
    request
        .request_id
        .as_ref()
        .map(|id| id.request_id.as_str())
        .filter(|id| !id.is_empty())
        .ok_or_else(|| Error::Protocol("BidiAppend request_id is required".into()))
}

pub fn decode_inference_run_request(
    request: &ai::BidiAppendRequest,
) -> Option<(Bytes, RunInferenceRunRequest)> {
    if request.append_seqno != 0 {
        return None;
    }
    let bytes = payload(request).ok()?;
    let message = RunInferenceClientMessage::decode(bytes.as_ref()).ok()?;
    let InferenceClientPayload::RunRequest(run_request) = message.message? else {
        return None;
    };
    if uuid::Uuid::parse_str(&run_request.conversation_id).is_err() {
        return None;
    }
    Some((Bytes::copy_from_slice(bytes.as_ref()), run_request))
}

pub fn is_inference_resume(request: &ai::BidiAppendRequest) -> bool {
    if request.append_seqno != 0 {
        return false;
    }
    let Ok(bytes) = payload(request) else {
        return false;
    };
    let Ok(message) = RunInferenceClientMessage::decode(bytes.as_ref()) else {
        return false;
    };
    matches!(message.message, Some(InferenceClientPayload::Resume(_)))
}

#[cfg(test)]
pub fn is_inference_run(request: &ai::BidiAppendRequest) -> bool {
    decode_inference_run_request(request).is_some()
}

pub fn payload_bytes(request: &ai::BidiAppendRequest) -> Result<Bytes> {
    let raw = payload(request)?;
    Ok(Bytes::copy_from_slice(raw.as_ref()))
}

pub(super) fn payload(request: &ai::BidiAppendRequest) -> Result<Cow<'_, [u8]>> {
    if !request.data_binary.is_empty() {
        if !request.data.is_empty() {
            return Err(Error::Protocol(
                "BidiAppend cannot contain both data and data_binary".into(),
            ));
        }
        return Ok(Cow::Borrowed(&request.data_binary));
    }
    hex::decode(&request.data)
        .map(Cow::Owned)
        .map_err(|error| Error::Protocol(format!("invalid BidiAppend hex: {error}")))
}

pub fn decode(request: &ai::BidiAppendRequest) -> Result<DecodedAppend> {
    let request_id = request_id(request)?;
    let payload = payload(request)?;
    if payload.is_empty() {
        return Err(Error::Protocol(
            "BidiAppend contains no AgentClientMessage".into(),
        ));
    }
    Ok(DecodedAppend {
        request_id: request_id.into(),
        seqno: request.append_seqno,
        message: agent::AgentClientMessage::decode(payload.as_ref())?,
    })
}

pub async fn append(
    registry: &TransportRegistry,
    request: DecodedAppend,
    parent: Option<TransportParent>,
) -> Result<ai::BidiAppendResponse> {
    let replace_closing = request.model_id().is_some();
    let handle = registry
        .get_or_create_for_append(&request.request_id, replace_closing)
        .await?;
    let _admission = handle.admit()?;
    if let Some(conversation_id) = request.conversation_id() {
        handle.set_conversation_id(conversation_id)?;
    }
    if let Some(parent) = parent {
        handle.set_parent(parent)?;
    }
    if matches!(
        request.message.message.as_ref(),
        Some(agent::agent_client_message::Message::ClientHeartbeat(_))
    ) {
        handle.emit(&events::heartbeat())?;
    }
    handle
        .command(TransportCommand::Append {
            seqno: request.seqno,
            message: Box::new(request.message),
        })
        .await?;
    Ok(ai::BidiAppendResponse {})
}

#[cfg(test)]
mod tests {
    use super::*;

    fn request(data: &str, data_binary: Vec<u8>) -> ai::BidiAppendRequest {
        ai::BidiAppendRequest {
            data: data.into(),
            request_id: Some(ai::BidiRequestId {
                request_id: "request-1".into(),
            }),
            append_seqno: 7,
            data_binary,
        }
    }

    fn heartbeat() -> agent::AgentClientMessage {
        agent::AgentClientMessage {
            message: Some(agent::agent_client_message::Message::ClientHeartbeat(
                agent::ClientHeartbeat {},
            )),
        }
    }

    #[test]
    fn decodes_hex_data_appends() {
        let payload = hex::encode(heartbeat().encode_to_vec());
        let decoded = decode(&request(&payload, Vec::new())).expect("hex append");
        assert_eq!(decoded.request_id, "request-1");
        assert_eq!(decoded.seqno, 7);
        assert!(matches!(
            decoded.message.message,
            Some(agent::agent_client_message::Message::ClientHeartbeat(_))
        ));
    }

    #[test]
    fn decodes_binary_data_appends() {
        let decoded = decode(&request("", heartbeat().encode_to_vec())).expect("binary append");
        assert_eq!(decoded.request_id, "request-1");
        assert_eq!(decoded.seqno, 7);
        assert!(matches!(
            decoded.message.message,
            Some(agent::agent_client_message::Message::ClientHeartbeat(_))
        ));
    }

    /// Cursor 3.32.24 sends the unframed `AgentClientMessage` in the binary
    /// `BidiAppendRequest.data_binary` (tag 4). Its RunRequest still reads the
    /// requested model at tag 9, the conversation id at tag 5, and the
    /// background-completion action at tag 12 with a `request_context` at tag 3.
    #[test]
    fn decodes_binary_run_request_from_cursor_3_32_24() {
        let run = agent::AgentRunRequest {
            conversation_state: Some(agent::ConversationStateStructure {
                root_prompt_messages_json: vec![b"{\"role\":\"user\"}".to_vec()],
                turns: vec![b"{}".to_vec()],
                ..Default::default()
            }),
            action: Some(agent::ConversationAction {
                action: Some(
                    agent::conversation_action::Action::BackgroundTaskCompletionAction(
                        agent::BackgroundTaskCompletionAction {
                            completions: Vec::new(),
                            request_context: Some(agent::RequestContext::default()),
                        },
                    ),
                ),
                ..Default::default()
            }),
            requested_model: Some(agent::RequestedModel {
                model_id: "local-model".into(),
                ..Default::default()
            }),
            conversation_id: Some("conversation-1".into()),
            ..Default::default()
        };
        let message = agent::AgentClientMessage {
            message: Some(agent::agent_client_message::Message::RunRequest(run)),
        };

        let decoded = decode(&request("", message.encode_to_vec())).expect("binary run request");

        assert_eq!(decoded.model_id(), Some("local-model"));
        assert_eq!(decoded.conversation_id(), Some("conversation-1"));
        assert!(decoded.is_background_task_completion());
    }

    #[test]
    fn rejects_appends_without_a_payload() {
        let error = decode(&request("", Vec::new()))
            .err()
            .expect("empty append is rejected");
        assert!(error
            .to_string()
            .contains("BidiAppend contains no AgentClientMessage"));
    }
}

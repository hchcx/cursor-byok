use super::bidi::{decode, is_inference_run};
use super::*;
use crate::Error;
use prost::Message;
#[derive(Clone, PartialEq, Message)]
struct RunInferenceRunRequest {
    #[prost(string, tag = "1")]
    conversation_id: String,
}

#[derive(Clone, PartialEq, Message)]
struct RunInferenceClientMessage {
    #[prost(message, optional, tag = "1")]
    run_request: Option<RunInferenceRunRequest>,
}

#[test]
fn inference_classification_requires_an_initial_inference_run() {
    let agent_message = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::RunRequest(
            agent::AgentRunRequest {
                conversation_state: Some(agent::ConversationStateStructure::default()),
                conversation_id: Some("a0000000-0000-0000-0000-000000000000".into()),
                ..Default::default()
            },
        )),
    };
    let mut request = ai::BidiAppendRequest {
        data: hex::encode(agent_message.encode_to_vec()),
        ..Default::default()
    };
    assert!(!is_inference_run(&request));
    request.data = hex::encode(
        RunInferenceClientMessage {
            run_request: Some(RunInferenceRunRequest {
                conversation_id: "a0000000-0000-0000-0000-000000000000".into(),
            }),
        }
        .encode_to_vec(),
    );
    assert!(is_inference_run(&request));
    request.append_seqno = 1;
    assert!(!is_inference_run(&request));
    request.append_seqno = 0;
    request.data_binary = vec![1];
    assert!(!is_inference_run(&request));
    request.data_binary.clear();
    request.data = "0e".into();
    assert!(!is_inference_run(&request));
}

#[test]
fn binary_agent_payload_decodes_like_hex() {
    let message = agent::AgentClientMessage {
        message: Some(agent::agent_client_message::Message::ClientHeartbeat(
            Default::default(),
        )),
    };
    let request = ai::BidiAppendRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: "binary-agent".into(),
        }),
        append_seqno: 3,
        data_binary: message.encode_to_vec(),
        ..Default::default()
    };
    let decoded = decode(&request).expect("Cursor binary Agent messages must be accepted");
    assert_eq!(decoded.request_id, "binary-agent");
    assert_eq!(decoded.seqno, 3);
    assert_eq!(decoded.message, message);
}

#[test]
fn binary_inference_run_is_not_decoded_as_agent() {
    let request = ai::BidiAppendRequest {
        data_binary: RunInferenceClientMessage {
            run_request: Some(RunInferenceRunRequest {
                conversation_id: "a0000000-0000-0000-0000-000000000000".into(),
            }),
        }
        .encode_to_vec(),
        ..Default::default()
    };
    assert!(is_inference_run(&request));
}

#[test]
fn conflicting_payload_encodings_are_rejected() {
    let request = ai::BidiAppendRequest {
        request_id: Some(ai::BidiRequestId {
            request_id: "ambiguous-agent".into(),
        }),
        data: "1a0408011a00".into(),
        data_binary: vec![0x32, 0],
        ..Default::default()
    };
    assert!(
        matches!(decode(&request), Err(Error::Protocol(error)) if error.contains("both data and data_binary"))
    );
    assert!(!is_inference_run(&request));
}

#[test]
fn local_inference_protocol_reproduces_reported_agent_decode_errors() {
    for (conversation_id, expected) in [
        (
            "00000000-0000-0000-0000-000000000000",
            "ConversationStateStructure.summary",
        ),
        (
            "f0000000-0000-0000-0000-000000000000",
            "invalid wire type value: 6",
        ),
    ] {
        let payload = RunInferenceClientMessage {
            run_request: Some(RunInferenceRunRequest {
                conversation_id: conversation_id.into(),
            }),
        }
        .encode_to_vec();
        let request = ai::BidiAppendRequest {
            request_id: Some(ai::BidiRequestId {
                request_id: "synthetic-request".into(),
            }),
            data: hex::encode(payload),
            ..Default::default()
        };
        let Err(Error::Decode(error)) = decode(&request) else {
            panic!("a local inference message must not decode as an Agent message");
        };
        assert!(error.to_string().contains(expected), "{error}");
    }
}

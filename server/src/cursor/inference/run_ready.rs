use std::{
    collections::{BTreeMap, HashSet},
    path::Path,
};

use sha2::{Digest, Sha256};

use crate::{
    cursor::{
        protocol::inference::{
            inference_cursor_rule_type, InferenceCursorRule, InferenceCursorRuleType,
            InferenceCursorRuleTypeGlobal, InferenceModelParameterValue, InferenceRequestedModel,
            RunInferenceAgentModeConfig, RunInferenceAskQuestionConfig, RunInferenceFlagValue,
            RunInferencePromptModelMetadata, RunInferenceResolveSubagentModels,
            RunInferenceResolvedSubagentModel, RunInferenceRunReady,
            RunInferenceSubagentModelConfig, RunInferenceSubagentModelPolicy,
            RunInferenceSubagentModelsResolved, RunInferenceSummarizationConfig,
            RunInferenceSwitchModeToolConfig, CURSOR_RULE_SOURCE_USER,
        },
        services::knowledge::RuleStore,
    },
    model::{parse_token_count, ModelLatency, ModelSpec, ProviderType},
    plugin::{PluginRegistry, ADAPTER_ID_PREFIX},
    store::Store,
    Error, Result,
};

const DEFAULT_CONTEXT_WINDOW_TOKENS: u64 = 200_000;

#[derive(Clone, Debug)]
pub struct ResolvedInferenceModel {
    pub model_hash: String,
    pub display_name: String,
    pub upstream_model_id: String,
    pub provider_type: ProviderType,
    pub base_spec: ModelSpec,
    pub context_window_tokens: u64,
}

pub async fn is_local_model_id(model_id: &str, store: &Store) -> Result<bool> {
    if model_id.is_empty() {
        return Ok(false);
    }
    if model_id.starts_with(ADAPTER_ID_PREFIX) {
        return Ok(true);
    }
    Ok(store.model(model_id).await?.is_some())
}

pub async fn resolve_model(
    requested: &InferenceRequestedModel,
    store: &Store,
    plugins: Option<&PluginRegistry>,
) -> Result<ResolvedInferenceModel> {
    let model_hash = requested.model_id.trim();
    if model_hash.is_empty() {
        return Err(Error::Protocol(
            "RunInference requested_model.model_id is empty".into(),
        ));
    }
    let mut base_spec = ModelSpec::new(model_hash.to_owned());
    let (display_name, upstream_model_id, provider_type) =
        if model_hash.starts_with(ADAPTER_ID_PREFIX) {
            let registry = plugins.ok_or_else(|| {
                Error::Config(format!("plugin registry is unavailable for {model_hash}"))
            })?;
            let descriptor = registry.model_descriptor(model_hash).await?;
            base_spec.display_name = Some(descriptor.display_name.clone());
            base_spec.max_output_tokens = descriptor.max_output_tokens;
            let provider_type = descriptor
                .provider_type
                .parse::<ProviderType>()
                .unwrap_or(ProviderType::Plugin);
            (descriptor.display_name, descriptor.model_id, provider_type)
        } else {
            let config = store
                .model(model_hash)
                .await?
                .ok_or_else(|| Error::Config(format!("model not configured: {model_hash}")))?;
            if !config.enabled {
                return Err(Error::Config("the requested model is disabled".into()));
            }
            config.configure(&mut base_spec);
            base_spec.max_output_tokens = config.max_output_tokens();
            (
                config.display_name.clone(),
                config.model_id.clone(),
                config.provider_type(),
            )
        };

    apply_requested_parameters(&mut base_spec, requested);

    let context_window_tokens = base_spec
        .context_window_tokens
        .unwrap_or(DEFAULT_CONTEXT_WINDOW_TOKENS);

    Ok(ResolvedInferenceModel {
        model_hash: model_hash.to_owned(),
        display_name,
        upstream_model_id,
        provider_type,
        base_spec,
        context_window_tokens,
    })
}

pub fn apply_requested_parameters(spec: &mut ModelSpec, requested: &InferenceRequestedModel) {
    if requested.max_mode {
        spec.reasoning.enabled = true;
    }
    for parameter in &requested.parameters {
        apply_parameter(spec, parameter);
    }
}

fn apply_parameter(spec: &mut ModelSpec, parameter: &InferenceModelParameterValue) {
    let value = parameter.value.trim();
    match parameter.id.as_str() {
        "effort" | "reasoning" => {
            if value.eq_ignore_ascii_case("none") || value.is_empty() {
                spec.reasoning.effort = None;
            } else {
                spec.reasoning.effort = Some(value.to_ascii_lowercase());
                spec.reasoning.enabled = true;
            }
        }
        "thinking" => {
            if value.eq_ignore_ascii_case("true") {
                spec.reasoning.enabled = true;
            } else if value.eq_ignore_ascii_case("false") {
                spec.reasoning.enabled = false;
            }
        }
        "fast" => {
            if value.eq_ignore_ascii_case("true") {
                spec.latency = ModelLatency::Fast;
            } else if value.eq_ignore_ascii_case("false") {
                spec.latency = ModelLatency::Standard;
            }
        }
        "context" => {
            if let Some(tokens) = parse_token_count(value) {
                spec.context_window_tokens = Some(tokens);
            }
        }
        _ => {}
    }
}

pub async fn build_run_ready(
    requested: &InferenceRequestedModel,
    resolved: &ResolvedInferenceModel,
    store: &Store,
    local_rules_dir: Option<&Path>,
) -> Result<RunInferenceRunReady> {
    let policies = collect_subagent_policies(resolved, store).await?;
    let prompt_model_metadata = build_prompt_metadata(requested, resolved, policies);
    let non_file_rules = load_non_file_rules(local_rules_dir);
    let agent_token_limit = resolved.context_window_tokens.min(i32::MAX as u64) as i32;
    let max_prompt_chars =
        (i64::from(agent_token_limit).saturating_mul(3)).clamp(64_000, i64::from(i32::MAX)) as i32;

    let mut fingerprint = Sha256::new();
    fingerprint.update(resolved.model_hash.as_bytes());
    fingerprint.update(b":");
    fingerprint.update(resolved.display_name.as_bytes());
    fingerprint.update(b":");
    fingerprint.update(prompt_model_metadata.vendor.as_bytes());
    fingerprint.update(b":");
    fingerprint.update(prompt_model_metadata.prompt_version.as_bytes());
    for rule in &non_file_rules {
        fingerprint.update(b":rule:");
        fingerprint.update(rule.full_path.as_bytes());
        fingerprint.update(b":");
        fingerprint.update(rule.content.as_bytes());
    }

    let mut resolved_model = requested.clone();
    resolved_model.model_id = resolved.model_hash.clone();

    Ok(RunInferenceRunReady {
        resolved_model: Some(resolved_model.clone()),
        supports_self_summary: true,
        routed_model_display_name: routed_model_display_name(requested, resolved),
        prompt_model_metadata: Some(prompt_model_metadata),
        summarization: Some(RunInferenceSummarizationConfig {
            model: Some(resolved_model),
            is_fallback_to_main_model: true,
            max_prompt_chars,
            background: None,
        }),
        non_file_rules,
        accepts_client_heartbeat: true,
        accepts_agent_events: true,
        kv_blob_telemetry_enabled: false,
        agent_run_request_log_requested: false,
        metric_labels: BTreeMap::new(),
        accepts_aborted_finish: true,
        accepts_subagent_model_resolution: true,
        accepts_tool_call_events: false,
        accepts_client_first_call_timings: false,
        config_fingerprint: fingerprint.finalize().to_vec(),
        accepts_delta_invocations: false,
        request_compression: None,
        self_summary_flavor: None,
        self_summary_include_transcript: false,
        accepts_client_first_call_timings_on_heartbeat: false,
        routing_conversation_unread: true,
        accepts_delta_base_seeds: false,
    })
}

fn routed_model_display_name(
    requested: &InferenceRequestedModel,
    resolved: &ResolvedInferenceModel,
) -> Option<String> {
    let requested_id = requested.model_id.trim();
    let auto_routed = requested_id.is_empty()
        || requested_id.eq_ignore_ascii_case("default")
        || requested_id.eq_ignore_ascii_case("auto")
        || requested_id != resolved.model_hash;
    auto_routed.then(|| resolved.display_name.clone())
}

fn load_non_file_rules(local_rules_dir: Option<&Path>) -> Vec<InferenceCursorRule> {
    let Some(rules_dir) = local_rules_dir else {
        return Vec::new();
    };
    let records = match RuleStore::open(rules_dir.to_path_buf()).and_then(|store| store.list()) {
        Ok(records) => records,
        Err(error) => {
            tracing::warn!(%error, "cannot read local rules for RunInference; continuing without them");
            return Vec::new();
        }
    };
    let mut seen = HashSet::new();
    let mut rules = Vec::new();
    for record in records {
        let trimmed = record.knowledge.trim();
        if trimmed.is_empty() || !seen.insert(trimmed.to_owned()) {
            continue;
        }
        let git_remote_origin = (!record.git_origin.trim().is_empty()).then_some(record.git_origin);
        rules.push(InferenceCursorRule {
            full_path: format!("user-rule/{}", record.id),
            content: record.knowledge,
            r#type: Some(InferenceCursorRuleType {
                r#type: Some(inference_cursor_rule_type::Type::Global(
                    InferenceCursorRuleTypeGlobal {},
                )),
            }),
            source: CURSOR_RULE_SOURCE_USER,
            git_remote_origin,
            is_saved_user_rule: Some(true),
        });
    }
    rules
}

pub async fn resolve_subagent_models(
    request: &RunInferenceResolveSubagentModels,
    parent: &ResolvedInferenceModel,
    store: &Store,
) -> Result<RunInferenceSubagentModelsResolved> {
    let policies = collect_subagent_policies(parent, store).await?;
    let fallback = policies
        .iter()
        .find(|policy| policy.slug == parent.model_hash)
        .cloned()
        .unwrap_or_else(|| parent_policy(parent));

    let models = request
        .requested_models
        .iter()
        .map(|requested| {
            let trimmed = requested.trim();
            let matched = policies
                .iter()
                .find(|policy| {
                    policy.slug == trimmed
                        || policy
                            .legacy_aliases
                            .iter()
                            .any(|alias| alias.eq_ignore_ascii_case(trimmed))
                })
                .cloned()
                .unwrap_or_else(|| fallback.clone());
            RunInferenceResolvedSubagentModel {
                requested: requested.clone(),
                resolved_slug: Some(matched.slug.clone()),
                policy: Some(matched),
            }
        })
        .collect();

    Ok(RunInferenceSubagentModelsResolved {
        resolution_id: request.resolution_id.clone(),
        models,
    })
}

fn build_prompt_metadata(
    requested: &InferenceRequestedModel,
    resolved: &ResolvedInferenceModel,
    policies: Vec<RunInferenceSubagentModelPolicy>,
) -> RunInferencePromptModelMetadata {
    let (vendor, prompt_version) =
        infer_vendor_and_prompt_version(&resolved.upstream_model_id, resolved.provider_type);
    let lower = resolved.upstream_model_id.to_ascii_lowercase();
    let is_claude_4x = vendor == "anthropic";
    let is_codex_family = vendor == "openai" && lower.contains("codex");
    let is_gpt5_family = vendor == "openai" && (lower.contains("gpt-5") || is_codex_family);
    let is_gemini3 =
        vendor == "google" && (lower.contains("gemini-3") || lower.contains("gemini3"));

    let effort = resolved
        .base_spec
        .reasoning
        .effort
        .as_deref()
        .and_then(normalize_cursor_effort);

    let mut feature_flags = BTreeMap::new();
    feature_flags.insert(
        "useClientSideSubagent".into(),
        RunInferenceFlagValue::boolean(true),
    );
    feature_flags.insert(
        "enableExploreSubagent".into(),
        RunInferenceFlagValue::boolean(true),
    );
    feature_flags.insert(
        "enableShellSubagent".into(),
        RunInferenceFlagValue::boolean(true),
    );
    feature_flags.insert(
        "enableDebugSubagent".into(),
        RunInferenceFlagValue::boolean(true),
    );
    feature_flags.insert(
        "enableBrowserSubagent".into(),
        RunInferenceFlagValue::boolean(true),
    );
    feature_flags.insert(
        "enableMultitaskMode".into(),
        RunInferenceFlagValue::boolean(true),
    );
    feature_flags.insert(
        "useNewPlanModePrompts".into(),
        RunInferenceFlagValue::boolean(true),
    );
    feature_flags.insert(
        "enableGenerateVideo".into(),
        RunInferenceFlagValue::boolean(false),
    );
    feature_flags.insert(
        "enableMessageReactions".into(),
        RunInferenceFlagValue::boolean(false),
    );
    feature_flags.insert(
        "enableVoiceSendToCallTool".into(),
        RunInferenceFlagValue::boolean(false),
    );
    feature_flags.insert(
        "dynamicToolProfile".into(),
        RunInferenceFlagValue::string("all-static"),
    );
    feature_flags.insert(
        "enableCloudAsyncSubagents".into(),
        RunInferenceFlagValue::boolean(false),
    );

    RunInferencePromptModelMetadata {
        vendor: vendor.into(),
        prompt_version: prompt_version.into(),
        is_claude_4x,
        is_codex_family,
        is_gpt5_family,
        is_gemini3,
        reasoning_effort: effort.clone(),
        use_dsv3_harness: false,
        agent_token_limit: Some(resolved.context_window_tokens.min(i32::MAX as u64) as i32),
        effort_level: effort,
        enable_line_numbers: true,
        self_identity_name: resolved.display_name.clone(),
        feature_flags,
        agent_mode_configs: default_agent_mode_configs(),
        use_new_plan_mode_prompts: Some(true),
        ask_question_config: Some(RunInferenceAskQuestionConfig {
            tool_name: "AskQuestion".into(),
            auto_reject_first: false,
        }),
        subagent_model_config: Some(RunInferenceSubagentModelConfig {
            force_policy: "none".into(),
            force_model_id: None,
            parent_max_mode: requested.max_mode,
            models: policies,
            overrides: Vec::new(),
            task_tool_omitted: false,
            parent_requested_model_name: resolved.model_hash.clone(),
            parent_model_parameters: requested.parameters.clone(),
        }),
        enable_semantic_search: Some(false),
        smart_mode_classifier_mode: Some(false),
        smart_mode_classifier_shadow_mode: Some(false),
        stamp_image_content_sha256: Some(false),
        ..Default::default()
    }
}

fn default_agent_mode_configs() -> Vec<RunInferenceAgentModeConfig> {
    let switch_agent_plan = Some(RunInferenceSwitchModeToolConfig {
        target_modes: vec!["plan".into(), "agent".into()],
    });
    vec![
        RunInferenceAgentModeConfig {
            mode_id: "agent".into(),
            enable_ask_question_tool: true,
            switch_mode_tool_config: switch_agent_plan.clone(),
        },
        RunInferenceAgentModeConfig {
            mode_id: "chat".into(),
            enable_ask_question_tool: true,
            switch_mode_tool_config: None,
        },
        RunInferenceAgentModeConfig {
            mode_id: "plan".into(),
            enable_ask_question_tool: true,
            switch_mode_tool_config: switch_agent_plan,
        },
        RunInferenceAgentModeConfig {
            mode_id: "debug".into(),
            enable_ask_question_tool: true,
            switch_mode_tool_config: None,
        },
        RunInferenceAgentModeConfig {
            mode_id: "multitask".into(),
            enable_ask_question_tool: true,
            switch_mode_tool_config: None,
        },
        RunInferenceAgentModeConfig {
            mode_id: "triage".into(),
            enable_ask_question_tool: false,
            switch_mode_tool_config: None,
        },
    ]
}

fn infer_vendor_and_prompt_version(
    upstream_model_id: &str,
    provider_type: ProviderType,
) -> (&'static str, &'static str) {
    let lower = upstream_model_id.to_ascii_lowercase();
    if lower.contains("claude")
        || lower.contains("sonnet")
        || lower.contains("opus")
        || lower.contains("haiku")
    {
        return ("anthropic", "latest");
    }
    if lower.contains("codex") {
        return ("openai", "gpt5-codex");
    }
    if lower.contains("gpt-")
        || lower.starts_with("o1")
        || lower.starts_with("o3")
        || lower.starts_with("o4")
    {
        return ("openai", "latest");
    }
    if lower.contains("gemini") || provider_type == ProviderType::Gemini {
        return ("google", "latest");
    }
    if lower.contains("grok") {
        return ("xai", "latest");
    }
    if lower.contains("glm") || lower.contains("zai") {
        return ("zai", "latest");
    }
    if provider_type == ProviderType::Anthropic {
        return ("anthropic", "latest");
    }
    ("unknown", "latest")
}

fn normalize_cursor_effort(value: &str) -> Option<String> {
    match value.trim().to_ascii_lowercase().as_str() {
        "low" => Some("low".into()),
        "medium" => Some("medium".into()),
        "high" => Some("high".into()),
        "xhigh" | "extra-high" => Some("xhigh".into()),
        "max" => Some("max".into()),
        "ultra" => Some("ultra".into()),
        _ => None,
    }
}

async fn collect_subagent_policies(
    parent: &ResolvedInferenceModel,
    store: &Store,
) -> Result<Vec<RunInferenceSubagentModelPolicy>> {
    let mut seen = HashSet::new();
    let mut policies = Vec::new();

    for model in store.models().await? {
        if !model.enabled {
            continue;
        }
        if seen.insert(model.model_hash.clone()) {
            let mut aliases = Vec::new();
            if !model.display_name.is_empty() {
                aliases.push(model.display_name);
            }
            if !model.model_id.is_empty() {
                aliases.push(model.model_id);
            }
            policies.push(RunInferenceSubagentModelPolicy {
                slug: model.model_hash,
                advertised: true,
                valid: true,
                blocked: false,
                requires_max_mode: false,
                representative_cost_dollars: 0.0,
                legacy_aliases: aliases,
                turned_off_by_user: false,
            });
        }
    }

    if seen.insert(parent.model_hash.clone()) {
        policies.push(parent_policy(parent));
    }

    Ok(policies)
}

fn parent_policy(parent: &ResolvedInferenceModel) -> RunInferenceSubagentModelPolicy {
    let mut aliases = Vec::new();
    if !parent.display_name.is_empty() {
        aliases.push(parent.display_name.clone());
    }
    if !parent.upstream_model_id.is_empty() {
        aliases.push(parent.upstream_model_id.clone());
    }
    RunInferenceSubagentModelPolicy {
        slug: parent.model_hash.clone(),
        advertised: true,
        valid: true,
        blocked: false,
        requires_max_mode: false,
        representative_cost_dollars: 0.0,
        legacy_aliases: aliases,
        turned_off_by_user: false,
    }
}

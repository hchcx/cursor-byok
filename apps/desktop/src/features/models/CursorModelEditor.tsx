import { useRef } from "react";
import type { Model, ModelInput, ModelType, ProviderConnection } from "../../shared/api";
import { defaultCustomHeadersText } from "../../shared/utils/modelDefaults";
import { modelPresets, presetEndpoint, trimTrailingSlash, type ModelPreset } from "../../shared/utils/modelPresets";
import { Button } from "../../shared/ui/Button";
import { Checkbox } from "../../shared/ui/Checkbox";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import { JsonEditor } from "../../shared/ui/JsonEditor";
import { Combobox, Select, type ComboboxHandle } from "../../shared/ui/Select";
import { Switch } from "../../shared/ui/Switch";
import { Icon } from "../../shared/ui/Icon";
import { claudeIcon, geminiIcon, openAiIcon, trashIcon } from "../../shared/ui/icons";
import controls from "../../shared/ui/Controls.module.scss";
import { CursorPresetChips } from "./CursorPresetChips";
import styles from "./CursorSettings.module.scss";

/**
 * 备用密钥编辑状态：
 * - 桌面运行时按模型读取明文，逐条编辑（editable）。
 * - 独立 Web 控制台读不到原值，只能整体替换写入（replace）。
 */
export type BackupKeysDraft =
  | {
    mode: "editable";
    state: "loading" | "ready" | "error";
    error: string | null;
    /** 开关只影响提交：关闭时保存会显式清空；仅标记关闭，不立即持久化，也不清除草稿行。 */
    enabled: boolean;
    /** 上次读取或保存后的服务端值，用于判断是否真的改动以及防止跨端点沿用旧密钥。 */
    original: string[];
    keys: string[];
  }
  | { mode: "replace"; count: number; replace: boolean; text: string };

export type CursorModelDraft = {
  providerId: string;
  model: ModelInput;
  openAIExtraParamsText: string;
  customHeadersText: string;
  anthropicExtraParamsText: string;
  backupKeys: BackupKeysDraft;
};

export const emptyCursorModelDraft = (): CursorModelDraft => ({
  providerId: "builtin/openai",
  model: {
    sort_order: 0,
    display_name: "",
    group_name: null,
    type: "openai",
    base_url: "",
    use_full_url: false,
    api_key: "",
    max_concurrency_per_key: 0,
    auto_disable: false,
    tooltip_data: "",
    model_id: "",
    reasoning_effort: null,
    openai_endpoint: "/v1/responses",
    openai_extra_params_enabled: false,
    openai_extra_params: {},
    custom_headers_enabled: false,
    custom_headers: {},
    anthropic_extra_params_enabled: false,
    anthropic_extra_params: {},
    context_window_tokens: null,
    max_completion_tokens: null,
    anthropic_max_tokens: null,
    anthropic_thinking_effort: "xhigh",
    thinking_budget_tokens: null,
  },
  openAIExtraParamsText: "{}",
  customHeadersText: defaultCustomHeadersText,
  anthropicExtraParamsText: "{}",
  backupKeys: { mode: "replace", count: 0, replace: false, text: "" },
});

export function CursorModelEditor({ providers, editing, draft, modelOptions, discovering, onChange, onDiscover, backupKeysWarning }: {
  providers: ProviderConnection[];
  editing: Model | null;
  draft: CursorModelDraft;
  modelOptions: string[];
  discovering: boolean;
  onChange: (draft: CursorModelDraft) => void;
  onDiscover: () => Promise<boolean>;
  /** 端点/协议变化但提交仍保留旧备用密钥时，就地提示并阻止保存。 */
  backupKeysWarning: string | null;
}) {
  const modelCombobox = useRef<ComboboxHandle>(null);
  const setModel = (patch: Partial<ModelInput>) => onChange({ ...draft, model: { ...draft.model, ...patch } });
  const setType = (type: ModelType) => {
    if (type === "gemini") {
      // 切到 Gemini 原生协议时只在地址为空时填入 Google 公共端点；已有地址原样保留，
      // 连同完整请求地址语义一起保留，避免把完整请求地址重新解释成主机地址。
      const hasBaseUrl = draft.model.base_url.trim() !== "";
      onChange({
        ...draft,
        providerId: "builtin/gemini",
        model: {
          ...draft.model,
          type,
          ...(hasBaseUrl ? {} : { base_url: "https://generativelanguage.googleapis.com", use_full_url: false }),
          openai_endpoint: "",
          custom_headers_enabled: false,
          custom_headers: {},
        },
        customHeadersText: "{}",
      });
      return;
    }
    // 切换协议类型时，若当前地址命中某预设的另一协议端点，自动换到该预设对应协议的端点，
    // 避免出现「类型是 Anthropic、URL 却是 OpenAI chat/completions」的错配
    const other = type === "anthropic" ? "openai" : "anthropic";
    const preset = modelPresets.find((candidate) => trimTrailingSlash(presetEndpoint(candidate, other).baseUrl) === trimTrailingSlash(draft.model.base_url.trim()));
    const endpoint = preset ? presetEndpoint(preset, type) : null;
    onChange({
      ...draft,
      providerId: `builtin/${type}`,
      model: {
        ...draft.model,
        type,
        ...(endpoint ? {
          base_url: endpoint.baseUrl,
          use_full_url: endpoint.useFullUrl,
          custom_headers_enabled: endpoint.customHeaders !== null,
          custom_headers: endpoint.customHeaders ? { ...endpoint.customHeaders } : {},
        } : {}),
        openai_endpoint: type === "openai" ? (endpoint?.openaiEndpoint || draft.model.openai_endpoint || "/v1/responses") : "",
        anthropic_thinking_effort: type === "anthropic" ? draft.model.anthropic_thinking_effort || "xhigh" : null,
      },
      customHeadersText: endpoint?.customHeaders ? JSON.stringify(endpoint.customHeaders, null, 2) : draft.customHeadersText,
    });
  };
  const numberValue = (value: string) => value === "" ? null : Math.trunc(Number(value));
  // 每密钥并发上限固定为 0–1024 的整数；清空表示 0（不限）。
  const concurrencyValue = (value: string) => {
    const parsed = Math.trunc(Number(value));
    if (!Number.isFinite(parsed)) return 0;
    return Math.min(1024, Math.max(0, parsed));
  };
  const shared = providers.find((item) => item.id === draft.model.provider_id);
  const detaching = Boolean(editing?.provider_id && !draft.model.provider_id);
  const storedHeaders = editing?.custom_headers.__stored__ === "[redacted]" ? JSON.stringify(editing.custom_headers, null, 2) : null;
  const standalone = !draft.model.provider_id && !detaching;
  const canDiscover = !detaching && Boolean(shared || (draft.model.base_url.trim() && (editing || draft.model.api_key.trim())))
    && !(draft.model.type === "gemini" && (shared?.use_full_url ?? draft.model.use_full_url));
  // 选中预设后，把该服务商已知的模型 id 并入下拉，方便直接选（仍可用「获取模型」发现）
  // Gemini 原生协议没有第三方预设。用 const 保存窄化后的类型，避免回调里重新放宽为 ModelType。
  const presetType = draft.model.type === "gemini" ? null : draft.model.type;
  const presetModelOptions = presetType === null ? [] : modelPresets
    .filter((preset) => trimTrailingSlash(presetEndpoint(preset, presetType).baseUrl) === trimTrailingSlash(draft.model.base_url.trim()))
    .flatMap((preset) => preset.models.map((item) => item.model_id));
  const combinedOptions = [...new Set([...modelOptions, ...presetModelOptions])];
  const discoverModels = async () => {
    if (await onDiscover()) modelCombobox.current?.openAll();
  };
  const applyPreset = (preset: ModelPreset) => {
    if (draft.model.type === "gemini") return;
    const endpoint = presetEndpoint(preset, draft.model.type);
    const first = preset.models[0];
    // 切到别家服务商时清空 API Key（不同家的 Key 不能串用）；同一家内切换协议则保留
    const currentBase = trimTrailingSlash(draft.model.base_url.trim());
    const sameProvider = [preset.endpoints.anthropic, preset.endpoints.openai]
      .some((candidate) => trimTrailingSlash(candidate.baseUrl) === currentBase);
    onChange({
      ...draft,
      model: {
        ...draft.model,
        base_url: endpoint.baseUrl,
        use_full_url: endpoint.useFullUrl,
        openai_endpoint: draft.model.type === "openai" ? endpoint.openaiEndpoint : draft.model.openai_endpoint,
        custom_headers_enabled: endpoint.customHeaders !== null,
        custom_headers: endpoint.customHeaders ? { ...endpoint.customHeaders } : {},
        api_key: sameProvider ? draft.model.api_key : "",
        model_id: first?.model_id ?? draft.model.model_id,
        display_name: first?.display_name ?? draft.model.display_name,
        tooltip_data: !draft.model.tooltip_data.trim() || draft.model.tooltip_data === t("备注") ? preset.name : draft.model.tooltip_data,
        context_window_tokens: first?.context_window_tokens ?? draft.model.context_window_tokens,
        ...(draft.model.type === "openai"
          ? { max_completion_tokens: first?.max_output_tokens ?? draft.model.max_completion_tokens }
          : { anthropic_max_tokens: first?.max_output_tokens ?? draft.model.anthropic_max_tokens }),
      },
      customHeadersText: endpoint.customHeaders ? JSON.stringify(endpoint.customHeaders, null, 2) : draft.customHeadersText,
    });
  };
  const requestUrlPlaceholder = draft.model.use_full_url
    ? draft.model.type === "anthropic"
      ? "https://api.anthropic.com/v1/messages"
      : draft.model.type === "gemini"
        ? "https://generativelanguage.googleapis.com/v1beta/models/gemini-3-pro-preview:streamGenerateContent?alt=sse"
        : draft.model.openai_endpoint === "/v1/chat/completions"
          ? "https://api.openai.com/v1/chat/completions"
          : "https://api.openai.com/v1/responses"
    : draft.model.type === "anthropic"
      ? "https://api.anthropic.com"
      : draft.model.type === "gemini"
        ? "https://generativelanguage.googleapis.com"
        : "https://api.openai.com";

  const providerOptions = [
    { value: "builtin/openai", label: "OpenAI", icon: openAiIcon },
    { value: "builtin/anthropic", label: "Anthropic", icon: claudeIcon },
    { value: "builtin/gemini", label: "Gemini", icon: geminiIcon },
  ];
  const setProvider = (providerId: string) => {
    if (providerId === "builtin/openai") setType("openai");
    if (providerId === "builtin/anthropic") setType("anthropic");
    if (providerId === "builtin/gemini") setType("gemini");
  };

  return <div className={styles.editor}>
    {(providers.length > 0 || editing?.provider_id) && <FormField label={t("供应商连接")} hint={detaching ? t("保存解绑后恢复独立配置；若之前没有独立配置，则复制当前连接。") : shared ? t("共享地址、请求头和密钥池。并发上限按供应商的每把密钥计算。") : undefined}>
      <Select ariaLabel={t("供应商连接")} value={draft.model.provider_id || ""} options={[
        { value: "", label: t("独立配置") },
        ...providers.map((item) => ({ value: item.id, label: `${item.name} · ${item.base_url}` })),
      ]} onChange={(provider_id) => setModel({ provider_id })} />
    </FormField>}
    {standalone && <CursorPresetChips type={draft.model.type} baseUrl={draft.model.base_url} onPick={applyPreset} />}
    <div className={styles.grid}>
      <FormField label={t("模型类型")}><Select ariaLabel={t("模型类型")} value={draft.providerId} options={providerOptions} onChange={setProvider} /></FormField>
      {draft.model.type === "openai" && <FormField label={t("请求协议")} hint={t("只决定请求与响应的格式，不会改变请求地址。")}> <Select ariaLabel={t("请求协议")} value={draft.model.openai_endpoint} options={[
        { value: "/v1/responses", label: "Responses API" },
        { value: "/v1/chat/completions", label: "Chat Completions API" },
      ]} onChange={(openai_endpoint) => setModel({ openai_endpoint })} /></FormField>}

      {standalone && <>
      <div className={styles.urlField}>
        <FormField label={draft.model.use_full_url ? t("完整请求 URL") : t("服务器地址")} hint={draft.model.use_full_url ? t("系统会原样使用此地址，不追加或修改请求路径。") : t("系统会根据请求协议自动追加标准端点路径。")}> <TextInput placeholder={requestUrlPlaceholder} value={draft.model.base_url} onChange={(event) => setModel({ base_url: event.target.value })} /></FormField>
        <Checkbox checked={draft.model.use_full_url} label={t("使用完整请求地址")} onChange={(use_full_url) => setModel({ use_full_url })} />
      </div>
      <FormField label="API Key" hint={t("访问模型服务所需的密钥。")}> <SecretTextInput placeholder={editing ? t("留空保持不变") : "sk-xxxxxx"} autoComplete="off" value={draft.model.api_key} onChange={(event) => setModel({ api_key: event.target.value })} /></FormField>
      <BackupKeysField
        value={draft.backupKeys}
        warning={backupKeysWarning}
        onChange={(backupKeys) => onChange({ ...draft, backupKeys })}
      />
      </>}

      <FormField label={t("模型名称")} hint={t("可以直接输入模型标识，也可以读取接口返回的模型列表。")}><Combobox ref={modelCombobox} value={draft.model.model_id} options={combinedOptions} placeholder="gpt-5" append={<Button className={styles.discoverButton} disabled={discovering || !canDiscover} onClick={() => void discoverModels()}>{discovering ? t("获取中…") : t("获取模型")}</Button>} onChange={(model_id) => setModel({ model_id, display_name: draft.model.display_name || model_id })} /></FormField>
      <FormField label={t("显示名称")} hint={t("仅用于界面展示，不会改变发送给模型服务的模型名称。")}> <TextInput placeholder={t("例如：主力模型")} value={draft.model.display_name} onChange={(event) => setModel({ display_name: event.target.value })} /></FormField>
      <FormField className={styles.fullWidth} label={t("备注")} hint={t("显示在 Cursor 模型说明中。")}> <TextInput placeholder={t("请输入模型备注")} value={draft.model.tooltip_data} onChange={(event) => setModel({ tooltip_data: event.target.value })} /></FormField>

      <FormField label={t("上下文窗口 Token")} hint={t("留空时使用默认值。")}> <TextInput type="number" min={1} step={1} placeholder={t("留空使用默认值")} value={draft.model.context_window_tokens ?? ""} onChange={(event) => setModel({ context_window_tokens: numberValue(event.target.value) })} /></FormField>
      {draft.model.type === "anthropic" ? <>
        <FormField label={t("最大输出 Token")} hint={t("留空时使用默认值。")}> <TextInput type="number" min={1} step={1} placeholder={t("留空使用默认值")} value={draft.model.anthropic_max_tokens ?? ""} onChange={(event) => setModel({ anthropic_max_tokens: numberValue(event.target.value) })} /></FormField>
        <FormField label={t("思考强度")}> <Select ariaLabel={t("思考强度")} value={draft.model.anthropic_thinking_effort ?? "xhigh"} options={effortOptions(false)} onChange={(anthropic_thinking_effort) => setModel({ anthropic_thinking_effort })} /></FormField>
        <FormField label={t("思考预算 Token")} hint={t("留空时使用 adaptive thinking。")}> <TextInput type="number" min={1} step={1} placeholder={t("留空使用 adaptive thinking")} value={draft.model.thinking_budget_tokens ?? ""} onChange={(event) => setModel({ thinking_budget_tokens: numberValue(event.target.value) })} /></FormField>
      </> : <>
        <FormField label={t("最大输出 Token")} hint={t("留空时使用默认值。")}> <TextInput type="number" min={1} step={1} placeholder={t("留空使用默认值")} value={draft.model.max_completion_tokens ?? ""} onChange={(event) => setModel({ max_completion_tokens: numberValue(event.target.value) })} /></FormField>
        <FormField label={draft.model.type === "gemini" ? t("思考强度") : t("推理强度")}> <Select ariaLabel={draft.model.type === "gemini" ? t("思考强度") : t("推理强度")} value={draft.model.reasoning_effort ?? ""} options={effortOptions(true)} onChange={(value) => setModel({ reasoning_effort: value || null })} /></FormField>
      </>}

      {standalone && <FormField className={styles.fullWidth} label={t("每密钥并发上限")} hint={t("0 表示不限，范围 0–1024。")}> <TextInput type="number" min={0} max={1024} step={1} placeholder="0" value={draft.model.max_concurrency_per_key ?? 0} onChange={(event) => setModel({ max_concurrency_per_key: concurrencyValue(event.target.value) })} /></FormField>}

      <div className={`${styles.fullWidth} ${styles.jsonOption}`}>
        <label>
          <span>{t("自动停用")}</span>
          <Switch label={t("自动停用")} checked={draft.model.auto_disable ?? false} onChange={(auto_disable) => setModel({ auto_disable })} />
        </label>
        <span className={styles.backupKeysHint}>{t("仅在手动测试得到明确的单密钥结果时自动停用；默认关闭。")}</span>
      </div>

      {standalone && <ToggleJsonField
        label={t("自定义 Headers")}
        stored={storedHeaders}
        enabled={draft.model.custom_headers_enabled}
        text={draft.customHeadersText}
        onEnabledChange={(custom_headers_enabled) => setModel({ custom_headers_enabled })}
        onTextChange={(customHeadersText) => onChange({ ...draft, customHeadersText })}
      />}
      {draft.model.type === "openai" && <ToggleJsonField
        label={t("OpenAI 额外参数")}
        enabled={draft.model.openai_extra_params_enabled}
        text={draft.openAIExtraParamsText}
        onEnabledChange={(openai_extra_params_enabled) => setModel({ openai_extra_params_enabled })}
        onTextChange={(openAIExtraParamsText) => onChange({ ...draft, openAIExtraParamsText })}
      />}
      {draft.model.type === "anthropic" && <ToggleJsonField
        label={t("Anthropic 额外参数")}
        enabled={draft.model.anthropic_extra_params_enabled}
        text={draft.anthropicExtraParamsText}
        onEnabledChange={(anthropic_extra_params_enabled) => setModel({ anthropic_extra_params_enabled })}
        onTextChange={(anthropicExtraParamsText) => onChange({ ...draft, anthropicExtraParamsText })}
      />}
    </div>
  </div>;
}

function ToggleJsonField({ label, enabled, text, stored, onEnabledChange, onTextChange }: {
  stored?: string | null;
  label: string;
  enabled: boolean;
  text: string;
  onEnabledChange: (enabled: boolean) => void;
  onTextChange: (text: string) => void;
}) {
  return <div className={`${styles.fullWidth} ${styles.jsonOption}`}>
    <label><span>{label}</span><Switch label={label} checked={enabled} onChange={onEnabledChange} /></label>
    {enabled && stored && <Checkbox label={t("替换已保存的请求头")} checked={stored !== text} onChange={(replace) => onTextChange(replace ? "{}" : stored)} />}
    {enabled && stored !== text && <JsonEditor ariaLabel={label} value={text} onChange={onTextChange} />}
  </div>;
}

function BackupKeysField({ value, warning, onChange }: {
  value: BackupKeysDraft;
  warning: string | null;
  onChange: (value: BackupKeysDraft) => void;
}) {
  if (value.mode === "replace") return <ReplaceBackupKeysField value={value} warning={warning} onChange={onChange} />;
  // 编辑任一行都视为启用备用密钥，避免在关闭状态下改了密钥却在保存时被清空。
  const setKeys = (keys: string[]) => onChange({ ...value, enabled: true, keys });
  const ready = value.state === "ready";
  return <div className={`${styles.fullWidth} ${styles.jsonOption}`}>
    <div className={styles.backupKeysHeader}>
      <label className={styles.backupKeysToggle}>
        <span>{t("备用密钥")}</span>
        <Switch
          label={t("启用备用密钥")}
          checked={value.enabled}
          disabled={!ready}
          onChange={(enabled) => onChange({ ...value, enabled })}
        />
      </label>
      <div className={styles.backupKeysActions}>
        {ready && value.keys.length > 0 && <span className={styles.backupKeysSummary}>{t("已配置 {count} 个备用密钥", { count: value.keys.length })}</span>}
        <Button size="small" disabled={!ready} onClick={() => setKeys([...value.keys, ""])}>{t("添加备用密钥")}</Button>
      </div>
    </div>
    {value.state === "loading" && <span className={styles.backupKeysHint}>{t("正在读取备用密钥…")}</span>}
    {value.state === "error" && <span className={styles.backupKeysError}>{t("读取备用密钥失败：{error}", { error: value.error ?? "" })}</span>}
    {ready && value.keys.map((key, index) => <div className={styles.backupKeysRow} key={index}>
      <SecretTextInput
        autoComplete="off"
        placeholder={t("备用密钥 {index}", { index: index + 1 })}
        value={key}
        onChange={(event) => setKeys(value.keys.map((item, itemIndex) => itemIndex === index ? event.target.value : item))}
      />
      <button type="button" className={`${controls.iconButton} ${controls.danger}`} aria-label={t("删除备用密钥")} onClick={() => setKeys(value.keys.filter((_, itemIndex) => itemIndex !== index))}>
        <Icon icon={trashIcon} size="1.1em" />
      </button>
    </div>)}
    {warning && <span className={styles.backupKeysError}>{warning}</span>}
    {ready && !value.enabled && <span className={styles.backupKeysHint}>{t("关闭后保存将清空全部备用密钥。")}</span>}
    {ready && value.enabled && <span className={styles.backupKeysHint}>{t("留空的条目不会保存；删除全部备用密钥后保存即可清空。")}</span>}
  </div>;
}

/** 独立 Web 控制台无法读取原值，只保留整体替换写入；保存为空表示清空全部备用密钥。 */
export function ReplaceBackupKeysField({ value, warning, onChange }: {
  value: Extract<BackupKeysDraft, { mode: "replace" }>;
  warning: string | null;
  onChange: (value: BackupKeysDraft) => void;
}) {
  return <div className={`${styles.fullWidth} ${styles.jsonOption}`}>
    <div className={styles.backupKeysHeader}>
      <span>{t("备用密钥")}</span>
      <div className={styles.backupKeysActions}>
        {value.count > 0 && !value.replace && <span className={styles.backupKeysSummary}>{t("已配置 {count} 个备用密钥", { count: value.count })}</span>}
        <Button size="small" onClick={() => onChange(value.replace ? { ...value, replace: false, text: "" } : { ...value, replace: true })}>{value.replace ? t("取消") : t("替换备用密钥")}</Button>
      </div>
    </div>
    {value.replace && <textarea
      className={styles.backupKeysInput}
      spellCheck={false}
      autoComplete="off"
      aria-label={t("备用密钥")}
      placeholder={t("每行一个密钥")}
      value={value.text}
      onChange={(event) => onChange({ ...value, text: event.target.value })}
    />}
    {value.replace && <span className={styles.backupKeysHint}>{t("每行一个；替换时保存为空将清除全部备用密钥。")}</span>}
    {warning && <span className={styles.backupKeysError}>{warning}</span>}
  </div>;
}

function effortOptions(optional: boolean) {
  return [
    ...(optional ? [{ value: "", label: t("不设置") }] : []),
    { value: "low", label: "Low" },
    { value: "medium", label: "Medium" },
    { value: "high", label: "High" },
    { value: "xhigh", label: "Extra High" },
    { value: "max", label: "Max" },
    { value: "ultra", label: "Ultra" },
  ];
}

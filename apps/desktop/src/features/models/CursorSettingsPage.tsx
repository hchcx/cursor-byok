import { useCallback, useEffect, useRef, useState } from "react";
import { useNavigate } from "react-router-dom";
import { api, configuredPluginModels, desktopRuntime, type Model, type ModelInput, type ProviderConnection } from "../../shared/api";
import { CursorCaGate, CursorCaProvider, CursorModelGate, CursorModelProvider } from "./CursorGates";
import { CursorModelCards, cursorModelGroups, type CursorModelGroup, type CursorModelGrouping } from "./CursorModelCards";
import { ProviderManager } from "./ProviderManager";
import { CursorModelEditor, emptyCursorModelDraft, type CursorModelDraft } from "./CursorModelEditor";
import { CursorModelTestResult, type CursorModelTestState } from "./CursorModelTestResult";
import styles from "./CursorSettings.module.scss";
import { PageContent } from "../../shell/layout/PageContent";
import { LegacyModelImport } from "./LegacyModelImport";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import controls from "../../shared/ui/Controls.module.scss";
import { Icon } from "../../shared/ui/Icon";
import { Modal } from "../../shared/ui/Modal";
import { Switch } from "../../shared/ui/Switch";
import { TooltipTrigger } from "../../shared/ui/TooltipTrigger";
import { addIcon } from "../../shared/ui/icons";
import { useMessage } from "../../shared/ui/message";
import { PageActions } from "../../shell/PageActions";
import { appStore, useAppStore } from "../../shared/store/appStore";

export function CursorSettingsPage() {
  const { models, cursorHarness, cursorBusy, plugins } = useAppStore();
  const navigate = useNavigate();
  const message = useMessage();
  const [providers, setProviders] = useState<ProviderConnection[]>([]);
  const [managing, setManaging] = useState(false);
  useEffect(() => {
    let active = true;
    void api.providers().then((items) => { if (active) setProviders(items); }, (cause) => { if (active) message(errorText(cause)); });
    return () => { active = false; };
  }, [models, managing, message]);
  const [draft, setDraft] = useState<CursorModelDraft | null>(null);
  const [editing, setEditing] = useState<Model | null>(null);
  const [modelOptions, setModelOptions] = useState<string[]>([]);
  const [discovering, setDiscovering] = useState(false);
  const [caCommand, setCaCommand] = useState<string | null>(null);
  const [waitingForCaRefresh, setWaitingForCaRefresh] = useState(false);
  const [deleting, setDeleting] = useState<Model | null>(null);
  const [confirmDisableTakeover, setConfirmDisableTakeover] = useState(false);
  const [testingModelHashes, setTestingModelHashes] = useState<Set<string>>(() => new Set());
  const [modelTestResults, setModelTestResults] = useState<Map<string, CursorModelTestState>>(() => new Map());
  const [savingAndTesting, setSavingAndTesting] = useState(false);
  const [batchTesting, setBatchTesting] = useState(false);
  const [grouping, setGrouping] = useState<CursorModelGrouping>("flat");
  const [settingsGroup, setSettingsGroup] = useState<CursorModelGroup | null>(null);
  const [groupNameDraft, setGroupNameDraft] = useState("");
  const [groupBaseUrlDraft, setGroupBaseUrlDraft] = useState("");
  const [groupApiKeyDraft, setGroupApiKeyDraft] = useState("");
  const [groupSettingsBusy, setGroupSettingsBusy] = useState(false);
  const activeModelTests = useRef(new Map<string, { testId: string; controller: AbortController; cancelling: boolean }>());
  /** 备用密钥读取的世代号：关闭或切换模型后，晚到的响应必须被丢弃。 */
  const backupKeysLoad = useRef(0);
  const caReady = cursorHarness?.ca === "ready";
  const cursorTakenOver = cursorHarness?.settings_applied ?? false;
  const takeoverLabel = cursorTakenOver ? t("关闭接管Cursor") : t("开启接管Cursor");
  const pluginModels = configuredPluginModels(plugins);
  const testTargets = [
    ...models.map((model) => ({ model_hash: model.model_hash, display_name: model.display_name })),
    ...pluginModels.map((model) => ({ model_hash: model.id, display_name: model.displayName })),
  ];
  const providerGroups = cursorModelGroups(models, "provider");
  const typeGroups = cursorModelGroups(models, "type");
  const canGroupByProvider = providerGroups.length > 1;
  const canGroupByType = typeGroups.length > 1;

  useEffect(() => {
    if ((grouping === "provider" && !canGroupByProvider) || (grouping === "type" && !canGroupByType)) {
      setGrouping("flat");
    }
  }, [canGroupByProvider, canGroupByType, grouping]);

  useEffect(() => {
    if (caCommand) void api.copyCursorText(caCommand);
  }, [caCommand]);

  const initializeCa = async () => {
    const status = await appStore.initializeCursorCa();
    if (status?.ca === "untrusted" && status.ca_install_command) setCaCommand(status.ca_install_command);
  };
  const openNew = () => {
    const next = emptyCursorModelDraft();
    next.model.sort_order = models.length + 1;
    // 桌面运行时可以逐条编辑备用密钥；独立 Web 控制台保持只写不读。
    next.backupKeys = desktopRuntime
      ? { mode: "editable", state: "ready", error: null, enabled: false, original: [], keys: [] }
      : next.backupKeys;
    backupKeysLoad.current += 1;
    setEditing(null);
    setModelOptions([]);
    setDraft(next);
  };
  const openEdit = (model: Model) => {
    const hasBackupKeys = !model.provider_id && model.backup_api_key_count > 0;
    const loadSeq = backupKeysLoad.current += 1;
    setEditing(model);
    setModelOptions([model.model_id]);
    setDraft({
      providerId: `builtin/${model.type}`,
      model: modelInput(model),
      openAIExtraParamsText: JSON.stringify(model.openai_extra_params, null, 2),
      customHeadersText: JSON.stringify(model.custom_headers, null, 2),
      anthropicExtraParamsText: JSON.stringify(model.anthropic_extra_params, null, 2),
      backupKeys: desktopRuntime
        ? { mode: "editable", state: hasBackupKeys ? "loading" : "ready", error: null, enabled: hasBackupKeys, original: [], keys: [] }
        : { mode: "replace", count: model.backup_api_key_count, replace: false, text: "" },
    });
    if (!desktopRuntime || !hasBackupKeys) return;
    // 读取成功或失败都只合并备用密钥字段，保留用户在等待期间对其它字段的输入。
    void api.modelBackupKeys(model.model_hash).then(
      (keys) => {
        if (loadSeq !== backupKeysLoad.current) return;
        setDraft((current) => current && current.backupKeys.mode === "editable" && current.backupKeys.state === "loading"
          ? { ...current, backupKeys: { ...current.backupKeys, state: "ready", error: null, original: keys, keys } }
          : current);
      },
      (cause) => {
        if (loadSeq !== backupKeysLoad.current) return;
        setDraft((current) => current && current.backupKeys.mode === "editable" && current.backupKeys.state === "loading"
          ? { ...current, backupKeys: { ...current.backupKeys, state: "error", error: errorText(cause) } }
          : current);
      },
    );
  };
  const discover = async (): Promise<boolean> => {
    if (!draft) return false;
    setDiscovering(true);
    try {
      const custom_headers = parseHeaders(draft.customHeadersText);
      const result = await api.discoverModels({
        type: draft.model.type,
        provider_id: draft.model.provider_id,
        model_hash: editing?.model_hash,
        base_url: draft.model.base_url.trim(),
        use_full_url: draft.model.use_full_url,
        api_key: draft.model.api_key.trim(),
        custom_headers_enabled: draft.model.custom_headers_enabled,
        custom_headers,
      });
      setModelOptions([...new Set(result.models)]);
      return true;
    } catch (cause) {
      message(errorText(cause));
      return false;
    } finally {
      setDiscovering(false);
    }
  };
  const persist = async (): Promise<Model | null> => {
    if (!draft) return null;
    const input = draftInput(draft, editing);
    if (editing) return appStore.updateCursorModel(editing.model_hash, input);
    return (await appStore.createModels([input]))?.[0] ?? null;
  };
  const save = async () => {
    try {
      if (await persist()) {
        backupKeysLoad.current += 1;
        setDraft(null);
        setEditing(null);
      }
    } catch (cause) {
      message(errorText(cause));
    }
  };
  const cancelModelTest = async (modelHash: string) => {
    const active = activeModelTests.current.get(modelHash);
    if (!active || active.cancelling) return;
    active.cancelling = true;
    active.controller.abort();
    try {
      await api.cancelModelTest(modelHash, active.testId);
    } catch (cause) {
      message(t("取消测试失败：{error}", { error: errorText(cause) }), { duration: 5000 });
    }
  };
  const cancelAllModelTests = async () => {
    await Promise.all([...activeModelTests.current.keys()].map((modelHash) => cancelModelTest(modelHash)));
  };
  const testModel = async (model: { model_hash: string; display_name: string }, notify = true): Promise<"success" | "failure" | "cancelled"> => {
    if (activeModelTests.current.has(model.model_hash)) {
      await cancelModelTest(model.model_hash);
      return "cancelled";
    }
    const active = { testId: crypto.randomUUID(), controller: new AbortController(), cancelling: false };
    activeModelTests.current.set(model.model_hash, active);
    setTestingModelHashes((current) => new Set(current).add(model.model_hash));
    try {
      const result = await api.testModel(model.model_hash, active.testId, active.controller.signal);
      setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "success", result }));
      if (notify) message(t("模型 {model} 连通性测试成功（{duration} ms）", { model: model.display_name, duration: result.duration_ms }));
      if (notify) await appStore.refresh();
      return "success";
    } catch (cause) {
      if (active.cancelling || active.controller.signal.aborted) {
        setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "cancelled" }));
        return "cancelled";
      }
      const error = errorText(cause);
      setModelTestResults((current) => new Map(current).set(model.model_hash, { status: "error", error }));
      if (notify) message(t("连通性测试失败：{error}", { error }), { duration: 5000 });
      if (notify) await appStore.refresh();
      return "failure";
    } finally {
      if (activeModelTests.current.get(model.model_hash) === active) activeModelTests.current.delete(model.model_hash);
      setTestingModelHashes((current) => {
        const next = new Set(current);
        next.delete(model.model_hash);
        return next;
      });
    }
  };
  const saveAndTest = async () => {
    setSavingAndTesting(true);
    const pending = draft;
    let saved: Model | null = null;
    try {
      saved = await persist();
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setSavingAndTesting(false);
    }
    if (!saved) return;
    const savedModel = saved;
    setEditing(savedModel);
    if ((pending?.model.provider_id || "") !== (editing?.provider_id || "")) {
      openEdit(savedModel);
    } else if (pending?.backupKeys.mode === "replace") {
      // 控制台只能整体替换：保存成功且草稿未继续编辑时，收起输入并刷新服务端的实际数量。
      setDraft((current) => current === pending && current.backupKeys.mode === "replace" && current.backupKeys.replace
        ? { ...current, backupKeys: { ...current.backupKeys, replace: false, text: "", count: savedModel.backup_api_key_count } }
        : current);
    } else if (pending && backupKeysSubmission(pending) !== undefined) {
      // 服务端会过滤空条目：保存后用实际值刷新基线，但草稿已变化时不覆盖在途编辑。
      const refreshSeq = backupKeysLoad.current += 1;
      void api.modelBackupKeys(savedModel.model_hash).then((keys) => {
        if (refreshSeq !== backupKeysLoad.current) return;
        setDraft((current) => current === pending && current.backupKeys.mode === "editable"
          ? { ...current, backupKeys: { ...current.backupKeys, state: "ready", error: null, enabled: keys.length > 0, original: keys, keys } }
          : current);
      }, () => undefined);
    }
    await testModel(savedModel);
  };
  const testAllModels = async () => {
    if (!testTargets.length || batchTesting) return;
    setBatchTesting(true);
    try {
      const results = await Promise.all(testTargets.map((model) => testModel(model, false)));
      await appStore.refresh();
      const successful = results.filter((result) => result === "success").length;
      const failed = results.filter((result) => result === "failure").length;
      const cancelled = results.filter((result) => result === "cancelled").length;
      message(cancelled > 0
        ? t("连通性测试已取消：成功 {successful}，失败 {failed}", { successful, failed })
        : failed === 0
          ? t("全部 {count} 个模型连通性测试成功", { count: testTargets.length })
          : t("连通性测试完成：成功 {successful}，失败 {failed}", { successful, failed }),
      { duration: failed === 0 && cancelled === 0 ? 2400 : 5000 });
    } finally {
      setBatchTesting(false);
    }
  };
  const duplicateModel = async (model: Model) => {
    const names = new Set(models.map((item) => item.display_name));
    const baseName = t("{name} 副本", { name: model.display_name });
    let displayName = baseName;
    let suffix = 2;
    while (names.has(displayName)) {
      displayName = `${baseName} ${suffix}`;
      suffix += 1;
    }
    const created = await appStore.createModels([{
      ...modelInput(model),
      copy_from: model.model_hash,
      sort_order: models.length + 1,
      display_name: displayName,
    }]);
    if (created) message(t("模型已复制"));
  };
  const openGroupSettings = (group: CursorModelGroup) => {
    setGroupNameDraft(group.models.find((model) => model.group_name?.trim())?.group_name?.trim() ?? "");
    setGroupBaseUrlDraft(sharedValue(group.models.map((model) => model.base_url)) ?? "");
    setGroupApiKeyDraft(sharedValue(group.models.map((model) => model.api_key)) ?? "");
    setSettingsGroup(group);
  };
  const saveGroupSettings = async () => {
    if (!settingsGroup) return;
    const group_name = groupNameDraft.trim() || null;
    const base_url = groupBaseUrlDraft.trim();
    const api_key = groupApiKeyDraft.trim();
    // 修改服务器地址会移动请求端点；若组内已有备用密钥，后端会拒绝隐式沿用旧密钥。
    // 下面的写入是逐个顺序执行，为避免只成功一部分，这里先整组拦截并提示逐个模型明确替换或清除。
    const movesEndpoint = Boolean(base_url) && settingsGroup.models.some((model) => model.base_url !== base_url);
    if (movesEndpoint && settingsGroup.models.some((model) => model.backup_api_key_count > 0)) {
      message(t("该分组已有模型配置了备用密钥，修改服务器地址会让旧密钥被隐式使用。请逐个编辑这些模型，明确替换或清除备用密钥后再修改地址。"), { duration: 6000 });
      return;
    }
    setGroupSettingsBusy(true);
    try {
      for (const model of settingsGroup.models) {
        // 批量分组更新不携带每模型并发设置与备用密钥，避免非预期覆盖。
        const { max_concurrency_per_key: _concurrency, ...base } = modelInput(model);
        const input: ModelInput = {
          ...base,
          group_name,
          ...(base_url && !model.provider_id ? { base_url } : {}),
          ...(api_key && !model.provider_id ? { api_key } : {}),
        };
        if (input.group_name === (model.group_name ?? null)
          && input.base_url === model.base_url
          && input.api_key === model.api_key) continue;
        await api.updateModel(model.model_hash, input);
      }
      await appStore.refresh();
      setSettingsGroup(null);
    } catch (cause) {
      message(errorText(cause));
    } finally {
      setGroupSettingsBusy(false);
    }
  };
  const reorderModels = useCallback(async (modelHashes: string[]) => {
    if (!await appStore.reorderCursorModels(modelHashes)) {
      message(appStore.getSnapshot().error || t("排序失败"));
    }
  }, [message]);

  const list = <CursorModelCards
    models={models}
    pluginModels={pluginModels}
    grouping={grouping}
    disabled={cursorBusy}
    testingModelHashes={testingModelHashes}
    testResults={modelTestResults}
    onTest={(model) => void testModel(model)}
    onEnable={(model) => void appStore.setCursorModelEnabled(model.model_hash, true)}
    onEdit={openEdit}
    onDuplicate={(model) => void duplicateModel(model)}
    onDelete={setDeleting}
    onTestPluginModel={(model) => void testModel({ model_hash: model.id, display_name: model.displayName })}
    onPluginSettings={() => navigate("/plugins")}
    onReorder={reorderModels}
    onGroupSettings={openGroupSettings}
  />;

  const refreshCa = async () => {
    await appStore.refresh();
    if (appStore.getSnapshot().cursorHarness?.ca !== "ready") setWaitingForCaRefresh(false);
  };
  const openCaTerminal = () => {
    if (caCommand) void api.openCursorCaInstallTerminal(caCommand).catch((cause) => message(errorText(cause)));
    setCaCommand(null);
    setWaitingForCaRefresh(true);
  };
  const content = <CursorCaProvider><CursorCaGate busy={cursorBusy} waitingForRefresh={waitingForCaRefresh} onInitialize={() => void initializeCa()} onRefresh={() => void refreshCa()}>
    <div className={styles.page}>
      <LegacyModelImport>{({ busy: importingLegacyModels, previewing, open }) =>
        <CursorModelProvider><CursorModelGate busy={cursorBusy || importingLegacyModels} previewingImport={previewing} onAdd={openNew} onImport={open}>{list}</CursorModelGate></CursorModelProvider>
      }</LegacyModelImport>
    </div>
  </CursorCaGate></CursorCaProvider>;

  const editorTestState = editing ? modelTestResults.get(editing.model_hash) : undefined;
  const editorTesting = Boolean(editing && testingModelHashes.has(editing.model_hash));
  const activeGroups = grouping === "provider" ? providerGroups : typeGroups;
  const pluginSectionHeight = pluginModels.length > 0 ? 60 + pluginModels.length * 56 : 0;
  const estimatedModelHeight = grouping === "flat"
    ? Math.max(380, Math.ceil(models.length / 3) * 196 + pluginSectionHeight)
    : Math.max(380, activeGroups.reduce((height, group) => height + 60 + group.models.length * 56, 0) + Math.max(0, activeGroups.length - 1) * 20 + pluginSectionHeight);

  return <>
    <PageActions position="left">
      <div className={styles.takeoverActions}>
        <span className={styles.takeoverStatus}>{cursorTakenOver ? t("已接管") : t("未接管")}</span>
        <TooltipTrigger label={takeoverLabel}>
          <Switch
            checked={cursorTakenOver}
            disabled={cursorBusy || (!cursorTakenOver && !caReady)}
            label={takeoverLabel}
            onChange={(enabled) => {
              if (enabled) void appStore.setCursorEnabled(true);
              else setConfirmDisableTakeover(true);
            }}
          />
        </TooltipTrigger>
        {testTargets.length > 0 && <div className={styles.groupActions} role="group" aria-label={t("操作")}>
          <button type="button" aria-pressed={grouping === "flat"} onClick={() => setGrouping("flat")}>{t("默认平铺")}</button>
          {canGroupByProvider && <button type="button" aria-pressed={grouping === "provider"} onClick={() => setGrouping("provider")}>{t("按供应商")}</button>}
          {canGroupByType && <button type="button" aria-pressed={grouping === "type"} onClick={() => setGrouping("type")}>{t("按类型")}</button>}
          <button type="button" disabled={cursorBusy || (!batchTesting && testingModelHashes.size > 0)} onClick={() => void (batchTesting ? cancelAllModelTests() : testAllModels())}>{batchTesting ? t("取消全部测试") : t("一键测试")}</button>
        </div>}
      </div>
    </PageActions>
    <ProviderManager open={managing} providers={providers} onChange={setProviders} onClose={() => setManaging(false)} />
    <PageActions><button type="button" className={controls.secondary} onClick={() => setManaging(true)}>{t("供应商连接")}</button><TooltipTrigger label={caReady ? t("添加模型") : t("请先初始化 CA")}><button className={controls.iconButton} aria-label={t("添加模型")} disabled={!caReady || cursorBusy} onClick={openNew}><Icon icon={addIcon} size="1.1em" /></button></TooltipTrigger></PageActions>
    <PageContent title="Cursor" sections={[{ key: "cursor-settings", estimatedHeight: estimatedModelHeight, content }]} />
    <ConfirmDialog
      open={confirmDisableTakeover}
      title={t("关闭接管Cursor？")}
      cancelLabel={t("取消")}
      confirmLabel={t("关闭接管")}
      onCancel={() => setConfirmDisableTakeover(false)}
      onConfirm={() => {
        setConfirmDisableTakeover(false);
        void appStore.setCursorEnabled(false);
      }}
    >
      <p>{t("关闭后将移除 Cursor 本地代理配置。如果你需要登陆官方账号，通常不需要关闭操作，推荐直接登陆你的账号即可(byok模型与官方账号的模型已支持无缝衔接)，是否继续关闭并清理代理？")}</p>
    </ConfirmDialog>
    <Modal fullHeight open={draft !== null} title={editing ? t("编辑模型") : t("添加模型")} banner={draft && (editorTesting || editorTestState) ? <CursorModelTestResult state={editorTestState} testing={editorTesting} /> : undefined} busy={cursorBusy || savingAndTesting} onClose={() => { backupKeysLoad.current += 1; if (editing && editorTesting) void cancelModelTest(editing.model_hash); setDraft(null); setEditing(null); }} onSubmit={() => void save()} submitLabel={t("保存")} secondaryAction={<button type="button" className={controls.secondary} disabled={cursorBusy || savingAndTesting} onClick={() => void (editorTesting && editing ? cancelModelTest(editing.model_hash) : saveAndTest())}>{savingAndTesting ? t("处理中…") : editorTesting ? t("取消测试") : t("保存并测试")}</button>}>
      {draft && <>
        <CursorModelEditor providers={providers} editing={editing} draft={draft} modelOptions={modelOptions} discovering={discovering} onChange={setDraft} onDiscover={discover} backupKeysWarning={editing ? backupKeysEndpointWarning(draft, editing) : null} />
      </>}
    </Modal>
    <ConfirmDialog open={caCommand !== null} title={t("安装本地 CA")} cancelLabel={t("关闭")} confirmLabel={t("打开终端")} onCancel={() => setCaCommand(null)} onConfirm={openCaTerminal}>
      <div className={styles.editor}><strong>{t("需要授权安装证书")}</strong><span>{t("安装命令已自动复制。点击“打开终端”，将命令粘贴到终端中执行，并按提示输入密码。")}</span><pre className={styles.command}>{caCommand}</pre></div>
    </ConfirmDialog>
    <Modal open={settingsGroup !== null} title={t("分组设置")} busy={groupSettingsBusy || cursorBusy} onClose={() => setSettingsGroup(null)} onSubmit={() => void saveGroupSettings()} submitLabel={t("保存")}>
      {settingsGroup && <div className={styles.editor}>
        <FormField label={t("分组名称")} hint={t("应用于该分组下的全部模型，并作为 Cursor 模型选择器中的徽章标签；清空则恢复显示服务器域名。")}>
          <TextInput placeholder={settingsGroup.key} value={groupNameDraft} onChange={(event) => setGroupNameDraft(event.target.value)} />
        </FormField>
        {settingsGroup.models.some((model) => model.provider_id) && <span className={styles.backupKeysHint}>{t("共享连接请在供应商连接中修改。")}</span>}
        <FormField label={t("服务器地址")} hint={t("修改后应用于该分组下的全部模型；留空保持各模型现有配置不变。")}>
          <TextInput placeholder={t("留空保持不变")} value={groupBaseUrlDraft} onChange={(event) => setGroupBaseUrlDraft(event.target.value)} />
        </FormField>
        <FormField label="API Key" hint={t("修改后应用于该分组下的全部模型；留空保持各模型现有配置不变。")}>
          <SecretTextInput placeholder={t("留空保持不变")} autoComplete="off" value={groupApiKeyDraft} onChange={(event) => setGroupApiKeyDraft(event.target.value)} />
        </FormField>
      </div>}
    </Modal>
    <ConfirmDialog open={deleting !== null} title={t("删除模型")} cancelLabel={t("取消")} confirmLabel={t("删除")} onCancel={() => setDeleting(null)} onConfirm={() => { if (deleting) void appStore.deleteModel(deleting.model_hash); setDeleting(null); }}><p>{t("确定删除这个模型吗？")}</p></ConfirmDialog>
  </>;
}

function modelInput(model: Model): ModelInput {
  // 备用密钥数量与启用/停用状态只是只读摘要，不能作为输入回写；备用密钥明文也不在这里携带。
  const {
    model_hash: _hash,
    created_at_ms: _created,
    updated_at_ms: _updated,
    backup_api_key_count: _count,
    enabled: _enabled,
    disabled_reason: _reason,
    disabled_at_ms: _disabledAt,
    ...input
  } = model;
  return input;
}

/** 组内所有模型取值一致时返回该值,否则返回 null(表单留空表示保持不变)。 */
function sharedValue(values: string[]): string | null {
  const [first, ...rest] = values;
  if (first === undefined) return null;
  return rest.every((value) => value === first) ? first : null;
}

function draftInput(draft: CursorModelDraft, original: Model | null): ModelInput {
  // 备用密钥数组只由实际编辑产生；草稿中即使残留也不直接回写。
  const { backup_api_keys: _backupKeys, ...draftModel } = draft.model;
  const model: ModelInput = {
    ...draftModel,
    display_name: draft.model.display_name.trim(),
    base_url: draft.model.base_url.trim(),
    api_key: draft.model.api_key.trim(),
    tooltip_data: draft.model.tooltip_data.trim(),
    model_id: draft.model.model_id.trim(),
    openai_extra_params: parseObject(draft.openAIExtraParamsText, t("OpenAI 额外参数")),
    custom_headers: parseHeaders(draft.customHeadersText),
    anthropic_extra_params: parseObject(draft.anthropicExtraParamsText, t("Anthropic 额外参数")),
  };
  if (!model.display_name || (!model.provider_id && (!model.base_url || (!model.api_key && !original))) || !model.tooltip_data || !model.model_id) throw new Error(t("服务器地址或完整请求 URL、API Key、模型名称、显示名称和备注不能为空"));
  for (const [label, value] of [[t("上下文窗口 Token"), model.context_window_tokens], [t("最大输出 Token"), model.type === "anthropic" ? model.anthropic_max_tokens : model.max_completion_tokens], [t("思考预算 Token"), model.thinking_budget_tokens]] as const) {
    if (value !== null && (!Number.isSafeInteger(value) || value <= 0)) throw new Error(t("{label} 必须是大于 0 的整数", { label }));
  }
  const concurrency = model.max_concurrency_per_key;
  if (concurrency !== undefined && (!Number.isInteger(concurrency) || concurrency < 0 || concurrency > 1024)) {
    throw new Error(t("每密钥并发上限必须是 0 到 1024 之间的整数"));
  }
  const backupKeysWarning = backupKeysEndpointWarning(draft, original);
  if (backupKeysWarning) throw new Error(backupKeysWarning);
  const backupKeys = draft.model.provider_id ? undefined : backupKeysSubmission(draft);
  if (backupKeys) model.backup_api_keys = backupKeys;
  return model;
}

/**
 * 待提交的备用密钥：标准化后实际值没有变化时返回 undefined（省略，保持服务端原值），
 * 明确删光或关闭开关时返回 []；只有真实改动才会带上完整列表。
 */
function backupKeysSubmission(draft: CursorModelDraft): string[] | undefined {
  const backupKeys = draft.backupKeys;
  if (backupKeys.mode === "replace") return backupKeys.replace ? parseBackupKeys(backupKeys.text) : undefined;
  // 读取中或读取失败时无法确认现有密钥，绝不能当作空数组覆盖服务端配置。
  if (backupKeys.state !== "ready") return undefined;
  // 开关关闭表示明确清空；原本就没有密钥时无需提交空数组。
  if (!backupKeys.enabled) return normalizeBackupKeys(backupKeys.original).length > 0 ? [] : undefined;
  const submitted = normalizeBackupKeys(backupKeys.keys);
  const original = normalizeBackupKeys(backupKeys.original);
  if (submitted.length === original.length && submitted.every((key, index) => key === original[index])) return undefined;
  return submitted;
}

/** 请求端点或协议是否发生变化；Gemini 的模型标识也决定请求地址。 */
function requestEndpointChanged(original: Model, draft: CursorModelDraft): boolean {
  return original.type !== draft.model.type
    || original.base_url.trim() !== draft.model.base_url.trim()
    || original.use_full_url !== draft.model.use_full_url
    || original.openai_endpoint !== draft.model.openai_endpoint
    || (original.type === "gemini" && original.model_id.trim() !== draft.model.model_id.trim());
}

/**
 * 端点或协议变化时，后端会拒绝隐式沿用旧备用密钥。若提交的列表仍包含旧密钥，
 * 就地提示并阻止保存；未编辑密钥时不提示，交给后端明确拒绝。
 */
function backupKeysEndpointWarning(draft: CursorModelDraft, original: Model | null): string | null {
  if (draft.model.provider_id || !original || !requestEndpointChanged(original, draft)) return null;
  const backupKeys = draft.backupKeys;
  if (backupKeys.mode !== "editable" || backupKeys.state !== "ready") return null;
  const submitted = backupKeysSubmission(draft);
  if (!submitted) return null;
  const retained = new Set(normalizeBackupKeys(backupKeys.original));
  if (!submitted.some((key) => retained.has(key))) return null;
  return t("请求端点或协议已变化，保留的旧备用密钥不能继续使用。请先移除旧密钥，或换成新端点的密钥后再保存。");
}

/** 备用密钥按行解析，去空白并去重；返回空数组表示显式清除全部备用密钥。 */
function parseBackupKeys(text: string): string[] {
  return [...new Set(text.split(/\r?\n/).map((line) => line.trim()).filter(Boolean))];
}

/** 备用密钥列表的标准化值：去首尾空白并丢弃空条目。 */
function normalizeBackupKeys(keys: string[]): string[] {
  return keys.map((key) => key.trim()).filter(Boolean);
}

function parseHeaders(text: string): Record<string, string> {
  const parsed = parseObject(text, t("自定义 Headers"));
  if (Object.values(parsed).some((value) => typeof value !== "string")) throw new Error(t("自定义 Headers 的值必须都是字符串"));
  return parsed as Record<string, string>;
}

function parseObject(text: string, label: string): Record<string, unknown> {
  let parsed: unknown;
  try { parsed = JSON.parse(text || "{}"); } catch { throw new Error(t("{label} 必须是有效 JSON", { label })); }
  if (!parsed || Array.isArray(parsed) || typeof parsed !== "object") throw new Error(t("{label} 必须是 JSON 对象", { label }));
  return parsed as Record<string, unknown>;
}

function errorText(cause: unknown) {
  return cause instanceof Error ? cause.message : String(cause);
}

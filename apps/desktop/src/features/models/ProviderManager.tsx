import { useState } from "react";
import { api, type ModelType, type ProviderConnection } from "../../shared/api";
import { appStore } from "../../shared/store/appStore";
import { Button } from "../../shared/ui/Button";
import { Checkbox } from "../../shared/ui/Checkbox";
import { ConfirmDialog } from "../../shared/ui/ConfirmDialog";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import { JsonEditor } from "../../shared/ui/JsonEditor";
import { Modal } from "../../shared/ui/Modal";
import { Select } from "../../shared/ui/Select";
import { useMessage } from "../../shared/ui/message";
import { ReplaceBackupKeysField, type BackupKeysDraft } from "./CursorModelEditor";
import styles from "./CursorSettings.module.scss";

function form(provider?: ProviderConnection) {
  const backups: Extract<BackupKeysDraft, { mode: "replace" }> = {
    mode: "replace", count: provider?.backup_api_key_count ?? 0, replace: false, text: "",
  };
  return {
    id: provider?.id, name: provider?.name ?? "", url: provider?.base_url ?? "", full: provider?.use_full_url ?? false,
    count: provider?.model_count ?? 0, key: "", backups, limit: provider?.max_concurrency_per_key ?? 0,
    headers: "{}", enabled: provider?.custom_headers_enabled ?? false, replaceHeaders: !provider?.has_headers,
  };
}

export function ProviderManager({ open, providers, onChange, onClose }: {
  open: boolean;
  providers: ProviderConnection[];
  onChange: (items: ProviderConnection[]) => void;
  onClose: () => void;
}) {
  const message = useMessage();
  const [draft, setDraft] = useState<ReturnType<typeof form> | null>(null);
  const [deleting, setDeleting] = useState<ProviderConnection | null>(null);
  const [busy, setBusy] = useState(false);
  const [protocol, setProtocol] = useState<ModelType>("openai");
  const run = async (action: () => Promise<void>) => {
    setBusy(true);
    try { await action(); }
    catch (cause) { message(cause instanceof Error ? cause.message : String(cause)); }
    finally { setBusy(false); }
  };
  const save = async () => {
    if (!draft) return;
    let headers: Record<string, string> | undefined;
    if (draft.replaceHeaders) {
      try { headers = JSON.parse(draft.headers); }
      catch { throw new Error(t("{label} 必须是有效 JSON", { label: t("自定义 Headers") })); }
      if (!headers || typeof headers !== "object" || Array.isArray(headers) || Object.values(headers).some((value) => typeof value !== "string")) throw new Error(t("自定义 Headers 的值必须都是字符串"));
    }
    const saved = await api.saveProvider(draft.id, {
      name: draft.name, base_url: draft.url, use_full_url: draft.full, api_key: draft.key,
      max_concurrency_per_key: draft.limit, custom_headers_enabled: draft.enabled, custom_headers: headers,
      backup_api_keys: draft.backups.replace ? draft.backups.text.split(/\r?\n/) : undefined,
    });
    setDraft(null);
    onChange(draft.id ? providers.map((item) => item.id === saved.id ? saved : item) : [...providers, saved]);
    await appStore.refresh();
  };
  const test = (item: ProviderConnection) => run(async () => {
    const count = await api.testProvider(item.id, protocol);
    message(t("连接成功，发现 {count} 个模型", { count }));
  });
  const remove = () => run(async () => {
    if (!deleting) return;
    await api.removeProvider(deleting.id);
    onChange(providers.filter((item) => item.id !== deleting.id));
    setDeleting(null);
  });
  return <>
    <Modal open={open && !deleting} title={draft ? draft.id ? t("编辑连接") : t("新增连接") : t("供应商连接")} busy={busy}
      closeLabel={draft ? t("取消") : t("关闭")} onClose={() => draft ? setDraft(null) : onClose()}
      onSubmit={draft ? () => void run(save) : () => setDraft(form())} submitLabel={draft ? t("保存") : t("新增连接")}>
      {draft ? <div className={styles.editor}>
        <span className={styles.backupKeysHint}>{t("更改将影响 {count} 个关联模型。", { count: draft.count })} {t("共享地址、请求头和密钥池。并发上限按供应商的每把密钥计算。")}</span>
        <div className={styles.grid}>
          <FormField label={t("显示名称")}><TextInput value={draft.name} onChange={(e) => setDraft({ ...draft, name: e.target.value })} /></FormField>
          <FormField label="API Key"><SecretTextInput autoComplete="off" placeholder={draft.id ? t("留空保持不变") : "sk-…"} value={draft.key} onChange={(e) => setDraft({ ...draft, key: e.target.value })} /></FormField>
          <div className={styles.urlField}>
            <FormField label={draft.full ? t("完整请求 URL") : t("服务器地址")}><TextInput value={draft.url} placeholder="https://…" onChange={(e) => setDraft({ ...draft, url: e.target.value })} /></FormField>
            <Checkbox checked={draft.full} label={t("使用完整请求地址")} onChange={(full) => setDraft({ ...draft, full })} />
          </div>
          <FormField label={t("每密钥并发上限")} hint={t("0 表示不限，范围 0–1024。")}><TextInput type="number" min={0} max={1024} step={1} value={draft.limit} onChange={(e) => setDraft({ ...draft, limit: Number(e.target.value) })} /></FormField>
          <ReplaceBackupKeysField value={draft.backups} warning={null} onChange={(backups) => { if (backups.mode === "replace") setDraft({ ...draft, backups }); }} />
        </div>
        <Checkbox label={t("自定义 Headers")} checked={draft.enabled} onChange={(enabled) => setDraft({ ...draft, enabled })} />
        {draft.id && <Checkbox label={t("替换已保存的请求头")} checked={draft.replaceHeaders} onChange={(replaceHeaders) => setDraft({ ...draft, replaceHeaders })} />}
        {draft.replaceHeaders && (draft.enabled || draft.id) && <JsonEditor ariaLabel={t("自定义 Headers")} value={draft.headers} onChange={(headers) => setDraft({ ...draft, headers })} />}
      </div> : <div className={styles.editor}>
        <span className={styles.backupKeysHint}>{t("共享地址、请求头和密钥池。并发上限按供应商的每把密钥计算。")}</span>
        {providers.length > 0 && <FormField label={t("测试协议（读取模型列表）")}>
          <Select ariaLabel={t("请求协议")} value={protocol} options={[{ value: "openai", label: "OpenAI" }, { value: "anthropic", label: "Anthropic" }, { value: "gemini", label: "Gemini" }]} onChange={(value) => setProtocol(value as ModelType)} />
        </FormField>}
        {providers.map((item) => <div key={item.id} className={styles.connectionRow}>
          <div><strong>{item.name}</strong> · {t("{count} 个模型", { count: item.model_count })}<div className={styles.backupKeysHint}>{item.base_url}</div></div>
          <div className={styles.backupKeysActions}>
            <Button size="small" disabled={busy} onClick={() => void test(item)}>{t("测试")}</Button>
            <Button size="small" disabled={busy} onClick={() => setDraft(form(item))}>{t("编辑")}</Button>
            <Button size="small" disabled={busy || item.model_count > 0} onClick={() => setDeleting(item)}>{t("删除")}</Button>
          </div>
        </div>)}
      </div>}
    </Modal>
    <ConfirmDialog open={!!deleting} title={t("删除连接")} cancelLabel={t("取消")} confirmLabel={t("删除")} onCancel={() => setDeleting(null)} onConfirm={() => void remove()}><p>{deleting?.name} · {deleting?.base_url}</p></ConfirmDialog>
  </>;
}

import { useState } from "react";
import { billingApi, type BillingOptions } from "../../shared/api";
import { billingChanged, useBillingData } from "../billing/useBilling";
import { Button } from "../../shared/ui/Button";
import { Switch } from "../../shared/ui/Switch";
import { useMessage } from "../../shared/ui/message";
import styles from "./ProxySettingsCard.module.scss";

export function CatalogSettings() {
  const { data, failed, reload } = useBillingData(billingApi.options);
  const [busy, setBusy] = useState(false);
  const message = useMessage();
  const change = async (options?: BillingOptions) => {
    setBusy(true);
    try {
      if (options) await billingApi.saveOptions(options);
      if (!options || (options.automatic && !data?.settings.automatic)) {
        const results = await billingApi.sync(!!options);
        if (results) message(results.every(Boolean) ? t("价格目录已更新") : t("部分或全部同步失败，已保留上次成功的价格。"));
      }
    } catch { message(t("操作失败，请重试")); }
    finally { setBusy(false); billingChanged(); }
  };
  if (failed) return <Button onClick={reload}>{t("读取失败，请重试")}</Button>;
  if (!data) return <small>{t("加载中…")}</small>;
  return <>
    <small>{t("仅下载公共价格目录，不上传本地配置或记录。优先使用 models.dev，其次 LiteLLM；同步失败保留本机缓存。")}</small>
    <div className={styles.row}>
      <span>{["models.dev", "LiteLLM"].map((name, i) => `${name}: ${data.synced[i] ? new Date(data.synced[i]!).toLocaleString() : t("未同步")}`).join(" · ")}</span>
      <Button size="small" disabled={busy} onClick={() => void change()}>{t("同步价格")}</Button>
    </div>
    <div className={styles.row}>{t("桌面运行时每天自动同步")}
      <Switch checked={data.settings.automatic} label={t("桌面运行时每天自动同步")} disabled={busy} onChange={(automatic) => void change({ ...data.settings, automatic })} />
    </div>
    <div className={styles.row}>{t("模型未匹配时采用下方单价（美元 / 百万 Token）")}
      <Switch checked={data.settings.fallback} label={t("自定义兜底")} disabled={busy} onChange={(fallback) => void change({ ...data.settings, fallback })} />
    </div>
  </>;
}

import { useState } from "react";
import { billingApi, type Gateway } from "../../shared/api";
import { billingChanged, useBillingData } from "../billing/useBilling";
import { Button } from "../../shared/ui/Button";
import { FormField, SecretTextInput, TextInput } from "../../shared/ui/FormControls";
import { Select } from "../../shared/ui/Select";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import styles from "./ProxySettingsCard.module.scss";

export function GatewaySettingsCard() {
  const { data, failed, reload } = useBillingData(billingApi.gateways);
  const [kind, setKind] = useState<Gateway["kind"]>("Magpie");
  const [origin, setOrigin] = useState("");
  const [token, setToken] = useState("");
  const [busy, setBusy] = useState(false);
  const message = useMessage();
  const save = async (remove?: Gateway) => {
    setBusy(true);
    try {
      await billingApi.editGateway(remove ?? { kind, origin }, !!remove, remove ? undefined : token);
      setToken("");
      setOrigin("");
      billingChanged();
    } catch {
      message(t("保存失败，请检查本机地址、授权密钥及网关数量（最多 16 个）。"));
    } finally { setBusy(false); }
  };
  return <TitledCard title={t("网关配额")}>
    <div className={styles.content}>
      <small>{t("只读查询授权的回环地址。CPAMC / CLIProxyAPI 仅显示管理接口已附带的配额，不代发外部请求。密钥仅存本机数据库。")}</small>
      {failed && <Button onClick={reload}>{t("读取失败，请重试")}</Button>}
      {data?.map((gateway) => <div className={styles.row} key={gateway.origin}>
        <span>{gateway.kind} · {gateway.origin} · {gateway.authorized ? t("已配置密钥") : t("无密钥")}</span>
        <Button size="small" disabled={busy} onClick={() => void save(gateway)}>{t("撤销授权")}</Button>
      </div>)}
      <div className={styles.row}>
        <span>{t("网关类型")}</span>
        <div className={styles.control}><Select ariaLabel={t("网关类型")} value={kind} disabled={busy} options={["Magpie", "CPAMC"].map((value) => ({ value, label: value }))} onChange={(value) => { setKind(value as Gateway["kind"]); setToken(""); }} /></div>
      </div>
      <FormField label={t("本机地址（不含路径）")}><TextInput disabled={busy} placeholder="http://127.0.0.1:8080" value={origin} onChange={(e) => setOrigin(e.target.value)} /></FormField>
      <FormField label={kind === "Magpie" ? t("授权密钥（可选）") : t("管理密钥")}><SecretTextInput disabled={busy} autoComplete="new-password" value={token} onChange={(e) => setToken(e.target.value)} /></FormField>
      <Button disabled={busy || !data || !origin.trim() || (kind === "CPAMC" && !token.trim())} onClick={() => void save()}>{t("授权读取并替换同地址配置")}</Button>
    </div>
  </TitledCard>;
}

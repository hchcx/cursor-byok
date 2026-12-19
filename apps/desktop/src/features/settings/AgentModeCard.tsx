import { useEffect, useState } from "react";
import { api, type AgentMode } from "../../shared/api";
import { Switch } from "../../shared/ui/Switch";
import { TitledCard } from "../../shared/ui/TitledCard";
import { useMessage } from "../../shared/ui/message";
import styles from "./AppLifecycleSettingsCard.module.scss";

export function AgentModeCard() {
  const message = useMessage();
  const [mode, setMode] = useState<AgentMode>();
  const [saving, setSaving] = useState(false);
  useEffect(() => {
    let disposed = false;
    void api.agentMode().then((value) => {
      if (!disposed) setMode(value);
    }).catch((cause) => { if (!disposed) message(String(cause)); });
    return () => { disposed = true; };
  }, [message]);

  async function save(traditional: boolean) {
    setSaving(true);
    try {
      setMode(await api.setAgentMode(traditional ? "traditional" : "follow_client"));
      message(t("请完全重启 Grok Build 并新建对话。"));
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setSaving(false);
    }
  }

  return <TitledCard title={t("Grok Build 推理模式")}>
    <div className={styles.row}>
      <div>
        <strong>{mode === "traditional" ? t("传统模式") : t("跟随客户端")}</strong>
        <small>{t("默认由客户端选择协议。开启传统模式后，由本地服务调度工具和子任务。切换后请重启客户端并新建对话。")}</small>
      </div>
      <Switch label={t("传统模式")} checked={mode === "traditional"} disabled={!mode || saving} onChange={(enabled) => void save(enabled)} />
    </div>
  </TitledCard>;
}

import { useState } from "react";
import {
  api,
  type LlmCall,
  type ProxyDiagnosticSnapshot,
  type RecordedRequestComparison,
} from "../../shared/api";
import styles from "./CallsPage.module.scss";

export function CallDiagnostics({ calls }: { calls: LlmCall[] }) {
  const [snapshot, setSnapshot] = useState<ProxyDiagnosticSnapshot | null>(null);
  const [left, setLeft] = useState("");
  const [right, setRight] = useState("");
  const [comparison, setComparison] = useState<RecordedRequestComparison | null>(null);
  const [busy, setBusy] = useState(false);
  const [failed, setFailed] = useState(false);

  async function run(action: () => Promise<void>) {
    if (busy) return;
    setBusy(true);
    setFailed(false);
    try {
      await action();
    } catch {
      setFailed(true);
    } finally {
      setBusy(false);
    }
  }

  const refresh = () => run(async () => setSnapshot(await api.proxyDiagnostics()));
  const toggle = () => run(async () => {
    if (snapshot) setSnapshot(await api.setProxyDiagnostics(!snapshot.enabled));
  });
  const compare = () => run(async () => setComparison(await api.compareRecordedRequests(left, right)));

  const options = calls.map((call) => (
    <option key={call.call_id} value={call.call_id}>{call.call_id}</option>
  ));
  const canCompare = left !== right
    && calls.some((call) => call.call_id === left)
    && calls.some((call) => call.call_id === right);

  return (
    <details className={styles.diagnostics} onToggle={(event) => {
      if (event.currentTarget.open && !snapshot) void refresh();
    }}>
      <summary>{t("请求诊断")}</summary>
      <p>{t("代理诊断默认关闭，仅记录已识别的本地请求元数据，不保存正文、密钥或完整地址。")}</p>
      <div className={styles.diagnosticsHeader}>
        <button type="button" disabled={busy || !snapshot} onClick={() => void toggle()}>
          {snapshot?.enabled ? t("停止并清空") : t("开始记录")}
        </button>
        <button type="button" disabled={busy} onClick={() => void refresh()}>{t("刷新")}</button>
      </div>
      {snapshot?.observations.length ? (
        <ul className={styles.diagnosticsList}>
          {snapshot.observations.map((item, index) => (
            <li key={`${item.at_ms}-${item.operation}-${index}`}>
              {item.operation} · {item.method} · {item.format} · {item.status} · {item.response_headers_ms} ms
            </li>
          ))}
        </ul>
      ) : <p>{t("暂无诊断记录")}</p>}
      <div className={styles.diagnosticsHeader}>
        <select aria-label={t("请求 A")} disabled={busy} value={left} onChange={(event) => {
          setLeft(event.target.value);
          setComparison(null);
        }}>
          <option value="">{t("请求 A")}</option>{options}
        </select>
        <select aria-label={t("请求 B")} disabled={busy} value={right} onChange={(event) => {
          setRight(event.target.value);
          setComparison(null);
        }}>
          <option value="">{t("请求 B")}</option>{options}
        </select>
        <button type="button" disabled={busy || !canCompare} onClick={() => void compare()}>
          {t("对比请求结构")}
        </button>
      </div>
      {comparison && (
        <div className={styles.comparison}>
          <section aria-label={t("请求 A")}>
            <strong>{t("请求 A")}</strong>
            <pre>{comparison.left ? JSON.stringify(comparison.left, null, 2) : t("未记录请求结构")}</pre>
          </section>
          <section aria-label={t("请求 B")}>
            <strong>{t("请求 B")}</strong>
            <pre>{comparison.right ? JSON.stringify(comparison.right, null, 2) : t("未记录请求结构")}</pre>
          </section>
        </div>
      )}
      {failed && <p role="alert">{t("读取或更新诊断信息失败")}</p>}
    </details>
  );
}

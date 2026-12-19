import { Link } from "react-router-dom";
import { billingApi, type QuotaReport } from "../../shared/api";
import { PageActions } from "../../shell/PageActions";
import { PageContent } from "../../shell/layout/PageContent";
import { Button } from "../../shared/ui/Button";
import { Card } from "../../shared/ui/Card";
import { useBillingData } from "./useBilling";
import styles from "./Billing.module.scss";

function reason(code: string) {
  switch (code) {
    case "authorization": return t("授权失败");
    case "timeout": return t("请求超时");
    case "unavailable": return t("网关未返回可用的只读配额");
    case "invalid": return t("无效的网关响应");
    default: return t("连接失败");
  }
}
function status(expired: boolean | null) {
  return expired == null ? t("未知") : expired ? t("已过期") : t("有效");
}
function summary(report: QuotaReport) {
  if (!report.accounts.length && !report.errors.length) return t("尚未授权本机网关");
  return t("网关配额 · {count} 个账号 · {errors} 个网关异常", { count: report.accounts.length, errors: report.errors.length });
}
export function QuotasPage() {
  const { data, failed, reload } = useBillingData(billingApi.quotas, 31000);
  return <>
    <PageActions><Button onClick={reload}>{t("刷新")}</Button></PageActions>
    <PageContent title={t("网关配额")} sections={[
      { key: "summary", estimatedHeight: 100, content: <Card className={styles.content}>
        <div>{failed ? t("读取失败，请重试") : data ? summary(data) : t("加载中…")} · <Link to="/settings">{t("管理本机网关")}</Link></div>
        {data && <div className={styles.note}>{t("检查时间：{time} · 缓存 30 秒；仅合并可确认的同一账号。", { time: new Date(data.checked_at).toLocaleString() })}</div>}
        {data?.errors.map(([gateway, code]) => <div key={gateway}>{gateway} · {reason(code)}</div>)}
      </Card> },
      ...(data?.accounts ?? []).map((a, i) => ({ key: `account:${i}`, estimatedHeight: 200, content: <Card className={styles.content}>
        <div>{a.provider || t("未知")} · #{i + 1} · {status(a.expired)} · {a.origins.join(", ")}</div>
        <table className={styles.table}>
          <thead><tr><th>{t("窗口")}</th><th>{t("剩余")}</th><th>{t("重置时间")}</th><th>{t("状态")}</th></tr></thead>
          <tbody>{["5h", "7d", "Credits"].map((label) => {
            const w = a.windows.find((item) => item.label === label);
            return <tr key={label}><td>{label}</td><td>{w ? w.credits ?? `${w.remaining}%` : "—"}</td>
              <td>{w?.resets_at ? new Date(w.resets_at).toLocaleString() : "—"}</td><td>{w ? status(w.expired) : "—"}</td></tr>;
          })}</tbody>
        </table>
      </Card> })),
    ]} />
  </>;
}

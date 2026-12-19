import { useCallback, useState } from "react";
import { billingApi } from "../../shared/api";
import { PageActions } from "../../shell/PageActions";
import { PageContent } from "../../shell/layout/PageContent";
import { Button } from "../../shared/ui/Button";
import { Card } from "../../shared/ui/Card";
import { TextInput } from "../../shared/ui/FormControls";
import { estimateNote, money, source, totals, useBillingData } from "./useBilling";
import styles from "./Billing.module.scss";

function localMonth() {
  const now = new Date();
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}`;
}
export function BillingPage() {
  const [month, setMonth] = useState(localMonth);
  const { data, failed, reload } = useBillingData(useCallback(() => billingApi.usage({ month }), [month]));
  const total = totals(data ?? []);
  const providers = new Map<string, NonNullable<typeof data>>();
  for (const row of data ?? []) {
    const group = providers.get(row.provider) ?? [];
    group.push(row);
    providers.set(row.provider, group);
  }
  return <>
    <PageActions>
      <TextInput type="month" aria-label={t("自然月")} value={month} onChange={(e) => { if (e.target.value) setMonth(e.target.value); }} />
      <Button onClick={reload}>{t("刷新")}</Button>
    </PageActions>
    <PageContent title={t("月度费用")} sections={[
      { key: "summary", estimatedHeight: 116, content: <Card className={styles.content}>
        {failed ? t("读取失败，请重试") : !data ? t("加载中…") : !data.length ? t("暂无数据") :
          t("已计价合计 {cost} · 未计价 {tokens} Token · 缺少用量 {calls} 次", { cost: money(total.usd), tokens: total.unknown.toLocaleString(), calls: total.missing })}
        <div className={styles.note}>{estimateNote()}</div>
      </Card> },
      ...Array.from(providers, ([provider, rows]) => ({ key: `provider:${provider}`, estimatedHeight: 100 + rows.length * 86, content:
        <Card className={styles.content}>
          <div>{provider} · {money(totals(rows).usd)}</div>
          <table className={styles.table}>
            <thead><tr><th>{t("模型 / 单价来源")}</th><th>{t("非缓存输入 / 输出")}</th><th>{t("缓存读 / 写")}</th><th>{t("估算费用")}</th></tr></thead>
            <tbody>{rows.map((row) => <tr key={row.model}>
              <td>{row.model}<div className={styles.note}>{source(row)}</div></td>
              <td>{row.tokens[0].toLocaleString()} / {row.tokens[3].toLocaleString()}</td>
              <td>{row.tokens[1].toLocaleString()} / {row.tokens[2].toLocaleString()}</td>
              <td>{money(row.usd)}<div className={styles.note}>{t("调用 {count} 次", { count: row.calls })}</div></td>
            </tr>)}</tbody>
          </table>
        </Card> })),
    ]} />
  </>;
}

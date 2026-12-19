import { useEffect, useState, useSyncExternalStore } from "react";
import { billingApi, type UsagePrice } from "../../shared/api";

let revision = 0;
const listeners = new Set<() => void>();
function subscribe(listener: () => void) {
  listeners.add(listener);
  return () => { listeners.delete(listener); };
}
export function billingChanged() {
  revision++;
  listeners.forEach((notify) => notify());
}
export function useBillingVersion() {
  return useSyncExternalStore(subscribe, () => revision);
}
export function useBillingData<T>(load: () => Promise<T>, interval?: number) {
  const version = useBillingVersion();
  const [data, setData] = useState<T>();
  const [failed, setFailed] = useState(false);
  const [refresh, setRefresh] = useState(0);
  useEffect(() => {
    let active = true;
    setData(undefined);
    setFailed(false);
    const read = () => load().then((next) => {
      if (active) { setFailed(false); setData(next); }
    }).catch(() => { if (active) setFailed(true); });
    void read();
    const timer = interval ? window.setInterval(() => { if (!document.hidden) void read(); }, interval) : undefined;
    return () => { active = false; window.clearInterval(timer); };
  }, [version, load, interval, refresh]);
  return { data, failed, reload: () => setRefresh((n) => n + 1) };
}
export function useAutomaticPrices() {
  useEffect(() => {
    const sync = () => billingApi.sync(true).then((results) => {
      if (results?.some(Boolean)) billingChanged();
    }).catch(() => { /* Keep the last snapshot; the settings page exposes manual retry. */ });
    void sync();
    const timer = window.setInterval(sync, 3_600_000);
    return () => window.clearInterval(timer);
  }, []);
}
export function money(value?: number | null, maximumFractionDigits = 6) {
  if (value == null) return t("未计价");
  if (maximumFractionDigits === 6 && value > 0 && value < 0.000001) return "< $0.000001";
  return `$${value.toLocaleString(undefined, { minimumFractionDigits: 2, maximumFractionDigits })}`;
}
export function source(row?: UsagePrice) {
  if (!row?.price) return t("未知价格");
  return `${row.price.source === "Custom" ? t("自定义兜底") : row.price.source} · ${new Date(row.price.updated_at).toLocaleString()}`;
}
export function totals(rows: UsagePrice[]) {
  const priced = rows.filter((row) => row.usd != null);
  const usd = priced.length ? priced.reduce((n, row) => n + (row.usd ?? 0), 0) : null;
  const unknown = rows.reduce((n, row) => n + (row.usd == null ? row.tokens.reduce((a, b) => a + b, 0) : 0), 0);
  const missing = rows.reduce((n, row) => n + row.missing_usage, 0);
  const cache = priced.length ? priced.reduce((sum, row) => sum + (row.tokens[1] * (row.price?.rates[1] ?? 0) + row.tokens[2] * (row.price?.rates[2] ?? 0)) / 1e6, 0) : null;
  return { usd, unknown, missing, cache };
}
export function estimateNote() {
  return t("按当前单价估算，并非实付。Anthropic 输入不含缓存；其他协议先扣除缓存读写。缺少所需单价的整行不计入合计。");
}

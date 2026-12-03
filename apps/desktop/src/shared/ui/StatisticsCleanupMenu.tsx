import { useEffect, useState } from "react";
import { api } from "../api";
import { ActionMenu } from "./ActionMenu";
import { ConfirmDialog } from "./ConfirmDialog";
import { useMessage } from "./message";
import { formatBytes } from "../utils/numberFormat";

const COMPACTION_POLL_MS = 1_000;

/** 按保留期清理统计数据,供概览与调用记录页共用。`trash` 为真时先移入回收站。 */
export function StatisticsCleanupMenu({ trash = false, onCleared }: { trash?: boolean; onCleared?: () => void }) {
  const message = useMessage();
  const [confirmDays, setConfirmDays] = useState<number | null>(null);
  const [busy, setBusy] = useState(false);
  const [compacting, setCompacting] = useState(false);
  const options = [
    { days: 90, label: t("清理 3 个月前的数据") },
    { days: 180, label: t("清理 6 个月前的数据") },
    { days: 365, label: t("清理 1 年前的数据") },
  ];

  // 数据行在接口返回时就已删完,文件压缩在后台继续;轮询到结束后再提示最终体积。
  useEffect(() => {
    if (!compacting) return;
    const poll = async () => {
      try {
        const storage = await api.statisticsStorage();
        if (!storage.compacting) {
          setCompacting(false);
          setBusy(false);
          message(t("统计数据处理完成，数据库已压缩至 {size}", { size: formatBytes(storage.database_bytes) }), { duration: 5_000 });
        }
      } catch {
        setCompacting(false);
        setBusy(false);
      }
    };
    void poll();
    const timer = window.setInterval(() => void poll(), COMPACTION_POLL_MS);
    return () => window.clearInterval(timer);
  }, [compacting, message]);

  const clear = async () => {
    if (confirmDays === null) return;
    try {
      setBusy(true);
      const storage = await api.clearStatisticsStorage({ retention_days: confirmDays, trash });
      setConfirmDays(null);
      message(
        trash
          ? t("已将 {days} 天前的统计数据移入回收站，剩余调用 {calls} 条", { days: confirmDays, calls: storage.call_count })
          : t("已清理 {days} 天前的统计数据，剩余调用 {calls} 条", { days: confirmDays, calls: storage.call_count }),
        { duration: 5_000 },
      );
      setCompacting(storage.compacting);
      onCleared?.();
    } catch (cause) {
      message(cause instanceof Error ? cause.message : String(cause));
    } finally {
      setBusy(false);
    }
  };

  return <>
    <ActionMenu
      label={t("清理旧数据")}
      disabled={busy || compacting}
      items={options.map((option) => ({
        id: String(option.days),
        label: option.label,
        onSelect: () => setConfirmDays(option.days),
      }))}
    />
    <ConfirmDialog
      open={confirmDays !== null}
      title={t("清理统计数据")}
      busy={busy}
      dismissibleWhileBusy
      cancelLabel={t("取消")}
      confirmLabel={t("确认清理")}
      onCancel={() => setConfirmDays(null)}
      onConfirm={() => void clear()}
    >
      {trash
        ? t("将把 {days} 天之前的调用记录与追踪记录移入回收站，之后可以在设置中恢复。", { days: confirmDays ?? 0 })
        : t("将删除 {days} 天之前的调用记录与追踪记录，数据库在后台压缩。此操作不可撤销。", { days: confirmDays ?? 0 })}
    </ConfirmDialog>
  </>;
}

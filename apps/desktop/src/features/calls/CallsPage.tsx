import { useEffect } from "react";
import { CallDiagnostics } from "./CallDiagnostics";
import { CallTable } from "./CallTable";
import { PageContent } from "../../shell/layout/PageContent";
import { PageActions } from "../../shell/PageActions";
import { StatisticsCleanupMenu } from "../../shared/ui/StatisticsCleanupMenu";
import { appStore, useAppStore } from "../../shared/store/appStore";
import styles from "./CallsPage.module.scss";

const CALL_REFRESH_INTERVAL_MS = 2_000;

export function CallsPage() {
  const { calls } = useAppStore();

  useEffect(() => {
    let disposed = false;
    const refreshCalls = () => {
      if (!disposed && document.visibilityState === "visible") {
        void appStore.refreshCalls();
      }
    };

    refreshCalls();
    const interval = window.setInterval(refreshCalls, CALL_REFRESH_INTERVAL_MS);
    window.addEventListener("focus", refreshCalls);
    document.addEventListener("visibilitychange", refreshCalls);
    return () => {
      disposed = true;
      window.clearInterval(interval);
      window.removeEventListener("focus", refreshCalls);
      document.removeEventListener("visibilitychange", refreshCalls);
    };
  }, []);

  const content = (
    <div className={styles.page}>
      <CallDiagnostics calls={calls} />
      <div className={styles.callList}>
        <CallTable calls={calls} onDetails={(call) => void appStore.openCallDetails(call.call_id)} />
      </div>
    </div>
  );
  return <>
    <PageActions>
      <StatisticsCleanupMenu onCleared={() => void appStore.refreshCalls()} />
    </PageActions>
    <PageContent fixed title={t("调用")} contentClassName={styles.pageContent} sections={[{ key: "calls", estimatedHeight: 720, content }]} />
  </>;
}

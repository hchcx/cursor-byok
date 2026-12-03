import type { ModelType } from "../../shared/api";
import { modelPresets, presetEndpoint, trimTrailingSlash, type ModelPreset, type PresetModelType } from "../../shared/utils/modelPresets";
import styles from "./CursorPresetChips.module.scss";

/**
 * 常用服务商预设：点击按当前协议类型自动填充对应端点与默认模型。
 * Gemini 原生协议没有第三方预设，此时保留整行、只禁用选项，避免切换模型类型时表单上下跳动。
 */
export function CursorPresetChips({ type, baseUrl, onPick }: { type: ModelType; baseUrl: string; onPick: (preset: ModelPreset) => void }) {
  const presetType: PresetModelType | null = type === "gemini" ? null : type;
  return <div className={styles.wrap}>
    <span className={styles.label}>{t("常用预设")}</span>
    <div className={styles.chips}>
      {modelPresets.map((preset) => {
        const active = presetType !== null && trimTrailingSlash(baseUrl) === trimTrailingSlash(presetEndpoint(preset, presetType).baseUrl);
        return <button
          type="button"
          key={preset.key}
          disabled={presetType === null}
          className={active ? `${styles.chip} ${styles.active}` : styles.chip}
          title={presetType === null ? t("Gemini 原生协议暂无第三方预设") : preset.keyHint}
          onClick={() => onPick(preset)}
        >
          <img className={styles.icon} src={preset.icon} alt="" />
          {preset.name}
        </button>;
      })}
    </div>
  </div>;
}

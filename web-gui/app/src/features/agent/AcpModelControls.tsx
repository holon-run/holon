import { useState } from "react";
import { useTranslation } from "react-i18next";
import type { AcpModelView } from "../../runtime/types";

export function AcpModelControls({ model, onSave }: {
  model?: AcpModelView;
  onSave?: (modelId: string | null) => Promise<void>;
}) {
  const { t } = useTranslation();
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string>();
  const choices = model?.choices ?? [];
  const requested = model?.requested_model;
  const source = model?.source ?? "harness";
  const selectValue = source === "agent" && choices.some((choice) => choice.id === requested)
    ? requested ?? ""
    : "";

  async function save(modelId: string | null) {
    if (!onSave || saving) return;
    setSaving(true);
    setError(undefined);
    try {
      await onSave(modelId);
    } catch (error) {
      setError(error instanceof Error ? error.message : String(error));
    } finally {
      setSaving(false);
    }
  }

  return (
    <details className="acp-model-disclosure">
      <summary>{t("modelUi.acpSettings")}</summary>
      <div className="acp-model-controls">
      {model && <span>{t(`modelUi.acpSource.${source}`, { model: requested })}</span>}
      {model?.attempt && <span title={model.failure ?? undefined}>{t(`modelUi.acpAttempt.${model.attempt}`)}</span>}
      {model?.failure && <span>{model.failure}</span>}
      {model?.current_model
        ? <span>{t("modelUi.acpEcho", { model: model.current_model })}</span>
        : model?.last_confirmed_model && <span>{t("modelUi.acpHistorical", { model: model.last_confirmed_model })}</span>}
      {choices.length > 0 ? (
        <select
          aria-label={t("modelUi.acpSelect")}
          disabled={!onSave || saving}
          value={selectValue}
          onChange={(event) => {
            const id = event.currentTarget.value;
            if (choices.some((choice) => choice.id === id)) void save(id);
          }}
        >
          <option value="" disabled>{t("modelUi.acpSelect")}</option>
          {choices.map((choice) => <option key={choice.id} value={choice.id}>{choice.name}</option>)}
        </select>
      ) : <span>{t("modelUi.acpNoChoices")}</span>}
      {source === "agent" && (
        <button type="button" disabled={!onSave || saving} onClick={() => void save(null)}>
          {t("modelUi.acpClear")}
        </button>
      )}
      {error && <span role="alert">{error}</span>}
      </div>
    </details>
  );
}

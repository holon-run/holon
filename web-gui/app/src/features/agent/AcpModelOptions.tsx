import { useTranslation } from "react-i18next";
import type { AcpModelView } from "../../runtime/types";

export function acpModelName(model: AcpModelView | undefined, id: string | null | undefined) {
  return id ? model?.choices.find((choice) => choice.id === id)?.name || id : undefined;
}

export function AcpModelOptions({ choices, override, selectedId, running, disabled, saveError, onSelect }: {
  choices: AcpModelView["choices"];
  override: boolean;
  selectedId?: string | null;
  running: boolean;
  disabled: boolean;
  saveError: boolean;
  onSelect: (id: string | null) => void;
}) {
  const { t } = useTranslation();
  return (
    <>
      <div className="model-menu-header"><strong>{t("agent.switchModel")}</strong></div>
      {running ? <p className="model-next-selection">{t("modelUi.acpNextRunHint")}</p> : null}
      {saveError ? <p className="model-picker-status" role="alert">{t("modelUi.acpSaveFailed")}</p> : null}
      {choices.length === 0 ? <p className="model-picker-status">{t("modelUi.acpNoChoices")}</p> : null}
      {override || choices.length > 0 ? (
        <div className="model-options acp-model-options">
          <button type="button" className={`model-option${override ? "" : " is-active"}`}
            aria-pressed={!override} disabled={disabled || !override} onClick={() => onSelect(null)}>
            <strong>{t("modelUi.acpDefault")}</strong>
          </button>
          {choices.map((choice) => {
            const selected = override && selectedId === choice.id;
            return (
              <button key={choice.id} type="button" className={`model-option${selected ? " is-active" : ""}`}
                aria-pressed={selected} disabled={disabled} onClick={() => onSelect(choice.id)}>
                <strong>{choice.name || choice.id}</strong>
              </button>
            );
          })}
        </div>
      ) : null}
    </>
  );
}

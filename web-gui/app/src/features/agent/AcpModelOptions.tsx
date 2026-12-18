import { useMemo, useState } from "react";
import { useTranslation } from "react-i18next";
import { Search } from "lucide-react";
import { Button } from "../../components/ui/Button";
import type { AcpModelView } from "../../runtime/types";

export function acpModelName(model: AcpModelView | undefined, id: string | null | undefined) {
  return id ? model?.choices.find((choice) => choice.id === id)?.name || id : undefined;
}

export function acpThinkingChoiceMatch(
  model: AcpModelView | undefined,
  value: string | null | undefined,
) {
  if (!value) return undefined;
  const choices = model?.thinking_choices ?? [];
  const lower = value.toLowerCase();
  return choices.find((choice) => choice.value === value)
    ?? (lower === "extra" ? choices.find((choice) => choice.value.toLowerCase() === "xhigh") : undefined)
    ?? (lower === "xhigh" ? choices.find((choice) => choice.value.toLowerCase() === "extra") : undefined)
    ?? choices.find((choice) => choice.value.toLowerCase() === lower);
}

export function acpThinkingName(model: AcpModelView | undefined, value: string | null | undefined) {
  if (!value) return undefined;
  return acpThinkingChoiceMatch(model, value)?.name || value;
}

export function AcpModelOptions({
  choices,
  choicesSource,
  override,
  selectedId,
  defaultModelLabel,
  running,
  disabled,
  saveError,
  canRefresh,
  refreshing,
  refreshError,
  onRefresh,
  onSelect,
}: {
  choices: AcpModelView["choices"];
  choicesSource?: AcpModelView["choices_source"];
  override: boolean;
  selectedId?: string | null;
  defaultModelLabel?: string;
  running: boolean;
  disabled: boolean;
  saveError: boolean;
  canRefresh?: boolean;
  refreshing?: boolean;
  refreshError?: string | null;
  onRefresh?: () => void;
  onSelect: (id: string | null) => void;
}) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");
  const normalizedQuery = query.trim().toLowerCase();
  const searching = normalizedQuery.length > 0;

  const filtered = useMemo(
    () => (searching
      ? choices.filter((choice) =>
        choice.name.toLowerCase().includes(normalizedQuery)
        || choice.id.toLowerCase().includes(normalizedQuery))
      : choices),
    [choices, normalizedQuery, searching],
  );

  const selectedChoice = useMemo(
    () => (override && selectedId ? choices.filter((choice) => choice.id === selectedId) : []),
    [choices, override, selectedId],
  );

  const otherChoices = useMemo(
    () => (selectedChoice.length > 0 ? choices.filter((choice) => choice.id !== selectedId) : choices),
    [choices, selectedChoice.length, selectedId],
  );

  const groups = searching
    ? [{ label: t("modelUi.results"), models: filtered }]
    : [
      { label: t("modelUi.selected"), models: selectedChoice },
      { label: t("modelUi.allModels"), models: otherChoices },
    ];

  const defaultSubtitle = override
    ? t("agent.clearOverride")
    : (defaultModelLabel ?? t("modelUi.acpDefaultHint"));

  const showRefresh = Boolean(canRefresh && onRefresh);

  return (
    <>
      <div className="model-menu-header">
        <div>
          <strong>{t("agent.switchModel")}</strong>
          <span>{t("modelUi.scopeHint")}</span>
        </div>
        {showRefresh ? (
          <Button type="button" size="sm" variant="ghost" disabled={Boolean(refreshing)} onClick={onRefresh}>
            {refreshing ? t("common.loading") : t("common.refresh")}
          </Button>
        ) : null}
      </div>
      {saveError ? <div className="model-picker-status" role="alert">{t("modelUi.acpSaveFailed")}</div> : null}
      {refreshError ? <div className="model-picker-status" role="alert">{refreshError}</div> : null}
      {running ? <p className="model-next-selection" role="status">{t("modelUi.acpNextRunHint")}</p> : null}
      {choicesSource === "cached" && choices.length > 0 ? (
        <p className="model-next-selection">{t("modelUi.acpCachedChoicesHint")}</p>
      ) : null}
      {override || choices.length > 0 ? (
        <button
          type="button"
          className={`model-option${override ? "" : " is-active"}`}
          aria-pressed={!override}
          disabled={disabled || !override}
          onClick={() => onSelect(null)}
        >
          <span>
            <strong>{t("modelUi.acpDefault")}</strong>
            <small>{defaultSubtitle}</small>
          </span>
        </button>
      ) : null}
      {choices.length === 0 ? (
        <p className="acp-model-empty" role="status">
          {t(showRefresh ? "modelUi.acpNoChoicesRefreshable" : "modelUi.acpNoChoices")}
        </p>
      ) : (
        <div
          className="model-browser"
          onKeyDown={(event) => {
            if (event.key === "Enter" && event.target instanceof HTMLInputElement) {
              event.preventDefault();
            }
            if (event.key !== "ArrowDown" && event.key !== "ArrowUp") return;
            const buttons = [
              ...event.currentTarget.querySelectorAll<HTMLButtonElement>("button[data-model-choice]:not(:disabled)"),
            ];
            if (!buttons.length) return;
            const index = buttons.indexOf(event.target as HTMLButtonElement);
            if (index < 0 && !(event.target instanceof HTMLInputElement)) return;
            event.preventDefault();
            const next = index < 0
              ? (event.key === "ArrowDown" ? 0 : buttons.length - 1)
              : (index + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
            buttons[next].focus();
          }}
        >
          <div className="model-browser-search">
            <div className="model-browser-search-field">
              <Search size={14} aria-hidden="true" className="model-browser-search-icon" />
              <input
                autoFocus
                aria-label={t("modelUi.searchModels")}
                placeholder={t("modelUi.searchModels")}
                value={query}
                onChange={(event) => setQuery(event.target.value)}
              />
            </div>
          </div>
          <div className="model-browser-results" aria-label={t("modelUi.models")}>
            {groups.map(({ label, models }) => (models.length > 0 ? (
              <section key={label} aria-label={label}>
                <h3>{label}</h3>
                {models.map((choice) => {
                  const selected = override && selectedId === choice.id;
                  const displayName = choice.name || choice.id;
                  const showId = Boolean(choice.name && choice.name !== choice.id);
                  return (
                    <div
                      key={choice.id}
                      className={`model-browser-row model-browser-row--single${selected ? " is-selected" : ""}`}
                    >
                      <button
                        type="button"
                        className="model-browser-choice"
                        data-model-choice
                        aria-pressed={selected}
                        disabled={disabled}
                        title={choice.id}
                        onClick={() => onSelect(choice.id)}
                      >
                        <strong>{displayName}</strong>
                        {showId ? <span>{choice.id}</span> : null}
                      </button>
                    </div>
                  );
                })}
              </section>
            ) : null))}
            {filtered.length === 0 ? (
              <p className="settings-hint" role="status">{t("modelUi.acpNoMatch")}</p>
            ) : null}
          </div>
        </div>
      )}
    </>
  );
}

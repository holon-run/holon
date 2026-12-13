import { useMemo, useState } from "react";
import { Plug, Search, Wrench, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import { emptyConnectorDraft, type ConnectorFormDraft, type CredentialFormDraft } from "./connector-form-helpers";
import {
  CONNECTOR_PRESETS,
  filterConnectorPresets,
  type ConnectorPreset,
} from "./connector-presets";

interface ConnectorPresetPickerModalProps {
  open: boolean;
  existingConnectorIds: readonly string[];
  onSelect: (draft: ConnectorFormDraft, credentialDraft?: CredentialFormDraft, preset?: ConnectorPreset) => void;
  onClose: () => void;
}

export function ConnectorPresetPickerModal({
  open,
  existingConnectorIds,
  onSelect,
  onClose,
}: ConnectorPresetPickerModalProps) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");

  const filtered = useMemo(
    () => filterConnectorPresets(CONNECTOR_PRESETS, query, (key) => t(key)),
    [query, t],
  );

  const officialPresets = useMemo(
    () => filtered.filter((preset) => preset.category === "official_plugins"),
    [filtered],
  );
  const genericPresets = useMemo(
    () => filtered.filter((preset) => preset.category === "generic"),
    [filtered],
  );

  if (!open) return null;

  function choosePreset(preset: ConnectorPreset) {
    const { draft, credentialDraft } = preset.buildDraft(existingConnectorIds);
    setQuery("");
    onSelect(draft, credentialDraft, preset);
  }

  function chooseCustom() {
    setQuery("");
    onSelect(emptyConnectorDraft("stdio"), undefined, undefined);
  }

  return (
    <div
      className="modal-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("settings.connectors.presets.pickerTitle")}
      onClick={(event) => {
        if (event.target === event.currentTarget) {
          setQuery("");
          onClose();
        }
      }}
    >
      <div className="modal-card connector-modal-card connector-modal-card--wide">
        <div className="modal-head">
          <div>
            <strong>{t("settings.connectors.presets.pickerTitle")}</strong>
            <p className="settings-muted">{t("settings.connectors.presets.pickerSubtitle")}</p>
          </div>
          <button
            type="button"
            className="modal-close"
            aria-label={t("common.close")}
            onClick={() => {
              setQuery("");
              onClose();
            }}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        <div className="modal-body">
          <div className="connector-preset-search">
            <Search size={14} aria-hidden="true" />
            <input
              type="search"
              value={query}
              onChange={(event) => setQuery(event.target.value)}
              placeholder={t("settings.connectors.presets.searchPlaceholder")}
              aria-label={t("settings.connectors.presets.searchPlaceholder")}
            />
          </div>

          {officialPresets.length > 0 ? (
            <div className="connector-section-group">
              <div className="connector-preset-group-head">
                <h4>{t("settings.connectors.presets.officialGroupTitle")}</h4>
                <p className="settings-muted">{t("settings.connectors.presets.officialGroupDesc")}</p>
              </div>
              <div className="connector-preset-grid">
                {officialPresets.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    className="connector-preset-card"
                    onClick={() => choosePreset(preset)}
                  >
                    <div className="connector-preset-card-head">
                      <span className="connector-preset-card-title">
                        <Plug size={14} aria-hidden="true" />
                        <strong>{t(preset.titleKey)}</strong>
                      </span>
                      <Badge tone="accent">{t(`settings.connectors.transport.${preset.transport}`)}</Badge>
                    </div>
                    {preset.packageName ? (
                      <code className="connector-preset-package">{preset.packageName}</code>
                    ) : null}
                    <p className="settings-muted">{t(preset.summaryKey)}</p>
                  </button>
                ))}
              </div>
            </div>
          ) : null}

          {genericPresets.length > 0 ? (
            <div className="connector-section-group">
              <div className="connector-preset-group-head">
                <h4>{t("settings.connectors.presets.genericGroupTitle")}</h4>
                <p className="settings-muted">{t("settings.connectors.presets.genericGroupDesc")}</p>
              </div>
              <div className="connector-preset-grid">
                {genericPresets.map((preset) => (
                  <button
                    key={preset.id}
                    type="button"
                    className="connector-preset-card"
                    onClick={() => choosePreset(preset)}
                  >
                    <div className="connector-preset-card-head">
                      <span className="connector-preset-card-title">
                        <Wrench size={14} aria-hidden="true" />
                        <strong>{t(preset.titleKey)}</strong>
                      </span>
                      <Badge tone="neutral">{t(`settings.connectors.transport.${preset.transport}`)}</Badge>
                    </div>
                    <p className="settings-muted">{t(preset.summaryKey)}</p>
                  </button>
                ))}
              </div>
            </div>
          ) : null}

          {officialPresets.length === 0 && genericPresets.length === 0 ? (
            <p className="settings-muted">{t("settings.connectors.presets.noMatches")}</p>
          ) : null}
        </div>

        <div className="connector-modal-footer">
          <Button type="button" variant="secondary" onClick={chooseCustom}>
            {t("settings.connectors.presets.customAction")}
          </Button>
          <Button
            type="button"
            variant="ghost"
            onClick={() => {
              setQuery("");
              onClose();
            }}
          >
            {t("common.cancel")}
          </Button>
        </div>
      </div>
    </div>
  );
}

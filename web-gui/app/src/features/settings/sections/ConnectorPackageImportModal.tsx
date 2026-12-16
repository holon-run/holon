import { useState, type ChangeEvent, type FormEvent } from "react";
import { Upload, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import type {
  ConnectorPackageImportEntrance,
  ConnectorPackageImportInput,
  ConnectorPackageImportResult,
} from "../../../runtime/types";
import { buildCustomImportRequest } from "./connector-package-helpers";

const IMPORT_DOCUMENT_MAX_BYTES = 32 * 1024 * 1024;

interface ConnectorPackageImportModalProps {
  onImport: (input: ConnectorPackageImportInput) => Promise<ConnectorPackageImportResult>;
  onClose: () => void;
}

/**
 * Import one custom OpenAPI package version. The three entrances (paste,
 * browser file, anonymous HTTPS URL) share the host's stage-1 validator: the
 * GUI only collects the document text, it never parses, trusts, or upgrades
 * anything locally. Importing grants no tool permissions and never takes
 * over existing instances.
 */
export function ConnectorPackageImportModal({
  onImport,
  onClose,
}: ConnectorPackageImportModalProps) {
  const { t } = useTranslation();

  const [entrance, setEntrance] = useState<ConnectorPackageImportEntrance>("paste");
  const [id, setId] = useState("");
  const [version, setVersion] = useState("");
  const [baseUrl, setBaseUrl] = useState("");
  const [authType, setAuthType] = useState<"none" | "bearer">("none");
  const [name, setName] = useState("");
  const [summary, setSummary] = useState("");
  const [document, setDocument] = useState("");
  const [fileName, setFileName] = useState<string | null>(null);
  const [url, setUrl] = useState("");
  const [importing, setImporting] = useState(false);
  const [formError, setFormError] = useState<string | undefined>();
  const [resultMessage, setResultMessage] = useState<string | undefined>();

  function selectEntrance(next: ConnectorPackageImportEntrance) {
    setEntrance(next);
    setFormError(undefined);
  }

  async function handleFileChange(event: ChangeEvent<HTMLInputElement>) {
    const file = event.target.files?.[0] ?? null;
    setFormError(undefined);
    setFileName(file?.name ?? null);
    if (!file) {
      setDocument("");
      return;
    }
    if (file.size > IMPORT_DOCUMENT_MAX_BYTES) {
      setDocument("");
      setFormError(t("settings.connectors.import.documentTooLarge"));
      return;
    }
    try {
      setDocument(await file.text());
    } catch (error) {
      setDocument("");
      setFormError(error instanceof Error ? error.message : String(error));
    }
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    setFormError(undefined);
    setResultMessage(undefined);
    const built = buildCustomImportRequest({
      id,
      version,
      baseUrl,
      authType,
      entrance,
      document,
      url,
      name,
      summary,
    });
    if ("error" in built) {
      setFormError(t(`settings.connectors.import.${built.error}`));
      return;
    }
    setImporting(true);
    try {
      const result = await onImport(built);
      setResultMessage(
        t("settings.connectors.import.result", {
          id: result.id,
          version: result.version,
          outcome: result.outcome,
        }),
      );
    } catch (error) {
      // Host rejections (external references, document shape, conflicts)
      // surface verbatim so the operator can fix the document.
      setFormError(error instanceof Error ? error.message : String(error));
    } finally {
      setImporting(false);
    }
  }

  const busy = importing;

  return (
    <div
      className="modal-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("settings.connectors.import.title")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !busy) onClose();
      }}
    >
      <div className="modal-card connector-modal-card">
        <div className="modal-head">
          <div>
            <strong>{t("settings.connectors.import.title")}</strong>
            <p className="settings-muted">{t("settings.connectors.import.subtitle")}</p>
          </div>
          <button
            type="button"
            className="modal-close"
            aria-label={t("common.close")}
            disabled={busy}
            onClick={onClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        <form className="connector-modal-form" onSubmit={(event) => void handleSubmit(event)}>
          <div className="modal-body">
            {formError ? <div className="settings-error-banner">{formError}</div> : null}
            {resultMessage ? <div className="settings-callout">{resultMessage}</div> : null}

            <p className="settings-muted">{t("settings.connectors.import.separationHint")}</p>

            <div className="settings-inline-actions">
              {(["paste", "file", "url"] as const).map((option) => (
                <Button
                  key={option}
                  type="button"
                  variant={entrance === option ? "accent" : "secondary"}
                  disabled={busy}
                  onClick={() => selectEntrance(option)}
                >
                  {t(`settings.connectors.import.entrance_${option}`)}
                </Button>
              ))}
            </div>
            <p className="settings-muted">
              {t(`settings.connectors.import.entranceHint_${entrance}`)}
            </p>

            <div className="connector-section-group">
              <div className="connector-form-grid">
                <label>
                  <span>{t("settings.connectors.import.idLabel")}</span>
                  <input
                    type="text"
                    value={id}
                    disabled={busy}
                    placeholder="billing"
                    onChange={(event) => setId(event.target.value)}
                  />
                </label>
                <label>
                  <span>{t("settings.connectors.import.versionLabel")}</span>
                  <input
                    type="text"
                    value={version}
                    disabled={busy}
                    placeholder="1.0.0"
                    onChange={(event) => setVersion(event.target.value)}
                  />
                </label>
              </div>
              <div className="connector-form-grid">
                <label>
                  <span>{t("settings.connectors.import.baseUrlLabel")}</span>
                  <input
                    type="text"
                    value={baseUrl}
                    disabled={busy}
                    placeholder="https://billing.example"
                    onChange={(event) => setBaseUrl(event.target.value)}
                  />
                </label>
                <label>
                  <span>{t("settings.connectors.import.authLabel")}</span>
                  <select
                    value={authType}
                    disabled={busy}
                    onChange={(event) =>
                      setAuthType(event.target.value === "bearer" ? "bearer" : "none")
                    }
                  >
                    <option value="none">
                      {t("settings.connectors.auth.none", { defaultValue: "none" })}
                    </option>
                    <option value="bearer">
                      {t("settings.connectors.auth.bearer", { defaultValue: "bearer" })}
                    </option>
                  </select>
                </label>
              </div>
              <div className="connector-form-grid">
                <label>
                  <span>{t("settings.connectors.import.nameLabel")}</span>
                  <input
                    type="text"
                    value={name}
                    disabled={busy}
                    onChange={(event) => setName(event.target.value)}
                  />
                </label>
                <label>
                  <span>{t("settings.connectors.import.summaryLabel")}</span>
                  <input
                    type="text"
                    value={summary}
                    disabled={busy}
                    onChange={(event) => setSummary(event.target.value)}
                  />
                </label>
              </div>
              <p className="settings-muted">{t("settings.connectors.import.metadataHint")}</p>
            </div>

            <div className="connector-section-group">
              {entrance === "paste" ? (
                <label>
                  <span>{t("settings.connectors.import.documentLabel")}</span>
                  <textarea
                    rows={10}
                    value={document}
                    disabled={busy}
                    placeholder={t("settings.connectors.import.documentPlaceholder")}
                    onChange={(event) => setDocument(event.target.value)}
                  />
                </label>
              ) : null}
              {entrance === "file" ? (
                <label>
                  <span>{t("settings.connectors.import.fileLabel")}</span>
                  <input
                    type="file"
                    accept=".json,.yaml,.yml,application/json,text/yaml,text/plain"
                    disabled={busy}
                    onChange={(event) => void handleFileChange(event)}
                  />
                  {fileName ? (
                    <p className="settings-muted">
                      <Badge tone="neutral">{fileName}</Badge>
                    </p>
                  ) : null}
                </label>
              ) : null}
              {entrance === "url" ? (
                <label>
                  <span>{t("settings.connectors.import.urlLabel")}</span>
                  <input
                    type="text"
                    value={url}
                    disabled={busy}
                    placeholder="https://example.com/billing-openapi.json"
                    onChange={(event) => setUrl(event.target.value)}
                  />
                </label>
              ) : null}
            </div>
          </div>

          <div className="connector-modal-footer">
            <Button type="button" variant="secondary" disabled={busy} onClick={onClose}>
              {t("common.close")}
            </Button>
            <Button type="submit" variant="accent" disabled={busy}>
              <Upload size={14} aria-hidden="true" />
              {importing
                ? t("settings.connectors.import.importing")
                : t("settings.connectors.import.submitAction")}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}

import { useTranslation } from "react-i18next";
import type { AgentDriverOverride } from "../runtime/agent-creation";
import type { RuntimeConfigSurface } from "../runtime/types";

interface Props {
  driver?: AgentDriverOverride;
  disabled: boolean;
  surface?: RuntimeConfigSurface;
  loading: boolean;
  onChange: (driver?: AgentDriverOverride) => void;
}

export function CreateAgentDriverFields({ driver, disabled, surface, loading, onChange }: Props) {
  const { t } = useTranslation();
  const profiles = surface?.availableAcpHarnessProfiles ?? [];
  const defaultProfile = surface?.defaultAcpHarnessProfile;
  const defaultLabel = defaultProfile
    ? t("app.runtimeDefaultProfile", { profile: defaultProfile })
    : undefined;

  return (
    <>
      <label>
        <span>{t("app.executionDriver")}</span>
        <select
          value={driver?.kind ?? "auto"}
          disabled={disabled}
          onChange={(event) => {
            const kind = event.target.value;
            onChange(kind === "acp" || kind === "native" ? { kind } : undefined);
          }}
        >
          <option value="auto">{t("app.automaticDriver")}</option>
          <option value="native">Native</option>
          <option value="acp">ACP</option>
        </select>
      </label>
      {driver?.kind === "acp" && (
        <>
          <label>
            <span>{t("app.harnessProfile")}</span>
            {profiles.length || loading ? (
              <select
                value={driver.harnessProfile ?? ""}
                disabled={disabled || loading}
                onChange={(event) => onChange({ kind: "acp", harnessProfile: event.target.value })}
              >
                <option value="">{loading ? t("common.loading") : defaultLabel ?? t("app.selectHarnessProfile")}</option>
                {profiles.map((name) => <option key={name} value={name}>{name}</option>)}
              </select>
            ) : (
              <input
                placeholder={defaultLabel ?? t("app.enterHarnessProfile")}
                value={driver.harnessProfile ?? ""}
                disabled={disabled}
                onChange={(event) => onChange({ kind: "acp", harnessProfile: event.target.value })}
              />
            )}
          </label>
          <label>
            <span>{t("app.acpModelOptional")}</span>
            <input
              value={driver.model ?? ""}
              placeholder={t("app.harnessDefaultModel")}
              disabled={disabled}
              onChange={(event) => onChange({ ...driver, model: event.target.value })}
            />
          </label>
        </>
      )}
    </>
  );
}

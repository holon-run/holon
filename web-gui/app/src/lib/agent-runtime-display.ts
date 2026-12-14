import type { TFunction } from "i18next";

import { acpModelName } from "../features/agent/AcpModelOptions";
import type { AgentSummary } from "../runtime/types";
import { compactModelRouteDisplay } from "./model-route-ref";

export type AgentRuntimeDisplayInput = Pick<
  AgentSummary,
  "model" | "executionDriver" | "acpModel"
>;

export function formatAgentDriverDisplay(
  agent: Pick<AgentSummary, "executionDriver">,
  t: TFunction,
): string {
  const kind = agent.executionDriver?.kind;
  if (kind === "native") {
    return t("agent.driverNative");
  }
  if (kind === "acp") {
    const profile = agent.executionDriver?.harnessProfile?.trim();
    return profile
      ? t("agent.driverAcpWithProfile", { profile })
      : t("agent.driverAcp");
  }
  return t("agent.driverUnknown");
}

export function formatAgentModelDisplay(
  agent: AgentRuntimeDisplayInput,
  t: TFunction,
): string {
  const kind = agent.executionDriver?.kind;
  if (kind !== "acp") {
    const model = agent.model?.trim();
    return model ? compactModelRouteDisplay(model) : t("agent.modelUnknown");
  }

  const acp = agent.acpModel;
  const currentId = acp?.current_model ?? undefined;
  const lastConfirmedId = acp?.last_confirmed_model ?? undefined;
  const requestedId = acp?.requested_model ?? undefined;
  const primaryId = currentId ?? lastConfirmedId;

  if (primaryId) {
    const primaryLabel = acpModelName(acp, primaryId) ?? primaryId;
    if (requestedId && requestedId !== primaryId) {
      const requestedLabel = acpModelName(acp, requestedId) ?? requestedId;
      if (acp?.attempt === "failed") {
        return t("modelUi.acpModelWithFailedSwitch", {
          current: primaryLabel,
          requested: requestedLabel,
        });
      }
      return t("modelUi.acpModelWithPendingSwitch", {
        current: primaryLabel,
        requested: requestedLabel,
      });
    }
    return primaryLabel;
  }

  if (requestedId) {
    const requestedLabel = acpModelName(acp, requestedId) ?? requestedId;
    if (acp?.attempt === "failed") {
      return t("modelUi.acpModelFailed", { model: requestedLabel });
    }
    if (acp?.attempt === "pending") {
      return t("modelUi.acpModelPending", { model: requestedLabel });
    }
    return requestedLabel;
  }

  return t("modelUi.acpHarnessDefault");
}

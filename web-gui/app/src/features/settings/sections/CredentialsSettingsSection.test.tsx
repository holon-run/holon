// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, describe, expect, it, vi } from "vitest";

import "../../../i18n";
import type { ConnectorSummary, CredentialStoreState } from "../../../runtime/types";
import { CredentialsSettingsSection } from "./CredentialsSettingsSection";

const credentialStore: CredentialStoreState = {
  profiles: [
    {
      profile: "github-pat",
      kind: "bearer",
      configured: true,
      hasMaterial: true,
    },
    {
      profile: "feishu-app",
      kind: "fields",
      configured: true,
      fieldKeys: ["app_id", "app_secret"],
    },
  ],
};

const connectors: ConnectorSummary[] = [
  {
    connectorId: "github-mcp",
    transport: "stdio",
    enabled: true,
    description: null,
    credentialProfile: "github-pat",
    envKeys: [],
    minPollIntervalMs: null,
    connectTimeoutMs: null,
    requestTimeoutMs: null,
    closeTimeoutMs: null,
    idleTtlSecs: null,
    hasCachedCatalog: false,
    cachedToolCount: 0,
    cachedEventCount: 0,
    bindingCount: 0,
  },
];

afterEach(() => {
  vi.unstubAllGlobals();
});

describe("CredentialsSettingsSection", () => {
  it("renders non-secret metadata and warns before deleting a referenced credential", async () => {
    vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
    const onDelete = vi.fn(async () => undefined);

    const container = document.createElement("div");
    document.body.appendChild(container);
    const root = createRoot(container);

    try {
      await act(async () => {
        root.render(
          <CredentialsSettingsSection
            credentialStore={credentialStore}
            credentialStoreLoading={false}
            connectors={connectors}
            onRefreshCredentialStore={async () => undefined}
            onSetCredential={async () => undefined}
            onDeleteCredential={onDelete}
          />,
        );
      });

      expect(container.textContent).toContain("github-pat");
      expect(container.textContent).toContain("Used by connectors: github-mcp");
      expect(container.textContent).toContain("Fields: app_id, app_secret");

      // Profiles are sorted alphabetically: feishu-app is index 0, github-pat is index 1
      const deleteButtons = Array.from(container.querySelectorAll("button")).filter((btn) =>
        btn.textContent?.includes("Delete"),
      );
      expect(deleteButtons.length).toBeGreaterThanOrEqual(2);

      await act(async () => {
        deleteButtons[1].click();
      });

      expect(container.textContent).toContain("still referenced by connector(s): github-mcp");

      // Confirm deletion inside modal
      const confirmButtons = Array.from(container.querySelectorAll<HTMLButtonElement>(".modal-actions button")).filter((btn) =>
        btn.textContent?.includes("Delete"),
      );
      expect(confirmButtons.length).toBe(1);
      await act(async () => {
        confirmButtons[0].click();
      });
      expect(onDelete).toHaveBeenCalledWith("github-pat");
    } finally {
      await act(async () => root.unmount());
      container.remove();
    }
  });
});

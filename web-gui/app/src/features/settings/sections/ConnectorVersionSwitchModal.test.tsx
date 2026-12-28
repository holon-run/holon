// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, onTestFinished, vi } from "vitest";

import "../../../i18n";
import type { CredentialStoreState, RuntimeConnection } from "../../../runtime/types";
import { ConnectorVersionSwitchModal } from "./ConnectorVersionSwitchModal";

const connection: RuntimeConnection = {
  mode: "remote",
  source: "http",
  summary: "remote",
  baseUrl: "https://runtime.example",
};

const control = "https://runtime.example/api/control";

function billingEntry() {
  return {
    origin: "https://holon.run",
    connectors: [
      {
        id: "billing",
        name: "Billing API",
        summary: "Invoices and payments",
        latest_version: "2.0.0",
        versions: [
          {
            version: "1.0.0",
            protocol: "openapi3",
            base_url: "https://billing.example",
            auth_type: "bearer",
            capabilities: ["http", "openapi3"],
            operations: [{ method: "GET", path: "/invoices", operation_id: "listInvoices" }],
          },
          {
            version: "2.0.0",
            protocol: "openapi3",
            base_url: "https://billing-v2.example",
            auth_type: "bearer",
            capabilities: ["http", "openapi3"],
            operations: [
              { method: "GET", path: "/invoices", operation_id: "listInvoices" },
              { method: "POST", path: "/invoices", operation_id: "createInvoice" },
            ],
          },
        ],
      },
    ],
  };
}

function catalogWith(versions: { version: string; baseUrl: string; authType: string }[]) {
  return {
    origin: "https://holon.run",
    connectors: [
      {
        id: "billing",
        name: "Billing API",
        summary: "Invoices and payments",
        latest_version: versions[versions.length - 1]?.version ?? "1.0.0",
        versions: versions.map((entry) => ({
          version: entry.version,
          protocol: "openapi3",
          base_url: entry.baseUrl,
          auth_type: entry.authType,
          capabilities: ["http", "openapi3"],
          operations: [{ method: "GET", path: "/invoices", operation_id: "listInvoices" }],
        })),
      },
    ],
  };
}

function packageDto(version: string, baseUrl: string, authType = "bearer") {
  return {
    source: "official",
    id: "billing",
    version,
    name: "Billing API",
    summary: "Invoices and payments",
    protocol: "openapi3",
    base_url: baseUrl,
    auth_type: authType,
    capabilities: ["http", "openapi3"],
    files: 3,
    installed_at: "2026-12-15T10:00:00Z",
    lock_error: null,
  };
}

function connectorDetail(overrides: {
  version?: string;
  credentialProfile?: string | null;
  bindings?: unknown[];
} = {}) {
  const version = overrides.version ?? "1.0.0";
  const credentialProfile =
    overrides.credentialProfile === undefined ? "billing-bearer" : overrides.credentialProfile;
  return {
    instance: {
      connector_id: "billing",
      enabled: true,
      transport: "package",
      credential_profile: credentialProfile,
      binding_count: 1,
    },
    definition: {
      transport: "package",
      source: "official",
      id: "billing",
      version,
      enabled: true,
      ...(credentialProfile ? { credential_profile: credentialProfile } : {}),
    },
    bindings: overrides.bindings ?? [{ agent_id: "*", tools: ["*"], events: [] }],
    catalog: null,
  };
}

function switchDiffBody(overrides: Record<string, unknown> = {}) {
  return {
    connector_id: "billing",
    from_version: "1.0.0",
    to_version: "2.0.0",
    target_change: { from: "https://billing.example", to: "https://billing-v2.example" },
    auth_change: null,
    operations_added: [{ method: "POST", path: "/invoices", parameters: null, request_body: {} }],
    operations_removed: [],
    operations_changed: [],
    newly_covered_operations: ["createInvoice"],
    grants_becoming_inert: [],
    bindings: [{ agent_id: "*", tools: ["*"], wildcard: true }],
    ...overrides,
  };
}

interface RecordedRequest {
  method: string;
  url: string;
  body: Record<string, unknown> | undefined;
}

interface HarnessOptions {
  connector?: () => unknown;
  packages?: unknown[];
  catalog?: () => unknown;
  credentialStore?: CredentialStoreState;
  onSwitch?: (
    endpoint: "upgrade" | "rollback",
    body: Record<string, unknown>,
  ) => { status?: number; body: unknown };
}

async function mountModal(options: HarnessOptions = {}) {
  const requests: RecordedRequest[] = [];
  const fetchMock = vi.fn<typeof fetch>(async (input, init) => {
    const url = String(input);
    const method = init?.method ?? "GET";
    const body = init?.body ? (JSON.parse(String(init.body)) as Record<string, unknown>) : undefined;
    requests.push({ method, url, body });
    if (url === `${control}/connectors/billing` && method === "GET") {
      return Response.json((options.connector ?? connectorDetail)());
    }
    if (url === `${control}/connector-packages` && method === "GET") {
      return Response.json({
        packages:
          options.packages ?? [
            packageDto("1.0.0", "https://billing.example"),
            packageDto("2.0.0", "https://billing-v2.example"),
          ],
      });
    }
    if (url === `${control}/connector-packages/catalog?id=billing` && method === "GET") {
      return Response.json((options.catalog ?? billingEntry)());
    }
    if (url === `${control}/connectors/billing/upgrade` && method === "POST") {
      const result = options.onSwitch?.("upgrade", body!);
      return Response.json(result?.body, { status: result?.status ?? 200 });
    }
    if (url === `${control}/connectors/billing/rollback` && method === "POST") {
      const result = options.onSwitch?.("rollback", body!);
      return Response.json(result?.body, { status: result?.status ?? 200 });
    }
    return Response.json({ error: `unexpected fixture request: ${method} ${url}` }, { status: 404 });
  });
  vi.stubGlobal("fetch", fetchMock);
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);

  const onCommitted = vi.fn(async (): Promise<void> => {});
  const onClose = vi.fn();
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  onTestFinished(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  await act(async () => {
    root.render(
      <ConnectorVersionSwitchModal
        connectorId="billing"
        connection={connection}
        credentialStore={
          options.credentialStore ?? {
            profiles: [
              { profile: "billing-bearer", kind: "bearer_token", configured: true, hasMaterial: true },
              { profile: "billing-bearer-v2", kind: "bearer_token", configured: true, hasMaterial: true },
            ],
          }
        }
        onCommitted={onCommitted}
        onClose={onClose}
      />,
    );
  });
  await flush();

  async function flush() {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  async function click(text: string, scope: ParentNode = container) {
    const buttons = Array.from(scope.querySelectorAll("button")).filter(
      (button) => button.textContent?.trim() === text,
    );
    expect(buttons, text).toHaveLength(1);
    await act(async () => {
      buttons[0].click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  function button(text: string, scope: ParentNode = container): HTMLButtonElement {
    const buttons = Array.from(scope.querySelectorAll("button")).filter(
      (item) => item.textContent?.trim() === text,
    );
    expect(buttons, text).toHaveLength(1);
    return buttons[0];
  }

  async function toggleByLabel(text: string) {
    const label = Array.from(container.querySelectorAll("label")).find((item) =>
      item.textContent?.includes(text),
    );
    expect(label, text).toBeTruthy();
    const checkbox = label!.querySelector<HTMLInputElement>('input[type="checkbox"]')!;
    expect(checkbox, text).toBeTruthy();
    await act(async () => {
      checkbox.click();
    });
  }

  async function selectOption(value: string) {
    const option = Array.from(container.querySelectorAll("option")).find(
      (item) => item.value === value,
    );
    expect(option, value).toBeTruthy();
    const selectElement = option!.closest("select")!;
    await act(async () => {
      selectElement.value = value;
      selectElement.dispatchEvent(new Event("change", { bubbles: true }));
    });
  }

  function switchRequests(endpoint?: "upgrade" | "rollback") {
    return requests.filter(
      (request) =>
        request.method === "POST" &&
        (endpoint
          ? request.url === `${control}/connectors/billing/${endpoint}`
          : request.url.endsWith("/upgrade") || request.url.endsWith("/rollback")),
    );
  }

  return {
    container,
    requests,
    onCommitted,
    onClose,
    click,
    button,
    toggleByLabel,
    selectOption,
    switchRequests,
    flush,
  };
}

beforeEach(() => {
  onTestFinished(() => {
    vi.unstubAllGlobals();
  });
});

afterEach(() => {
  document.body.innerHTML = "";
});

describe("ConnectorVersionSwitchModal", () => {
  it("previews the upgrade diff, requires target and per-operation confirmation, then commits the exact request", async () => {
    const modal = await mountModal({
      onSwitch: (_endpoint, body) => {
        if (!body.confirm) {
          return {
            body: {
              committed: false,
              ...switchDiffBody(),
              confirmations_required: {
                target: true,
                auth: false,
                credential: false,
                allow_operations: ["createInvoice"],
              },
            },
          };
        }
        return {
          body: {
            committed: true,
            ...switchDiffBody(),
            confirmations_required: null,
          },
        };
      },
    });

    expect(modal.container.textContent).toContain("Current v1.0.0");
    expect(modal.container.textContent).toContain("v2.0.0 · bearer · https://billing-v2.example");
    await modal.click("Preview changes");

    const plan = modal.switchRequests("upgrade")[0];
    expect(plan.body).toEqual({
      to: "2.0.0",
      latest: false,
      confirm: false,
      confirm_target: null,
      confirm_auth: null,
      credential: null,
      allow_operations: [],
      config: null,
      confirm_command: null,
      confirm_args: null,
      confirm_permissions: [],
      confirm_credentials: false,
      confirm_bindings: [],
    });
    expect(modal.container.textContent).toContain("Change preview");
    expect(modal.container.textContent).toContain("1.0.0 → 2.0.0");
    expect(modal.container.textContent).toContain(
      "Target address: https://billing.example → https://billing-v2.example",
    );
    expect(modal.container.textContent).toContain("POST /invoices");
    expect(modal.container.textContent).toContain("* (wildcard)");

    const confirmButton = modal.button("Confirm and switch");
    expect(confirmButton.disabled).toBe(true);

    await modal.toggleByLabel("Allow newly covered operation createInvoice");
    expect(confirmButton.disabled).toBe(true);

    await modal.toggleByLabel(
      "I confirm the target address changes to https://billing-v2.example",
    );
    expect(confirmButton.disabled).toBe(false);

    await modal.click("Confirm and switch");
    const commit = modal.switchRequests("upgrade")[1];
    expect(commit.body).toEqual({
      to: "2.0.0",
      latest: false,
      confirm: true,
      confirm_target: "https://billing-v2.example",
      confirm_auth: null,
      credential: null,
      allow_operations: ["createInvoice"],
      config: null,
      confirm_command: null,
      confirm_args: null,
      confirm_permissions: [],
      confirm_credentials: false,
      confirm_bindings: [],
    });
    expect(modal.container.textContent).toContain("Switched billing from 1.0.0 to 2.0.0.");
    expect(modal.onCommitted).toHaveBeenCalledTimes(1);
    expect(modal.onClose).not.toHaveBeenCalled();
  });

  it("requires auth, credential selection, and every newly covered operation before commit", async () => {
    const modal = await mountModal({
      connector: () => connectorDetail({ credentialProfile: null }),
      onSwitch: (_endpoint, body) => {
        if (!body.confirm) {
          return {
            body: {
              committed: false,
              ...switchDiffBody({
                auth_change: { from: "none", to: "bearer" },
                operations_added: [
                  { method: "POST", path: "/invoices", parameters: null, request_body: {} },
                  { method: "DELETE", path: "/invoices/{id}", parameters: null, request_body: null },
                ],
                newly_covered_operations: ["createInvoice", "deleteInvoice"],
              }),
              confirmations_required: {
                target: true,
                auth: true,
                credential: true,
                allow_operations: ["createInvoice", "deleteInvoice"],
              },
            },
          };
        }
        return {
          body: {
            committed: true,
            ...switchDiffBody({ auth_change: { from: "none", to: "bearer" } }),
            confirmations_required: null,
          },
        };
      },
    });

    await modal.click("Preview changes");
    expect(modal.container.textContent).toContain("Auth type: none → bearer");
    expect(modal.container.textContent).toContain("Credential profile for the new target");

    const confirmButton = modal.button("Confirm and switch");
    expect(confirmButton.disabled).toBe(true);

    await modal.toggleByLabel(
      "I confirm the target address changes to https://billing-v2.example",
    );
    await modal.toggleByLabel("I confirm the auth type changes to bearer");
    await modal.toggleByLabel("Allow newly covered operation createInvoice");
    await modal.selectOption("billing-bearer-v2");
    expect(confirmButton.disabled).toBe(true);

    await modal.toggleByLabel("Allow newly covered operation deleteInvoice");
    expect(confirmButton.disabled).toBe(false);

    await modal.click("Confirm and switch");
    const commit = modal.switchRequests("upgrade")[1];
    expect(commit.body).toEqual({
      to: "2.0.0",
      latest: false,
      confirm: true,
      confirm_target: "https://billing-v2.example",
      confirm_auth: "bearer",
      credential: "billing-bearer-v2",
      allow_operations: ["createInvoice", "deleteInvoice"],
      config: null,
      confirm_command: null,
      confirm_args: null,
      confirm_permissions: [],
      confirm_credentials: false,
      confirm_bindings: [],
    });
    expect(modal.container.textContent).toContain("Switched billing from 1.0.0 to 2.0.0.");
  });

  it("invalidates a reviewed plan when the instance changed after preview and requires a fresh review", async () => {
    let current = connectorDetail();
    const modal = await mountModal({
      connector: () => current,
      onSwitch: (_endpoint, body) =>
        body.confirm
          ? {
              body: {
                committed: true,
                ...switchDiffBody({ newly_covered_operations: [] }),
                confirmations_required: null,
              },
            }
          : {
              body: {
                committed: false,
                ...switchDiffBody({ newly_covered_operations: [] }),
                confirmations_required: {
                  target: true,
                  auth: false,
                  credential: false,
                  allow_operations: [],
                },
              },
            },
    });

    await modal.click("Preview changes");
    expect(modal.container.textContent).toContain("Change preview");

    // A concurrent binding change lands after the preview.
    current = connectorDetail({
      bindings: [
        { agent_id: "*", tools: ["*"], events: [] },
        { agent_id: "code-reviewer", tools: ["listInvoices"], events: [] },
      ],
    });
    await modal.toggleByLabel(
      "I confirm the target address changes to https://billing-v2.example",
    );
    await modal.click("Confirm and switch");

    expect(modal.switchRequests("upgrade")).toHaveLength(1);
    expect(modal.container.textContent).toContain(
      "The instance state changed since the preview. Review the changes again before confirming.",
    );
    expect(modal.container.textContent).not.toContain("Change preview");
    expect(modal.onCommitted).not.toHaveBeenCalled();

    // Fresh review against the new state succeeds.
    await modal.click("Preview changes");
    const requestsBeforeCommit = modal.switchRequests("upgrade").length;
    expect(requestsBeforeCommit).toBe(2);
    await modal.toggleByLabel(
      "I confirm the target address changes to https://billing-v2.example",
    );
    await modal.click("Confirm and switch");
    expect(modal.switchRequests("upgrade")).toHaveLength(3);
    expect(modal.container.textContent).toContain("Switched billing from 1.0.0 to 2.0.0.");
    expect(modal.onCommitted).toHaveBeenCalledTimes(1);
  });

  it("rolls back to an installed version through the rollback endpoint", async () => {
    const modal = await mountModal({
      connector: () => connectorDetail({ version: "2.0.0" }),
      onSwitch: (endpoint, body) => {
        expect(endpoint).toBe("rollback");
        if (!body.confirm) {
          return {
            body: {
              committed: false,
              ...switchDiffBody({
                from_version: "2.0.0",
                to_version: "1.0.0",
                target_change: {
                  from: "https://billing-v2.example",
                  to: "https://billing.example",
                },
                operations_added: [],
                operations_removed: [
                  { method: "POST", path: "/invoices", parameters: null, request_body: {} },
                ],
                newly_covered_operations: [],
              }),
              confirmations_required: {
                target: true,
                auth: false,
                credential: false,
                allow_operations: [],
              },
            },
          };
        }
        return {
          body: {
            committed: true,
            ...switchDiffBody({
              from_version: "2.0.0",
              to_version: "1.0.0",
              newly_covered_operations: [],
            }),
            confirmations_required: null,
          },
        };
      },
    });

    expect(modal.container.textContent).toContain("Current v2.0.0");
    expect(modal.container.textContent).toContain("v1.0.0 · bearer · https://billing.example");
    await modal.click("Preview changes");

    const plan = modal.switchRequests("rollback")[0];
    expect(plan.body).toEqual({
      to: "1.0.0",
      latest: false,
      confirm: false,
      confirm_target: null,
      confirm_auth: null,
      credential: null,
      allow_operations: [],
      config: null,
      confirm_command: null,
      confirm_args: null,
      confirm_permissions: [],
      confirm_credentials: false,
      confirm_bindings: [],
    });
    expect(modal.container.textContent).toContain("Operations removed");
    expect(modal.container.textContent).toContain("POST /invoices");
    expect(modal.container.textContent).not.toContain("New operations covered by existing bindings");

    await modal.toggleByLabel(
      "I confirm the target address changes to https://billing.example",
    );
    await modal.click("Confirm and switch");
    const commit = modal.switchRequests("rollback")[1];
    expect(commit.body).toEqual({
      to: "1.0.0",
      latest: false,
      confirm: true,
      confirm_target: "https://billing.example",
      confirm_auth: null,
      credential: null,
      allow_operations: [],
      config: null,
      confirm_command: null,
      confirm_args: null,
      confirm_permissions: [],
      confirm_credentials: false,
      confirm_bindings: [],
    });
    expect(modal.switchRequests("upgrade")).toHaveLength(0);
    expect(modal.container.textContent).toContain("Switched billing from 2.0.0 to 1.0.0.");
    expect(modal.onCommitted).toHaveBeenCalledTimes(1);
  });

  it("switches custom instances only between locally imported versions without consulting the catalog", async () => {
    const customPackage = (version: string, baseUrl: string) => ({
      source: "custom",
      id: "billing",
      version,
      name: "Billing API",
      summary: "Custom imported billing",
      protocol: "openapi3",
      base_url: baseUrl,
      auth_type: "bearer",
      capabilities: ["http", "openapi3"],
      files: 2,
      installed_at: "2026-12-15T10:00:00Z",
      lock_error: null,
    });
    const modal = await mountModal({
      connector: () => ({
        instance: {
          connector_id: "billing",
          enabled: true,
          transport: "package",
          credential_profile: "billing-bearer",
          binding_count: 1,
        },
        definition: {
          transport: "package",
          source: "custom",
          id: "billing",
          version: "1.0.1",
          enabled: true,
          credential_profile: "billing-bearer",
        },
        bindings: [{ agent_id: "*", tools: ["*"], events: [] }],
        catalog: null,
      }),
      packages: [
        customPackage("1.0.0", "https://billing.internal"),
        customPackage("1.0.1", "https://billing.internal"),
        customPackage("1.0.2", "https://billing-internal-2"),
        // Same-name official packages must never leak into custom targets.
        packageDto("2.0.0", "https://billing-v2.example"),
      ],
      onSwitch: (_endpoint, body) => ({
        body: {
          committed: false,
          ...switchDiffBody({
            from_version: "1.0.1",
            to_version: String(body.to),
            target_change:
              body.to === "1.0.2"
                ? { from: "https://billing.internal", to: "https://billing-internal-2" }
                : null,
            auth_change: null,
            operations_added: [],
            operations_removed: [],
            newly_covered_operations: [],
            grants_becoming_inert: [],
            bindings: [],
          }),
          confirmations_required: {
            target: body.to === "1.0.2",
            auth: false,
            credential: false,
            allow_operations: [],
          },
        },
      }),
    });

    expect(modal.container.textContent).toContain("Current v1.0.1");
    expect(modal.container.textContent).toContain("Upgrade to newer imported version");
    // The official catalog is never queried for a custom-source instance.
    expect(
      modal.requests.some((request) => request.url.includes("/connector-packages/catalog")),
    ).toBe(false);
    // Upgrade offers come from locally imported versions only.
    expect(Array.from(modal.container.querySelectorAll("option")).map((o) => o.value)).toEqual([
      "1.0.2",
    ]);
    expect(modal.container.textContent).toContain("v1.0.2 · bearer · https://billing-internal-2");

    await modal.click("Preview changes");
    expect(modal.switchRequests("upgrade")[0].body).toEqual({
      to: "1.0.2",
      latest: false,
      confirm: false,
      confirm_target: null,
      confirm_auth: null,
      credential: null,
      allow_operations: [],
      config: null,
      confirm_command: null,
      confirm_args: null,
      confirm_permissions: [],
      confirm_credentials: false,
      confirm_bindings: [],
    });
    expect(modal.container.textContent).toContain("1.0.1 → 1.0.2");

    // Rollback offers only the older imported version, never official 2.0.0.
    await modal.click("Rollback to installed version");
    expect(Array.from(modal.container.querySelectorAll("option")).map((o) => o.value)).toEqual([
      "1.0.0",
    ]);
    await modal.click("Preview changes");
    expect(modal.switchRequests("rollback")[0].body).toMatchObject({
      to: "1.0.0",
      latest: false,
      confirm: false,
    });
    expect(modal.container.textContent).toContain("1.0.1 → 1.0.0");
  });

  it("keeps local rollback available when the official catalog is unreachable", async () => {
    const modal = await mountModal({
      connector: () => connectorDetail({ version: "2.0.0" }),
      packages: [
        packageDto("1.0.0", "https://billing.example"),
        packageDto("2.0.0", "https://billing-v2.example"),
      ],
      catalog: () => {
        throw new Error("catalog unreachable");
      },
      onSwitch: (_endpoint, body) => ({
        body: {
          committed: false,
          ...switchDiffBody({
            from_version: "2.0.0",
            to_version: String(body.to),
            target_change: null,
            auth_change: null,
            operations_added: [],
            operations_removed: [],
            newly_covered_operations: [],
            grants_becoming_inert: [],
            bindings: [],
          }),
          confirmations_required: {
            target: false,
            auth: false,
            credential: false,
            allow_operations: [],
          },
        },
      }),
    });

    // The catalog failure degrades instead of blocking the modal: rollback
    // needs only the local store.
    expect(modal.container.querySelector(".settings-error-banner")).toBeNull();
    expect(modal.container.textContent).toContain("Official catalog unavailable");
    expect(modal.container.textContent).toContain("catalog unreachable");
    expect(modal.container.textContent).toContain("Current v2.0.0");
    expect(modal.button("Upgrade to catalog version").disabled).toBe(true);
    expect(Array.from(modal.container.querySelectorAll("option")).map((o) => o.value)).toEqual([
      "1.0.0",
    ]);

    await modal.click("Preview changes");
    expect(modal.switchRequests("rollback")[0].body).toMatchObject({
      to: "1.0.0",
      latest: false,
      confirm: false,
    });
    expect(modal.container.textContent).toContain("Change preview");
  });

  it("keeps the old version and requires a fresh preview after a rejected commit", async () => {
    const modal = await mountModal({
      onSwitch: (_endpoint, body) => {
        if (!body.confirm) {
          return {
            body: {
              committed: false,
              ...switchDiffBody({ newly_covered_operations: [] }),
              confirmations_required: {
                target: true,
                auth: false,
                credential: false,
                allow_operations: [],
              },
            },
          };
        }
        return {
          status: 400,
          body: { error: "connector 'billing' changed during the switch; re-run the plan" },
        };
      },
    });

    await modal.click("Preview changes");
    await modal.toggleByLabel(
      "I confirm the target address changes to https://billing-v2.example",
    );
    await modal.click("Confirm and switch");

    expect(modal.container.textContent).toContain(
      "connector 'billing' changed during the switch; re-run the plan",
    );
    expect(modal.container.textContent).toContain("Current v1.0.0");
    expect(modal.container.textContent).not.toContain("Switched billing");
    expect(modal.container.textContent).not.toContain("Change preview");
    expect(modal.onCommitted).not.toHaveBeenCalled();
    expect(modal.button("Preview changes")).toBeTruthy();
  });

  it("rejects confirming an upgrade whose target uses unsupported auth, before and after preview", async () => {
    const modal = await mountModal({
      packages: [
        packageDto("1.0.0", "https://billing.example"),
        packageDto("2.0.0", "https://billing-v2.example", "apikey"),
      ],
      catalog: () =>
        catalogWith([
          { version: "1.0.0", baseUrl: "https://billing.example", authType: "bearer" },
          { version: "2.0.0", baseUrl: "https://billing-v2.example", authType: "apikey" },
          { version: "3.0.0", baseUrl: "https://billing-v3.example", authType: "apikey" },
        ]),
      onSwitch: (_endpoint, body) => {
        if (!body.confirm) {
          return {
            body: {
              committed: false,
              ...switchDiffBody({
                to_version: "3.0.0",
                target_change: {
                  from: "https://billing.example",
                  to: "https://billing-v3.example",
                },
                auth_change: { from: "bearer", to: "apikey" },
                newly_covered_operations: [],
              }),
              confirmations_required: {
                target: true,
                auth: true,
                credential: false,
                allow_operations: [],
              },
            },
          };
        }
        return { status: 400, body: { error: "unexpected commit" } };
      },
    });

    // Both catalog upgrade targets use unsupported auth; the rejection shows
    // before any preview, with the newest version selected by default.
    expect(modal.container.textContent).toContain("Current v1.0.0");
    expect(modal.container.textContent).toContain(
      "This GUI cannot confirm a version switch involving auth type apikey during the transition",
    );

    // Read-only preview still works.
    await modal.click("Preview changes");
    expect(modal.container.textContent).toContain("Change preview");
    expect(modal.container.textContent).toContain("Auth type: bearer → apikey");

    // Granting every required confirmation still leaves commit disabled.
    const confirmButton = modal.button("Confirm and switch");
    await modal.toggleByLabel(
      "I confirm the target address changes to https://billing-v3.example",
    );
    await modal.toggleByLabel("I confirm the auth type changes to apikey");
    expect(confirmButton.disabled).toBe(true);

    // Selecting another unsupported target keeps the rejection after the plan
    // reset; it cannot be laundered through preview or selection changes.
    await modal.selectOption("2.0.0");
    expect(modal.container.textContent).toContain(
      "This GUI cannot confirm a version switch involving auth type apikey during the transition",
    );
    expect(modal.container.textContent).not.toContain("Change preview");

    // Only the read-only preview request was ever sent.
    expect(modal.switchRequests()).toHaveLength(1);
    expect(modal.switchRequests().filter((request) => request.body?.confirm)).toHaveLength(0);
  });

  it("shows both HTTP mappings and retains the explicit ID without new confirmations", async () => {
    const mapping = (target: string, name: string) => ({
      target, auth_type: "headers", headers: [{ name, template: "{{key}}" }],
    });
    const modal = await mountModal({
      connector: () => connectorDetail({ credentialProfile: "shared" }),
      packages: [packageDto("1.0.0", "https://billing.example", "headers")],
      catalog: () => catalogWith([
        { version: "1.0.0", baseUrl: "https://billing.example", authType: "headers" },
        { version: "2.0.0", baseUrl: "https://billing-v2.example", authType: "headers" },
      ]),
      onSwitch: () => ({
        body: {
          committed: false,
          ...switchDiffBody({ auth_change: { from: "headers", to: "headers" }, newly_covered_operations: [] }),
          from_http: mapping("https://billing.example", "X-Original"),
          to_http: mapping("https://billing-v2.example", "X-Changed"),
          confirmations_required: { target: false, auth: false, credential: false, allow_operations: [] },
        },
      }),
    });
    await modal.click("Preview changes");
    for (const text of ["X-Original: {{key}}", "X-Changed: {{key}}", "Keep current profile: shared"]) {
      expect(modal.container.textContent).toContain(text);
    }
    expect(modal.button("Confirm and switch").disabled).toBe(false);
  });

  it("blocks retaining an incompatible ID even when cached metadata still looks compatible", async () => {
    const modal = await mountModal({
      connector: () => connectorDetail({ credentialProfile: "billing-bearer" }),
      onSwitch: () => ({
        body: {
          committed: false,
          ...switchDiffBody({ auth_change: null, newly_covered_operations: [] }),
          confirmations_required: { target: false, auth: false, credential: true, allow_operations: [] },
        },
      }),
    });
    await modal.click("Preview changes");
    expect(modal.container.textContent).not.toContain("Keep current profile");
    expect(modal.container.querySelector('option[value="billing-bearer"]')).toBeNull();
    expect(modal.button("Confirm and switch").disabled).toBe(true);
    await modal.selectOption("billing-bearer-v2");
    expect(modal.button("Confirm and switch").disabled).toBe(false);
  });

  it("rejects a same-type switch between unsupported auth versions even without an auth change", async () => {
    const modal = await mountModal({
      connector: () => connectorDetail({ credentialProfile: null }),
      packages: [packageDto("1.0.0", "https://billing.example", "apikey")],
      catalog: () =>
        catalogWith([
          { version: "1.0.0", baseUrl: "https://billing.example", authType: "apikey" },
          { version: "2.0.0", baseUrl: "https://billing-v2.example", authType: "apikey" },
        ]),
      onSwitch: (_endpoint, body) => {
        if (!body.confirm) {
          return {
            body: {
              committed: false,
              ...switchDiffBody({
                target_change: null,
                auth_change: null,
                newly_covered_operations: [],
              }),
              confirmations_required: {
                target: false,
                auth: false,
                credential: false,
                allow_operations: [],
              },
            },
          };
        }
        return { status: 400, body: { error: "unexpected commit" } };
      },
    });

    // The pinned current version already uses unsupported auth.
    expect(modal.container.textContent).toContain(
      "This GUI cannot confirm a version switch involving auth type apikey during the transition",
    );

    await modal.click("Preview changes");
    expect(modal.container.textContent).toContain("Change preview");

    // The plan itself requires no confirmations; the auth guard is the only
    // gate and keeps the commit disabled.
    const confirmButton = modal.button("Confirm and switch");
    expect(confirmButton.disabled).toBe(true);

    expect(modal.switchRequests()).toHaveLength(1);
    expect(modal.switchRequests().filter((request) => request.body?.confirm)).toHaveLength(0);
  });

  it("rejects rolling back to an installed version with unsupported auth", async () => {
    const modal = await mountModal({
      connector: () => connectorDetail({ version: "2.0.0" }),
      packages: [
        packageDto("1.0.0", "https://billing.example", "apikey"),
        packageDto("2.0.0", "https://billing-v2.example"),
      ],
      catalog: () =>
        catalogWith([
          { version: "1.0.0", baseUrl: "https://billing.example", authType: "apikey" },
          { version: "2.0.0", baseUrl: "https://billing-v2.example", authType: "bearer" },
        ]),
      onSwitch: (endpoint, body) => {
        expect(endpoint).toBe("rollback");
        if (!body.confirm) {
          return {
            body: {
              committed: false,
              ...switchDiffBody({
                from_version: "2.0.0",
                to_version: "1.0.0",
                target_change: {
                  from: "https://billing-v2.example",
                  to: "https://billing.example",
                },
                auth_change: { from: "bearer", to: "apikey" },
                newly_covered_operations: [],
              }),
              confirmations_required: {
                target: true,
                auth: true,
                credential: false,
                allow_operations: [],
              },
            },
          };
        }
        return { status: 400, body: { error: "unexpected commit" } };
      },
    });

    expect(modal.container.textContent).toContain("Current v2.0.0");
    expect(modal.container.textContent).toContain("v1.0.0 · apikey · https://billing.example");
    expect(modal.container.textContent).toContain(
      "This GUI cannot confirm a version switch involving auth type apikey during the transition",
    );

    await modal.click("Preview changes");
    const confirmButton = modal.button("Confirm and switch");
    await modal.toggleByLabel(
      "I confirm the target address changes to https://billing.example",
    );
    await modal.toggleByLabel("I confirm the auth type changes to apikey");
    expect(confirmButton.disabled).toBe(true);

    expect(modal.switchRequests()).toHaveLength(1);
    expect(modal.switchRequests().filter((request) => request.body?.confirm)).toHaveLength(0);
  });

  it("previews MCP stdio command/args/permission/credential/binding diffs and commits only after explicit confirmations", async () => {
    const mcpPackage = (version: string, pkgVer: string) => ({
      source: "official",
      id: "billing",
      version,
      name: "Filesystem Tools",
      summary: "MCP stdio filesystem tools",
      protocol: "mcp",
      base_url: "",
      auth_type: "",
      capabilities: ["mcp", "mcp-stdio"],
      mcp: {
        transport: "stdio",
        command: "npx",
        args: ["-y", `@acme/mcp-filesystem@${pkgVer}`],
        config: [],
        credentials: [],
        permissions: ["tools"],
      },
      files: 4,
      installed_at: "2026-12-15T10:00:00Z",
      lock_error: null,
    });
    const modal = await mountModal({
      connector: () => ({
        instance: {
          connector_id: "billing",
          enabled: true,
          transport: "package",
          credential_profile: null,
          binding_count: 1,
          allow_launch: true,
        },
        definition: {
          transport: "package",
          source: "official",
          id: "billing",
          version: "1.0.0",
          enabled: true,
          allow_launch: true,
        },
        bindings: [{ agent_id: "default", tools: ["read_file"], events: [] }],
        catalog: null,
      }),
      packages: [mcpPackage("1.0.0", "1.2.0"), mcpPackage("2.0.0", "1.3.0")],
      catalog: () => ({
        origin: "https://holon.run",
        connectors: [
          {
            id: "billing",
            name: "Filesystem Tools",
            summary: "MCP stdio filesystem tools",
            latest_version: "2.0.0",
            versions: [
              {
                version: "1.0.0",
                protocol: "mcp",
                base_url: "",
                auth_type: "",
                capabilities: ["mcp", "mcp-stdio"],
                operations: [],
                transport: "stdio",
                command: "npx",
                args: ["-y", "@acme/mcp-filesystem@1.2.0"],
              },
              {
                version: "2.0.0",
                protocol: "mcp",
                base_url: "",
                auth_type: "",
                capabilities: ["mcp", "mcp-stdio"],
                operations: [],
                transport: "stdio",
                command: "npx",
                args: ["-y", "@acme/mcp-filesystem@1.3.0"],
              },
            ],
          },
        ],
      }),
      onSwitch: (_endpoint, body) => {
        const diff = switchDiffBody({
          connector_id: "billing",
          to_version: "2.0.0",
          target_change: null,
          auth_change: null,
          command_change: {
            from_command: "npx",
            from_args: ["-y", "@acme/mcp-filesystem@1.2.0"],
            to_command: "npx",
            to_args: ["-y", "@acme/mcp-filesystem@1.3.0"],
          },
          permissions_change: {
            from: ["tools"],
            to: ["tools", "resources"],
            added: ["resources"],
            removed: [],
          },
          credential_slots_change: {
            from: ["legacy"],
            to: ["token"],
            added: ["token"],
            removed: ["legacy"],
            mapping_changed: true,
          },
          config_change: { added: ["root"], removed: ["tmpdir"], changed: ["timeout"] },
          operations_added: [],
          newly_covered_operations: [],
          bindings: [{ agent_id: "default", tools: ["read_file"], wildcard: false }],
        });
        if (!body.confirm) {
          return {
            body: {
              committed: false,
              ...diff,
              confirmations_required: {
                target: false,
                auth: false,
                credential: false,
                allow_operations: [],
                command: true,
                permissions: ["tools", "resources"],
                credentials: true,
                bindings: ["default"],
              },
            },
          };
        }
        return {
          body: {
            committed: true,
            ...diff,
            confirmations_required: null,
          },
        };
      },
    });

    expect(modal.container.textContent).toContain("Current v1.0.0");
    expect(modal.container.textContent).toContain("resets launch approval");

    await modal.click("Preview changes");
    expect(modal.container.textContent).toContain("Change preview");
    expect(modal.container.textContent).toContain("Command and arguments change");
    expect(modal.container.textContent).toContain("@acme/mcp-filesystem@1.2.0");
    expect(modal.container.textContent).toContain("@acme/mcp-filesystem@1.3.0");
    expect(modal.container.textContent).toContain("without a shell");
    expect(modal.container.textContent).toContain("Permissions: added resources; removed");
    expect(modal.container.textContent).toContain(
      "Credential slots: added token; removed legacy; mapping changed",
    );
    expect(modal.container.textContent).toContain(
      "Config schema keys: added root; removed tmpdir; changed timeout",
    );
    expect(modal.button("Confirm and switch").disabled).toBe(true);

    const checkboxes = Array.from(
      modal.container.querySelectorAll<HTMLInputElement>('input[type="checkbox"]'),
    );
    expect(checkboxes).toHaveLength(4);
    for (const checkbox of checkboxes) {
      await act(async () => {
        checkbox.click();
      });
    }
    expect(modal.button("Confirm and switch").disabled).toBe(false);

    await modal.click("Confirm and switch");
    expect(modal.container.textContent).toContain("Switched billing from 1.0.0 to 2.0.0.");

    const commits = modal.switchRequests().filter((request) => request.body?.confirm);
    expect(commits).toHaveLength(1);
    expect(commits[0].body).toMatchObject({
      to: "2.0.0",
      confirm: true,
      confirm_command: "npx",
      confirm_args: ["-y", "@acme/mcp-filesystem@1.3.0"],
      confirm_permissions: ["tools", "resources"],
      confirm_credentials: true,
      confirm_bindings: ["default"],
    });
  });

  it("renders added/removed operation parameters and request bodies, changed operation diffs, and inert grants", async () => {
    const modal = await mountModal({
      onSwitch: () => ({
        body: {
          committed: false,
          ...switchDiffBody({
            target_change: null,
            operations_added: [
              {
                method: "POST",
                path: "/invoices",
                parameters: [
                  { name: "idempotency_key", in: "header", required: true, schema: { type: "string" } },
                ],
                request_body: {
                  required: true,
                  content: {
                    "application/json": {
                      schema: {
                        type: "object",
                        properties: { amount_cents: { type: "integer" } },
                      },
                    },
                  },
                },
              },
            ],
            operations_removed: [
              {
                method: "DELETE",
                path: "/drafts/{id}",
                parameters: [{ name: "id", in: "path", required: true }],
                request_body: null,
              },
            ],
            operations_changed: [
              {
                operation_id: "listInvoices",
                fields: ["parameters", "request_body"],
                from: {
                  method: "GET",
                  path: "/invoices",
                  parameters: [{ name: "limit", in: "query", schema: { type: "integer" } }],
                  request_body: null,
                },
                to: {
                  method: "GET",
                  path: "/invoices",
                  parameters: [
                    { name: "limit", in: "query", schema: { type: "integer" } },
                    { name: "currency", in: "query", required: true, schema: { type: "string" } },
                  ],
                  request_body: {
                    required: false,
                    content: {
                      "application/json": {
                        schema: { type: "object", properties: { filter: { type: "string" } } },
                      },
                    },
                  },
                },
              },
            ],
            newly_covered_operations: [],
            grants_becoming_inert: ["deleteDraft", "legacyExport"],
          }),
          confirmations_required: {
            target: false,
            auth: false,
            credential: false,
            allow_operations: [],
          },
        },
      }),
    });

    await modal.click("Preview changes");

    // Added operation renders collapsible parameters & request body content.
    const addedItem = Array.from(modal.container.querySelectorAll("li")).find((item) =>
      item.textContent?.includes("POST /invoices"),
    );
    expect(addedItem).toBeTruthy();
    const addedDetails = addedItem!.querySelector("details")!;
    expect(addedDetails).toBeTruthy();
    expect(addedDetails.open).toBe(false);
    expect(addedDetails.querySelector("summary")?.textContent).toBe("Parameters & request body");
    await act(async () => {
      addedDetails.querySelector("summary")!.click();
    });
    expect(addedDetails.open).toBe(true);
    const addedPres = Array.from(addedDetails.querySelectorAll("pre")).map((pre) => pre.textContent ?? "");
    expect(addedPres.some((text) => text.includes('"idempotency_key"'))).toBe(true);
    expect(addedPres.some((text) => text.includes('"amount_cents"'))).toBe(true);

    // Removed operation renders its parameters as collapsible details.
    const removedItem = Array.from(modal.container.querySelectorAll("li")).find((item) =>
      item.textContent?.includes("DELETE /drafts/{id}"),
    );
    expect(removedItem).toBeTruthy();
    const removedDetails = removedItem!.querySelector("details")!;
    expect(removedDetails).toBeTruthy();
    expect(removedDetails.querySelector("summary")?.textContent).toBe("Parameters");
    expect(removedDetails.textContent).toContain('"in": "path"');

    // Changed operation renders actual before/after diffs for parameters and requestBody.
    const changedItem = Array.from(modal.container.querySelectorAll("li")).find((item) =>
      item.textContent?.includes("listInvoices (parameters, request_body)"),
    );
    expect(changedItem).toBeTruthy();
    const changedDetails = changedItem!.querySelector("details")!;
    expect(changedDetails).toBeTruthy();
    expect(changedDetails.open).toBe(true);
    expect(changedDetails.querySelector("summary")?.textContent).toBe("Operation diff details");
    const diffPres = Array.from(changedDetails.querySelectorAll("pre")).map((pre) => pre.textContent ?? "");
    expect(diffPres).toHaveLength(4);
    // Parameters before vs after
    expect(diffPres[0]).toContain('"limit"');
    expect(diffPres[0]).not.toContain('"currency"');
    expect(diffPres[1]).toContain('"limit"');
    expect(diffPres[1]).toContain('"currency"');
    // Request body before (None) vs after
    expect(diffPres[2]).toBe("None");
    expect(diffPres[3]).toContain('"filter"');

    // Inert grants are explicitly listed in the preview.
    expect(modal.container.textContent).toContain("Grants that become inert");
    expect(modal.container.textContent).toContain("deleteDraft");
    expect(modal.container.textContent).toContain("legacyExport");
  });

  it("shows a guidance hint when credential confirmation is required and no bearer_token profile exists", async () => {
    const modal = await mountModal({
      connector: () => connectorDetail({ credentialProfile: null }),
      credentialStore: {
        profiles: [
          { profile: "billing-basic", kind: "basic_auth", configured: true, hasMaterial: true },
        ],
      },
      onSwitch: () => ({
        body: {
          committed: false,
          ...switchDiffBody({
            target_change: null,
            auth_change: { from: "none", to: "bearer" },
            operations_added: [],
            newly_covered_operations: [],
          }),
          confirmations_required: {
            target: false,
            auth: true,
            credential: true,
            allow_operations: [],
          },
        },
      }),
    });

    await modal.click("Preview changes");
    expect(modal.container.textContent).toContain("Auth type: none → bearer");
    expect(modal.container.textContent).toContain(
      "Create a matching profile in Credentials first.",
    );

    const confirmButton = modal.button("Confirm and switch");
    await modal.toggleByLabel("I confirm the auth type changes to bearer");
    expect(confirmButton.disabled).toBe(true);
  });

  it("shows dynamic toolset warning and requires binding confirmation for GraphQL/Remote MCP upgrades", async () => {
    const graphqlCatalog = {
      origin: "https://holon.run",
      connectors: [
        {
          id: "billing",
          name: "Billing GraphQL",
          summary: "GraphQL service",
          protocol: "graphql",
          latest_version: "2.0.0",
          versions: [
            {
              version: "1.0.0",
              protocol: "graphql",
              base_url: "https://gql.example/v1/graphql",
              auth_type: "bearer",
              capabilities: ["http", "graphql"],
              operations: [],
            },
            {
              version: "2.0.0",
              protocol: "graphql",
              base_url: "https://gql.example/v2/graphql",
              auth_type: "bearer",
              capabilities: ["http", "graphql"],
              operations: [],
            },
          ],
        },
      ],
    };

    const modal = await mountModal({
      catalog: () => graphqlCatalog,
      packages: [
        {
          ...packageDto("1.0.0", "https://gql.example/v1/graphql"),
          protocol: "graphql",
          capabilities: ["http", "graphql"],
        },
        {
          ...packageDto("2.0.0", "https://gql.example/v2/graphql"),
          protocol: "graphql",
          capabilities: ["http", "graphql"],
        },
      ],
      connector: () => ({
        ...connectorDetail({ bindings: [{ agent_id: "agent-a", tools: ["*"], events: [] }] }),
        definition: {
          transport: "package",
          source: "official",
          id: "billing",
          version: "1.0.0",
          protocol: "graphql",
          enabled: true,
          credential_profile: "billing-bearer",
        },
      }),
      onSwitch: (_endpoint, body) => ({
        body: {
          committed: Boolean(body.confirm),
          ...switchDiffBody({
            target_change: {
              from: "https://gql.example/v1/graphql",
              to: "https://gql.example/v2/graphql",
            },
            tools_unknown: true,
            schema_change: {
              from_file: "README.md",
              from_sha256: "1111",
              to_file: "README.md",
              to_sha256: "2222",
            },
            operations_added: [],
            newly_covered_operations: [],
            bindings: [{ agent_id: "agent-a", tools: ["*"], wildcard: true }],
          }),
          confirmations_required: body.confirm
            ? null
            : {
                target: true,
                auth: false,
                credential: false,
                allow_operations: [],
                bindings: ["agent-a"],
              },
        },
      }),
    });

    await modal.click("Preview changes");
    expect(modal.container.textContent).toContain("discovers tools dynamically at runtime");
    expect(modal.container.textContent).toContain("GraphQL introspection may send");
    expect(modal.container.textContent).toContain("Schema / description file changed");

    const confirmButton = modal.button("Confirm and switch");
    expect(confirmButton.disabled).toBe(true);
    await modal.toggleByLabel("I confirm the target address changes to https://gql.example/v2/graphql");
    expect(confirmButton.disabled).toBe(true);
    await modal.toggleByLabel("I confirm the impact on bound agents: agent-a");
    expect(confirmButton.disabled).toBe(false);

    await modal.click("Confirm and switch");
    const commitCall = modal.requests.find(
      (req) => req.url.endsWith("/upgrade") && req.body?.confirm === true,
    );
    expect(commitCall?.body).toMatchObject({
      to: "2.0.0",
      confirm: true,
      confirm_target: "https://gql.example/v2/graphql",
      confirm_bindings: ["agent-a"],
    });
  });
});

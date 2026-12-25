// @vitest-environment happy-dom
import { act } from "react";
import { createRoot, type Root } from "react-dom/client";
import { afterEach, beforeEach, describe, expect, it, vi } from "vitest";

import { DeviceAuthPage } from "./DeviceAuthPage";

vi.mock("react-i18next", () => ({ useTranslation: () => ({ t: (key: string) => key }) }));

let root: Root | undefined;
let container: HTMLDivElement;

beforeEach(() => {
  vi.clearAllMocks();
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  container = document.createElement("div");
  vi.spyOn(window.location, "replace").mockImplementation(() => {});
});

afterEach(async () => {
  await act(async () => root?.unmount());
  root = undefined;
  window.history.replaceState(null, "", "/");
  vi.restoreAllMocks();
  vi.unstubAllGlobals();
});

describe("DeviceAuthPage", () => {
  it("never auto-approves from URL parameters and requires explicit lookup and confirmation", async () => {
    window.history.replaceState(null, "", "/device?user_code=ABCD-EFGH#approve=1");
    const fetchMock = vi.fn(async (url: string, init?: RequestInit) => {
      if (url === "/api/auth/method") {
        return Response.json({ mode: "oidc", native_oidc_loopback: true, device_login: true });
      }
      if (url === "/api/auth/device/lookup") {
        expect(init?.method).toBe("POST");
        expect(init?.credentials).toBe("include");
        return Response.json({
          ok: true,
          confirmation_token: "confirm-tok-1",
          node_origin: "https://cloud.example.com",
          user_id: "oidc-alice",
          display_name: "Alice",
          client_label: "holon CLI",
          expires_at: "2026-12-25T10:00:00Z",
          shared_permissions_summary: "Shared per-profile session",
        });
      }
      if (url === "/api/auth/device/decision") {
        const body = JSON.parse(String(init?.body));
        expect(body).toEqual({
          user_code: "ABCD-EFGH",
          confirmation_token: "confirm-tok-1",
          decision: "approve",
        });
        return Response.json({ ok: true, status: "approved" });
      }
      throw new Error(`unexpected fetch: ${url}`);
    });
    vi.stubGlobal("fetch", fetchMock);

    root = createRoot(container);
    await act(async () => root!.render(<DeviceAuthPage />));

    // Visiting /device only checks /api/auth/method; never auto-looks up or approves.
    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock.mock.calls[0]?.[0]).toBe("/api/auth/method");

    const input = container.querySelector<HTMLInputElement>("#device-user-code")!;
    expect(input.value).toBe("");

    // Manually enter code and submit lookup.
    await act(async () => {
      const valueSetter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")!.set!;
      valueSetter.call(input, "ABCD-EFGH");
      input.dispatchEvent(new Event("input", { bubbles: true }));
    });
    await act(async () => {
      container.querySelector("form")!.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
    });

    // Review screen displays node, identity, client, shared permissions, and warning before decision.
    expect(container.textContent).toContain("https://cloud.example.com");
    expect(container.textContent).toContain("Alice (oidc-alice)");
    expect(container.textContent).toContain("holon CLI");
    expect(container.textContent).toContain("Shared per-profile session");
    expect(container.textContent).toContain("auth.deviceConfirmWarning");
    expect(fetchMock).toHaveBeenCalledTimes(2);

    // Explicit click on Approve sends POST /api/auth/device/decision.
    const buttons = Array.from(container.querySelectorAll("button"));
    const approveButton = buttons.find((btn) => btn.textContent === "auth.deviceApprove")!;
    await act(async () => {
      approveButton.click();
    });
    expect(fetchMock).toHaveBeenCalledTimes(3);
    expect(container.textContent).toContain("auth.deviceApproved");
  });

  it("disables device authorization when server is local or lacks device_login capability", async () => {
    window.history.replaceState(null, "", "/device");
    vi.stubGlobal(
      "fetch",
      vi.fn(async () => Response.json({ mode: "local", native_oidc_loopback: false, device_login: false })),
    );

    root = createRoot(container);
    await act(async () => root!.render(<DeviceAuthPage />));

    expect(container.querySelector("#device-user-code")).toBeNull();
    expect(container.textContent).toContain("auth.deviceUnavailable");
  });
});

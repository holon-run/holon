// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, it, vi } from "vitest";

import type { createRuntimeClient } from "../../../runtime/client";
import { ConnectorCatalogIcon } from "./ConnectorCatalogIcon";

afterEach(() => {
  vi.unstubAllGlobals();
});

it("renders a fetched catalog logo and falls back to the protocol icon on failure", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const createObjectURL = vi.fn(() => "blob:catalog-icon");
  const revokeObjectURL = vi.fn();
  class TestURL extends URL {}
  TestURL.createObjectURL = createObjectURL;
  TestURL.revokeObjectURL = revokeObjectURL;
  vi.stubGlobal("URL", TestURL);
  const getConnectorCatalogIcon = vi
    .fn()
    .mockResolvedValueOnce({ blob: new Blob([new Uint8Array([1])], { type: "image/png" }) })
    .mockRejectedValueOnce(new Error("missing"));
  const client = { getConnectorCatalogIcon } as unknown as ReturnType<typeof createRuntimeClient>;
  const container = document.createElement("div");
  document.body.append(container);
  const root = createRoot(container);

  await act(async () => {
    root.render(
      <ConnectorCatalogIcon client={client} connectorId="notion" hasIcon isMcpStdio={false} />,
    );
    await Promise.resolve();
  });
  expect(getConnectorCatalogIcon).toHaveBeenCalledWith("notion", expect.any(Object));
  const image = container.querySelector("img");
  expect(image?.getAttribute("src")).toBe("blob:catalog-icon");
  expect(image?.getAttribute("width")).toBe("17");

  await act(async () => {
    root.render(
      <ConnectorCatalogIcon client={client} connectorId="notion" hasIcon isMcpStdio={false} />,
    );
    await Promise.resolve();
  });
  await act(async () => {
    root.unmount();
  });
  expect(revokeObjectURL).toHaveBeenCalledWith("blob:catalog-icon");

  const fallbackRoot = createRoot(container);
  await act(async () => {
    fallbackRoot.render(
      <ConnectorCatalogIcon client={client} connectorId="missing" hasIcon isMcpStdio={false} />,
    );
    await Promise.resolve();
  });
  expect(container.querySelector("img")).toBeNull();
  expect(container.querySelector("svg")).not.toBeNull();
  await act(async () => {
    fallbackRoot.unmount();
  });
  container.remove();
});

it("falls back to the protocol icon when the fetched logo fails to decode", async () => {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const createObjectURL = vi.fn(() => "blob:broken-icon");
  const revokeObjectURL = vi.fn();
  class TestURL extends URL {}
  TestURL.createObjectURL = createObjectURL;
  TestURL.revokeObjectURL = revokeObjectURL;
  vi.stubGlobal("URL", TestURL);
  const getConnectorCatalogIcon = vi.fn().mockResolvedValueOnce({
    blob: new Blob([new Uint8Array([1])], { type: "image/png" }),
  });
  const client = { getConnectorCatalogIcon } as unknown as ReturnType<typeof createRuntimeClient>;
  const container = document.createElement("div");
  document.body.append(container);
  const root = createRoot(container);

  await act(async () => {
    root.render(
      <ConnectorCatalogIcon client={client} connectorId="notion" hasIcon isMcpStdio={false} />,
    );
    await Promise.resolve();
  });
  const image = container.querySelector("img");
  expect(image?.getAttribute("src")).toBe("blob:broken-icon");

  await act(async () => {
    image?.dispatchEvent(new Event("error"));
  });
  expect(container.querySelector("img")).toBeNull();
  expect(container.querySelector("svg")).not.toBeNull();
  expect(revokeObjectURL).toHaveBeenCalledWith("blob:broken-icon");

  await act(async () => {
    root.unmount();
  });
  container.remove();
});

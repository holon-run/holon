// @vitest-environment happy-dom
import { act } from "react";
import { createRoot } from "react-dom/client";
import { describe, expect, it, onTestFinished, vi } from "vitest";

import "../../../i18n";
import type {
  ConnectorPackageImportInput,
  ConnectorPackageImportResult,
} from "../../../runtime/types";
import { ConnectorPackageImportModal } from "./ConnectorPackageImportModal";

const openApiDocument = JSON.stringify({
  openapi: "3.0.0",
  info: { title: "Billing API", description: "Invoices and payments" },
  servers: [{ url: "https://billing.example" }],
  paths: {
    "/invoices": {
      get: { operationId: "listInvoices", responses: { "200": { description: "ok" } } },
    },
  },
});

function importResult(
  overrides: Partial<ConnectorPackageImportResult> = {},
): ConnectorPackageImportResult {
  return {
    source: "custom",
    id: "billing",
    version: "1.0.0",
    name: "Billing API",
    summary: "Invoices and payments",
    protocol: "openapi3",
    baseUrl: "https://billing.example",
    authType: "none",
    capabilities: ["http", "openapi3"],
    files: 3,
    installedAt: "2026-12-16T12:00:00Z",
    lockError: null,
    outcome: "installed",
    ...overrides,
  };
}

interface HarnessOptions {
  onImport?: (input: ConnectorPackageImportInput) => Promise<ConnectorPackageImportResult>;
}

async function mountModal(options: HarnessOptions = {}) {
  vi.stubGlobal("IS_REACT_ACT_ENVIRONMENT", true);
  const imports: Record<string, unknown>[] = [];
  const onImport = vi.fn(async (input: ConnectorPackageImportInput) => {
    imports.push({ ...input });
    return options.onImport ? options.onImport(input) : Promise.resolve(importResult());
  });
  const onClose = vi.fn();
  const container = document.body.appendChild(document.createElement("div"));
  const root = createRoot(container);
  onTestFinished(async () => {
    await act(async () => root.unmount());
    container.remove();
  });

  await act(async () => {
    root.render(<ConnectorPackageImportModal onImport={onImport} onClose={onClose} />);
  });

  async function flush() {
    await act(async () => {
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  function inputByLabel(label: string): HTMLInputElement | HTMLTextAreaElement {
    const element = Array.from(container.querySelectorAll("label")).find((item) =>
      item.textContent?.includes(label),
    );
    expect(element, label).toBeTruthy();
    const field = element!.querySelector<HTMLInputElement | HTMLTextAreaElement>(
      "input, textarea",
    );
    expect(field, label).toBeTruthy();
    return field!;
  }

  async function setField(label: string, value: string) {
    const field = inputByLabel(label);
    await act(async () => {
      const setter = Object.getOwnPropertyDescriptor(
        field instanceof HTMLTextAreaElement
          ? HTMLTextAreaElement.prototype
          : HTMLInputElement.prototype,
        "value",
      )!.set!;
      setter.call(field, value);
      field.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  async function click(text: string) {
    const buttons = Array.from(container.querySelectorAll("button")).filter(
      (button) => button.textContent?.trim() === text,
    );
    expect(buttons, text).toHaveLength(1);
    await act(async () => {
      buttons[0].click();
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  async function submit() {
    const form = container.querySelector("form")!;
    expect(form).toBeTruthy();
    await act(async () => {
      form.dispatchEvent(new Event("submit", { bubbles: true, cancelable: true }));
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
  }

  return { container, imports, onImport, onClose, setField, click, submit, flush };
}

describe("ConnectorPackageImportModal", () => {
  it("submits a paste import with the host contract shape", async () => {
    const harness = await mountModal();
    await harness.setField("Package id", "billing");
    await harness.setField("Version", "1.0.0");
    await harness.setField("Base URL", "https://billing.example");
    await harness.setField("OpenAPI document", openApiDocument);

    await harness.submit();
    await harness.flush();

    expect(harness.onImport).toHaveBeenCalledTimes(1);
    expect(harness.imports[0]).toEqual({
      id: "billing",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "none",
      entrance: "paste",
      document: openApiDocument,
    });
    expect(harness.container.textContent).toContain("billing v1.0.0: installed");
    expect(harness.onClose).not.toHaveBeenCalled();
  });

  it("submits a URL import after switching entrances", async () => {
    const harness = await mountModal();
    await harness.click("Anonymous URL");
    await harness.setField("Package id", "billing");
    await harness.setField("Version", "1.1.0");
    await harness.setField("Base URL", "https://billing.example");
    await harness.setField("Document URL", "https://cdn.example/billing.json");

    await harness.submit();
    await harness.flush();

    expect(harness.imports[0]).toEqual({
      id: "billing",
      version: "1.1.0",
      baseUrl: "https://billing.example",
      authType: "none",
      entrance: "url",
      url: "https://cdn.example/billing.json",
    });
  });

  it("reads a browser file as the document text and sends no host path", async () => {
    const harness = await mountModal();
    await harness.click("Upload file");
    await harness.setField("Package id", "billing");
    await harness.setField("Version", "1.0.0");
    await harness.setField("Base URL", "https://billing.example");

    const fileLabel = Array.from(harness.container.querySelectorAll("label")).find((item) =>
      item.textContent?.includes("OpenAPI document file"),
    );
    expect(fileLabel).toBeTruthy();
    const fileInput = fileLabel!.querySelector<HTMLInputElement>('input[type="file"]')!;
    const file = new File([openApiDocument], "billing-openapi.json", {
      type: "application/json",
    });
    Object.defineProperty(fileInput, "files", { value: [file], configurable: true });
    await act(async () => {
      fileInput.dispatchEvent(new Event("change", { bubbles: true }));
      await new Promise((resolve) => setTimeout(resolve, 0));
    });
    await harness.flush();

    await harness.submit();
    await harness.flush();

    expect(harness.imports[0]).toEqual({
      id: "billing",
      version: "1.0.0",
      baseUrl: "https://billing.example",
      authType: "none",
      entrance: "file",
      document: openApiDocument,
    });
    expect("file" in (harness.imports[0] as Record<string, unknown>)).toBe(false);
  });

  it("blocks invalid drafts locally and never calls the host", async () => {
    const harness = await mountModal();
    await harness.setField("Package id", "Billing");
    await harness.setField("Version", "1.0");
    await harness.setField("Base URL", "http://billing.example");

    await harness.submit();

    expect(harness.onImport).not.toHaveBeenCalled();
    expect(harness.container.textContent).toContain(
      "Package id must be lowercase letters, digits, and single dashes",
    );
  });

  it("surfaces host rejections verbatim for operator repair", async () => {
    const harness = await mountModal({
      onImport: () =>
        Promise.reject(
          new Error(
            "POST /control/connector-packages/import failed with 400: external reference at '/paths/~1invoices/get/responses/200/$ref' ('other.json') is rejected",
          ),
        ),
    });
    await harness.setField("Package id", "billing");
    await harness.setField("Version", "1.0.0");
    await harness.setField("Base URL", "https://billing.example");
    await harness.setField("OpenAPI document", openApiDocument);

    await harness.submit();
    await harness.flush();

    expect(harness.container.textContent).toContain("external reference at");
    expect(harness.container.textContent).toContain("rejected");
  });

  it("reports an idempotent re-import outcome", async () => {
    const harness = await mountModal({
      onImport: () => Promise.resolve(importResult({ outcome: "already_present" })),
    });
    await harness.setField("Package id", "billing");
    await harness.setField("Version", "1.0.0");
    await harness.setField("Base URL", "https://billing.example");
    await harness.setField("OpenAPI document", openApiDocument);

    await harness.submit();
    await harness.flush();

    expect(harness.container.textContent).toContain("billing v1.0.0: already_present");
  });
});

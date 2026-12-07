import { useEffect, useMemo, useRef, useState } from "react";
import { ArrowLeft, ArrowRight, CircleCheck, Plus, Search, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ProviderLogo } from "../../../components/models/ProviderLogo";
import { Button } from "../../../components/ui/Button";
import {
  groupProvidersForCatalog,
  type ProviderCatalogCategory,
} from "../../../lib/model-presentation";
import type { RuntimeProviderSummary } from "../../../runtime/types";
import {
  CUSTOM_PROVIDER_TRANSPORTS,
  EMPTY_CUSTOM_PROVIDER_DRAFT,
  type CustomProviderDraft,
} from "../settings-helpers";

interface AddProviderModalProps {
  open: boolean;
  providers: RuntimeProviderSummary[];
  usedProviders: ReadonlySet<string>;
  customProviderDraft: CustomProviderDraft | null;
  setCustomProviderDraft: React.Dispatch<React.SetStateAction<CustomProviderDraft | null>>;
  customProviderMessage?: string;
  setCustomProviderMessage: (message: string | undefined) => void;
  runtimeConfigSaving: boolean;
  credentialStoreLoading: boolean;
  onSelectProvider: (providerId: string) => void;
  onCreateCustomProvider: () => Promise<void>;
  onClose: () => void;
}

const CATEGORY_TITLE_KEYS: Record<ProviderCatalogCategory, string> = {
  subscription: "modelUi.catalogCategorySubscription",
  vendor: "modelUi.catalogCategoryVendor",
  gateway: "modelUi.catalogCategoryGateway",
  local: "modelUi.catalogCategoryLocal",
  other: "modelUi.catalogCategoryOther",
};

const CATEGORY_HINT_KEYS: Record<ProviderCatalogCategory, string> = {
  subscription: "modelUi.catalogCategorySubscriptionHint",
  vendor: "modelUi.catalogCategoryVendorHint",
  gateway: "modelUi.catalogCategoryGatewayHint",
  local: "modelUi.catalogCategoryLocalHint",
  other: "modelUi.catalogCategoryOtherHint",
};

function sanitizeCustomId(query: string): string {
  return query
    .trim()
    .toLowerCase()
    .replace(/[^a-z0-9_-]+/g, "-")
    .replace(/^-+|-+$/g, "");
}

export function AddProviderModal({
  open,
  providers,
  usedProviders,
  customProviderDraft,
  setCustomProviderDraft,
  customProviderMessage,
  setCustomProviderMessage,
  runtimeConfigSaving,
  credentialStoreLoading,
  onSelectProvider,
  onCreateCustomProvider,
  onClose,
}: AddProviderModalProps) {
  const { t } = useTranslation();
  const [query, setQuery] = useState("");
  const [hideConnected, setHideConnected] = useState(false);
  const searchInputRef = useRef<HTMLInputElement>(null);
  const customIdInputRef = useRef<HTMLInputElement>(null);

  const isCustomMode = customProviderDraft !== null;
  const busy = runtimeConfigSaving || credentialStoreLoading;

  const hasAnyConnected = useMemo(
    () => providers.some((provider) => usedProviders.has(provider.id) || provider.configuredInConfig || (provider.credentialKind !== "none" && provider.credentialConfigured)),
    [providers, usedProviders],
  );

  const sections = useMemo(
    () =>
      groupProvidersForCatalog(providers, usedProviders, {
        query,
        hideConnected,
        defaultVariantLabel: t("modelUi.catalogStandardVariant"),
      }),
    [hideConnected, providers, query, t, usedProviders],
  );

  useEffect(() => {
    if (!open) return;
    setQuery("");
    setHideConnected(false);
    setCustomProviderMessage(undefined);
  }, [open, setCustomProviderMessage]);

  useEffect(() => {
    if (!open) return;
    const frame = requestAnimationFrame(() => {
      if (isCustomMode) customIdInputRef.current?.focus();
      else searchInputRef.current?.focus();
    });
    return () => cancelAnimationFrame(frame);
  }, [isCustomMode, open]);

  if (!open) return null;

  function openCustomForm(prefill?: string) {
    setCustomProviderMessage(undefined);
    const trimmed = prefill?.trim() ?? "";
    const isUrl = /^https?:\/\//i.test(trimmed);
    setCustomProviderDraft({
      ...EMPTY_CUSTOM_PROVIDER_DRAFT,
      id: !isUrl && trimmed ? sanitizeCustomId(trimmed) : "",
      baseUrl: isUrl ? trimmed : "",
    });
  }

  function handleClose() {
    if (busy) return;
    setCustomProviderDraft(null);
    setCustomProviderMessage(undefined);
    onClose();
  }

  return (
    <div
      className="modal-overlay provider-catalog-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={isCustomMode ? t("settings.addProvider") : t("modelUi.connectService")}
      onKeyDown={(event) => {
        if (event.key !== "Escape") return;
        event.preventDefault();
        event.stopPropagation();
        if (!isCustomMode && query.trim()) {
          setQuery("");
          searchInputRef.current?.focus();
          return;
        }
        if (isCustomMode) {
          setCustomProviderDraft(null);
          setCustomProviderMessage(undefined);
          return;
        }
        handleClose();
      }}
      onClick={(event) => {
        if (event.target === event.currentTarget) handleClose();
      }}
    >
      <div className="modal-card provider-catalog-modal">
        <div className="modal-head provider-catalog-head">
          <div>
            <strong>{isCustomMode ? t("settings.addProvider") : t("modelUi.connectService")}</strong>
            <p className="provider-catalog-subtitle">
              {isCustomMode ? t("settings.addProviderHint") : t("modelUi.catalogSubtitle")}
            </p>
          </div>
          <button
            type="button"
            className="modal-close"
            aria-label={t("common.close")}
            disabled={busy}
            onClick={handleClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        {!isCustomMode ? (
          <>
            <div className="provider-catalog-toolbar">
              <div className="provider-catalog-search-field">
                <Search size={14} className="provider-catalog-search-icon" aria-hidden="true" />
                <input
                  ref={searchInputRef}
                  type="text"
                  aria-label={t("modelUi.searchProviders")}
                  placeholder={t("modelUi.searchProviders")}
                  value={query}
                  onChange={(event) => setQuery(event.target.value)}
                />
                {query ? (
                  <button
                    type="button"
                    className="provider-catalog-search-clear"
                    aria-label={t("modelUi.clearSearch")}
                    onClick={() => {
                      setQuery("");
                      searchInputRef.current?.focus();
                    }}
                  >
                    <X size={13} aria-hidden="true" />
                  </button>
                ) : null}
              </div>
              {hasAnyConnected ? (
                <button
                  type="button"
                  className="provider-catalog-toggle"
                  aria-pressed={hideConnected}
                  onClick={() => setHideConnected((prev) => !prev)}
                >
                  {t("modelUi.catalogHideConnected")}
                </button>
              ) : null}
              <Button
                type="button"
                variant="outline"
                size="sm"
                onClick={() => openCustomForm(query)}
              >
                <Plus size={14} aria-hidden="true" />
                {t("modelUi.catalogCustomProvider")}
              </Button>
            </div>

            <div className="provider-catalog-body">
              {sections.length > 0 ? (
                sections.map((section) => (
                  <section className="provider-catalog-section" key={section.category}>
                    <div className="provider-catalog-section-head">
                      <h3>{t(CATEGORY_TITLE_KEYS[section.category])}</h3>
                      <span>{t(CATEGORY_HINT_KEYS[section.category])}</span>
                    </div>
                    <div className="provider-catalog-grid">
                      {section.entries.map((entry) => {
                        if (entry.providers.length === 1) {
                          const item = entry.providers[0];
                          const showVariantSub = item.provider.id !== entry.brandId;
                          return (
                            <button
                              key={entry.brandId}
                              type="button"
                              data-provider={item.provider.id}
                              className={`provider-catalog-card${item.connected ? " is-connected" : ""}`}
                              onClick={() => onSelectProvider(item.provider.id)}
                            >
                              <ProviderLogo providerId={item.provider.id} size="md" />
                              <span className="provider-catalog-card-info">
                                <strong>{entry.name}</strong>
                                {showVariantSub ? <small>{item.variantLabel}</small> : null}
                              </span>
                              {item.connected ? (
                                <span className="provider-catalog-connected-pill">
                                  <CircleCheck size={12} aria-hidden="true" />
                                  {t("modelUi.connected")}
                                </span>
                              ) : (
                                <ArrowRight size={14} className="provider-catalog-card-arrow" aria-hidden="true" />
                              )}
                            </button>
                          );
                        }

                        return (
                          <div
                            key={entry.brandId}
                            className={`provider-catalog-card is-multi${entry.anyConnected ? " is-connected" : ""}`}
                          >
                            <div className="provider-catalog-card-top">
                              <ProviderLogo providerId={entry.brandId} size="md" />
                              <span className="provider-catalog-card-info">
                                <strong>{entry.name}</strong>
                                <small>
                                  {t("modelUi.catalogVariantCount", { count: entry.providers.length })}
                                </small>
                              </span>
                            </div>
                            <div className="provider-catalog-variants">
                              {entry.providers.map((item) => (
                                <button
                                  key={item.provider.id}
                                  type="button"
                                  data-provider={item.provider.id}
                                  className={`provider-variant-chip${item.connected ? " is-connected" : ""}`}
                                  onClick={() => onSelectProvider(item.provider.id)}
                                >
                                  {item.connected ? <CircleCheck size={11} aria-hidden="true" /> : null}
                                  <span>{item.variantLabel}</span>
                                </button>
                              ))}
                            </div>
                          </div>
                        );
                      })}
                    </div>
                  </section>
                ))
              ) : (
                <div className="provider-catalog-empty">
                  <p>
                    {query.trim()
                      ? t("modelUi.catalogNoMatchQuery", { query: query.trim() })
                      : t("modelUi.catalogAllConnected")}
                  </p>
                  <div className="provider-catalog-empty-actions">
                    {hideConnected ? (
                      <Button type="button" variant="outline" size="sm" onClick={() => setHideConnected(false)}>
                        {t("modelUi.catalogShowConnected")}
                      </Button>
                    ) : null}
                    <Button type="button" variant="accent" size="sm" onClick={() => openCustomForm(query)}>
                      <Plus size={14} aria-hidden="true" />
                      {t("modelUi.catalogAddCustomFallback")}
                    </Button>
                  </div>
                </div>
              )}
            </div>
          </>
        ) : (
          <div className="provider-catalog-custom-wrap">
            <button
              type="button"
              className="model-browser-more provider-catalog-back"
              disabled={busy}
              onClick={() => {
                setCustomProviderDraft(null);
                setCustomProviderMessage(undefined);
              }}
            >
              <ArrowLeft size={14} aria-hidden="true" />
              {t("modelUi.catalogBackToList")}
            </button>

            <form
              className="settings-provider-editor provider-catalog-custom-form"
              onSubmit={(event) => {
                event.preventDefault();
                void onCreateCustomProvider();
              }}
            >
              <div className="settings-form-row">
                <label>
                  <span>{t("settings.providerId")}</span>
                  <input
                    ref={customIdInputRef}
                    value={customProviderDraft.id}
                    placeholder="my-gateway"
                    onChange={(event) =>
                      setCustomProviderDraft((prev) =>
                        prev ? { ...prev, id: event.target.value } : prev,
                      )
                    }
                  />
                </label>
                <label>
                  <span>{t("settings.transportLabel")}</span>
                  <select
                    value={customProviderDraft.transport}
                    onChange={(event) =>
                      setCustomProviderDraft((prev) =>
                        prev
                          ? { ...prev, transport: event.target.value as CustomProviderDraft["transport"] }
                          : prev,
                      )
                    }
                  >
                    {CUSTOM_PROVIDER_TRANSPORTS.map((transport) => (
                      <option key={transport} value={transport}>
                        {transport}
                      </option>
                    ))}
                  </select>
                </label>
              </div>
              <div className="settings-form-row">
                <label>
                  <span>{t("settings.baseUrl")}</span>
                  <input
                    value={customProviderDraft.baseUrl}
                    placeholder="https://gateway.example/v1"
                    onChange={(event) =>
                      setCustomProviderDraft((prev) =>
                        prev ? { ...prev, baseUrl: event.target.value } : prev,
                      )
                    }
                  />
                </label>
                <label>
                  <span>{t("settings.apiKeyLabel")}</span>
                  <input
                    type="password"
                    autoComplete="new-password"
                    placeholder={t("settings.pasteApiKeyProfile")}
                    value={customProviderDraft.apiKey}
                    onChange={(event) =>
                      setCustomProviderDraft((prev) =>
                        prev ? { ...prev, apiKey: event.target.value } : prev,
                      )
                    }
                  />
                </label>
              </div>
              <div className="settings-form-row">
                <label>
                  <span>{t("settings.discoveryKind")}</span>
                  <select
                    value={customProviderDraft.discoveryKind}
                    onChange={(event) => {
                      const discoveryKind = event.target.value as CustomProviderDraft["discoveryKind"];
                      setCustomProviderDraft((prev) =>
                        prev
                          ? {
                              ...prev,
                              discoveryKind,
                              discoveryPath: discoveryKind === "disabled" ? "" : prev.discoveryPath,
                            }
                          : prev,
                      );
                    }}
                  >
                    <option value="openai_models">{t("settings.discoveryKindOpenAiModels")}</option>
                    <option value="disabled">{t("settings.discoveryKindDisabled")}</option>
                  </select>
                </label>
                <label>
                  <span>{t("settings.discoveryPath")}</span>
                  <input
                    value={customProviderDraft.discoveryPath}
                    placeholder="/v1/models"
                    disabled={customProviderDraft.discoveryKind === "disabled"}
                    onChange={(event) =>
                      setCustomProviderDraft((prev) =>
                        prev ? { ...prev, discoveryPath: event.target.value } : prev,
                      )
                    }
                  />
                </label>
              </div>
              {customProviderMessage ? (
                <span className="settings-save-message">{customProviderMessage}</span>
              ) : null}
              <div className="settings-actions">
                <Button type="submit" variant="accent" disabled={busy}>
                  {t("settings.createProvider")}
                </Button>
                <Button
                  type="button"
                  variant="outline"
                  disabled={busy}
                  onClick={() => {
                    setCustomProviderDraft(null);
                    setCustomProviderMessage(undefined);
                  }}
                >
                  {t("common.cancel")}
                </Button>
              </div>
            </form>
          </div>
        )}
      </div>
    </div>
  );
}

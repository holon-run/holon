import { useEffect, useMemo, useRef } from "react";
import { AlertCircle, ArrowLeft, ArrowRight, CircleCheck, Plus, RefreshCw, Search, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { ModelList } from "../../../components/models/ModelList";
import { ProviderLogo } from "../../../components/models/ProviderLogo";
import { Button } from "../../../components/ui/Button";
import { Card } from "../../../components/ui/Card";
import { StatusChip } from "../../../components/ui/StatusChip";
import {
  isBuiltinProviderId,
  providerHasConfiguredCredential,
  providerIsConnected,
  providerMatchesSearch,
  providerPresentation,
} from "../../../lib/model-presentation";
import type {
  CodexDeviceLoginState,
  RuntimeConfigState,
  RuntimeModelCatalog,
  RuntimeProviderSummary,
} from "../../../runtime/types";
import {
  isProviderKeyCredential,
  providerCredentialReady,
  type CustomProviderDraft,
  type ProviderDraft,
} from "../settings-helpers";
import { AddProviderModal } from "./AddProviderModal";

const TRANSPORT_LABELS: Record<string, string> = {
  anthropic_messages: "Anthropic Messages",
  openai_responses: "OpenAI Responses",
  openai_chat_completions: "OpenAI Chat Completions",
  openai_codex_responses: "OpenAI Codex Responses",
  gemini_generate_content: "Gemini GenerateContent",
  ai_evaluation_model: "AI Evaluation (Decision)",
};

function formatTransportLabel(transport: string): string {
  return TRANSPORT_LABELS[transport] ?? transport;
}

type Surface = NonNullable<RuntimeConfigState["surface"]>;

interface ModelProvidersSectionProps {
  surface?: Surface;
  configFilePath?: string;
  modelCatalog: RuntimeModelCatalog;
  modelCatalogLoading: boolean;
  onRefreshModels: () => Promise<void>;
  modelDefault: string;
  sortedProviders: RuntimeProviderSummary[];
  usedProviders: ReadonlySet<string>;
  providersWithModels: ReadonlySet<string>;
  providerSearch: string;
  setProviderSearch: (value: string) => void;
  providerCatalogOpen: boolean;
  setProviderCatalogOpen: (open: boolean) => void;
  editingProvider: string | null;
  setEditingProvider: (providerId: string | null) => void;
  customProviderDraft: CustomProviderDraft | null;
  setCustomProviderDraft: React.Dispatch<React.SetStateAction<CustomProviderDraft | null>>;
  customProviderMessage?: string;
  setCustomProviderMessage: (message: string | undefined) => void;
  providerDrafts: Record<string, ProviderDraft>;
  apiKeyDrafts: Record<string, string>;
  setApiKeyDrafts: React.Dispatch<React.SetStateAction<Record<string, string>>>;
  credentialMessages: Record<string, string>;
  providerSaveMessage?: string;
  runtimeConfigLoading: boolean;
  runtimeConfigSaving: boolean;
  credentialStoreLoading: boolean;
  codexDeviceLogin: CodexDeviceLoginState;
  onSetDeviceLoginProviderId: (providerId: string | null) => void;
  onStartCodexDeviceLogin: (providerId?: string) => Promise<void>;
  onClearCodexDeviceLogin: () => void;
  isCredentialProfileConfigured: (profile: string) => boolean;
  onUpdateProviderDraft: (providerId: string, patch: Partial<ProviderDraft>) => void;
  onSaveProviderConfig: (providerId: string) => Promise<void>;
  onRemoveProviderConfig: (providerId: string) => Promise<void>;
  onRemoveApiKey: (providerId: string, profile: string) => Promise<void>;
  onCreateCustomProvider: () => Promise<void>;
  onSelectAsDefaultModel: (routeRef: string) => Promise<void>;
}

export function ModelProvidersSection({
  surface,
  configFilePath,
  modelCatalog,
  modelCatalogLoading,
  onRefreshModels,
  modelDefault,
  sortedProviders,
  usedProviders,
  providersWithModels,
  providerSearch,
  setProviderSearch,
  providerCatalogOpen,
  setProviderCatalogOpen,
  editingProvider,
  setEditingProvider,
  customProviderDraft,
  setCustomProviderDraft,
  customProviderMessage,
  setCustomProviderMessage,
  providerDrafts,
  apiKeyDrafts,
  setApiKeyDrafts,
  credentialMessages,
  providerSaveMessage,
  runtimeConfigLoading,
  runtimeConfigSaving,
  credentialStoreLoading,
  codexDeviceLogin,
  onSetDeviceLoginProviderId,
  onStartCodexDeviceLogin,
  onClearCodexDeviceLogin,
  isCredentialProfileConfigured,
  onUpdateProviderDraft,
  onSaveProviderConfig,
  onRemoveProviderConfig,
  onRemoveApiKey,
  onCreateCustomProvider,
  onSelectAsDefaultModel,
}: ModelProvidersSectionProps) {
  const { t } = useTranslation();
  const providerDirectoryRef = useRef<HTMLDivElement>(null);
  const providerBackRef = useRef<HTMLButtonElement>(null);
  const lastProviderRef = useRef<string | null>(null);

  const connectedProviders = useMemo(
    () =>
      sortedProviders
        .filter((provider) => providerIsConnected(provider, usedProviders))
        .sort((a, b) => {
          const readyA =
            providerHasConfiguredCredential(a)
            || (a.credentialKind === "none" && a.configuredInConfig);
          const readyB =
            providerHasConfiguredCredential(b)
            || (b.credentialKind === "none" && b.configuredInConfig);
          const readyDiff = Number(readyB) - Number(readyA);
          return readyDiff || providerPresentation(a.id).label.localeCompare(providerPresentation(b.id).label);
        }),
    [sortedProviders, usedProviders],
  );

  const visibleProviders = useMemo(
    () => connectedProviders.filter((provider) => providerMatchesSearch(provider, providerSearch)),
    [connectedProviders, providerSearch],
  );

  const showConnectedSearch = connectedProviders.length > 4 || providerSearch.trim().length > 0;

  useEffect(() => {
    if (editingProvider) {
      providerBackRef.current?.focus();
    } else if (!providerCatalogOpen && lastProviderRef.current) {
      const row = Array.from(
        providerDirectoryRef.current?.querySelectorAll<HTMLButtonElement>("button[data-provider]") ?? [],
      ).find((button) => button.dataset.provider === lastProviderRef.current);
      row?.focus();
    }
  }, [editingProvider, providerCatalogOpen]);

  function openCatalog() {
    setCustomProviderDraft(null);
    setCustomProviderMessage(undefined);
    setProviderCatalogOpen(true);
  }

  function handleSelectFromCatalog(providerId: string) {
    lastProviderRef.current = providerId;
    setProviderCatalogOpen(false);
    setCustomProviderDraft(null);
    setCustomProviderMessage(undefined);
    setEditingProvider(providerId);
  }

  return (
    <div className="settings-section-stack">
      <Card className="settings-card model-services-card">
        {editingProvider === null ? (
          <div className="settings-card-head">
            <div>
              <span className="eyebrow">{t("settings.modelsProvidersLabel")}</span>
              <div className="provider-heading-row">
                <h2>{t("settings.modelProviders")}</h2>
                {surface && connectedProviders.length > 0 ? (
                  <span className="provider-heading-count">
                    {t("modelUi.connectedServicesCount", { count: connectedProviders.length })}
                  </span>
                ) : null}
              </div>
            </div>
            {surface && connectedProviders.length > 0 ? (
              <Button
                type="button"
                variant="accent"
                onClick={openCatalog}
              >
                <Plus size={15} aria-hidden="true" />
                {t("modelUi.connectService")}
              </Button>
            ) : null}
          </div>
        ) : null}

        {!surface ? (
          <div className="settings-callout">
            <strong>{t("settings.providerConfigUnavailable")}</strong>
            <span>{t("settings.connectLiveModelCreds")}</span>
          </div>
        ) : (
          <div className="settings-provider-list">
            {editingProvider === null ? (
              <div ref={providerDirectoryRef} className="provider-directory">
                {showConnectedSearch ? (
                  <div className="provider-directory-toolbar">
                    <div className="provider-directory-search-field">
                      <Search size={14} className="provider-directory-search-icon" aria-hidden="true" />
                      <input
                        aria-label={t("modelUi.searchConnectedProviders")}
                        placeholder={t("modelUi.searchConnectedProviders")}
                        value={providerSearch}
                        onChange={(event) => setProviderSearch(event.target.value)}
                      />
                      {providerSearch ? (
                        <button
                          type="button"
                          className="provider-directory-search-clear"
                          aria-label={t("modelUi.clearSearch")}
                          onClick={() => setProviderSearch("")}
                        >
                          <X size={13} aria-hidden="true" />
                        </button>
                      ) : null}
                    </div>
                  </div>
                ) : null}

                {visibleProviders.map((provider) => {
                  const name = providerPresentation(provider.id);
                  const count = modelCatalog.options.filter(
                    (model) => model.routeProvider === provider.id && model.available,
                  ).length;
                  const isCustom = !isBuiltinProviderId(provider.id);
                  const showBaseUrl = isCustom || provider.credentialKind === "none";
                  const sourceNote = isCustom
                    ? t("settings.providerSourceCustom")
                    : provider.configuredInConfig
                      ? t("settings.providerSourceConfig")
                      : provider.credentialSource === "env" && provider.credentialConfigured
                        ? t("settings.providerSourceEnv")
                        : "";
                  const metaParts = [
                    name.plan || (name.name !== provider.id ? provider.id : ""),
                    showBaseUrl ? provider.baseUrl : "",
                    sourceNote,
                  ].filter(Boolean);
                  const isReady =
                    providerHasConfiguredCredential(provider)
                    || (provider.credentialKind === "none" && provider.configuredInConfig);
                  return (
                    <button
                      key={provider.id}
                      type="button"
                      className={`provider-directory-row${isReady ? " is-configured" : " is-warning"}`}
                      data-provider={provider.id}
                      onClick={() => {
                        lastProviderRef.current = provider.id;
                        setEditingProvider(provider.id);
                      }}
                    >
                      <ProviderLogo providerId={provider.id} size="md" />
                      <span className="provider-directory-identity">
                        <strong>{name.name}</strong>
                        {metaParts.length > 0 ? <small>{metaParts.join(" · ")}</small> : null}
                      </span>
                      <span className="provider-directory-status">
                        <span
                          className={`provider-directory-status-line${isReady ? " is-configured" : " is-warning"}`}
                        >
                          {isReady ? (
                            <CircleCheck size={13} aria-hidden="true" />
                          ) : (
                            <AlertCircle size={13} aria-hidden="true" />
                          )}
                          {t(
                            provider.credentialKind === "none"
                              ? "modelUi.noAuth"
                              : provider.credentialConfigured
                                ? "modelUi.credentialsPresent"
                                : "modelUi.credentialsMissing",
                          )}
                        </span>
                        <small>{t("modelUi.modelCount", { count })}</small>
                      </span>
                      <ArrowRight size={16} className="provider-directory-chevron" aria-hidden="true" />
                    </button>
                  );
                })}

                {connectedProviders.length === 0 ? (
                  <div className="provider-empty-state">
                    <strong>{t("modelUi.noConnectedProvidersTitle")}</strong>
                    <p>{t("modelUi.noConnectedProvidersHint")}</p>
                    <Button type="button" variant="accent" onClick={openCatalog}>
                      <Plus size={15} aria-hidden="true" />
                      {t("modelUi.connectService")}
                    </Button>
                  </div>
                ) : !visibleProviders.length ? (
                  <div className="settings-callout">
                    <span>{t("modelUi.noProviders")}</span>
                    <div className="settings-actions">
                      <Button type="button" variant="outline" size="sm" onClick={() => setProviderSearch("")}>
                        {t("modelUi.clearSearch")}
                      </Button>
                      <Button type="button" variant="secondary" size="sm" onClick={openCatalog}>
                        <Plus size={14} aria-hidden="true" />
                        {t("modelUi.connectService")}
                      </Button>
                    </div>
                  </div>
                ) : null}

                {connectedProviders.length > 0 ? (
                  <p className="settings-hint">{t("modelUi.credentialHint")}</p>
                ) : null}
              </div>
            ) : (
              <div className="settings-provider-back-bar">
                <button
                  ref={providerBackRef}
                  type="button"
                  className="model-browser-more provider-back"
                  onClick={() => setEditingProvider(null)}
                >
                  <ArrowLeft size={15} aria-hidden="true" />
                  {t("modelUi.backServices")}
                </button>
                <Button
                  type="button"
                  variant="outline"
                  size="sm"
                  onClick={openCatalog}
                >
                  <Plus size={14} aria-hidden="true" />
                  {t("modelUi.connectService")}
                </Button>
              </div>
            )}

            {customProviderMessage && !providerCatalogOpen ? (
              <span className="settings-save-message">{customProviderMessage}</span>
            ) : null}

            {sortedProviders
              .filter((provider) => provider.id === editingProvider)
              .map((provider) => {
                const draft = providerDrafts[provider.id];
                if (!draft) return null;
                const effectiveProfile = draft.credentialProfile?.trim() || `${provider.id}:default`;
                const authMode = draft.credentialKind === "oauth" ? "oauth" : "api_key";
                const credentialReady = providerCredentialReady(provider);
                const isCustom = !isBuiltinProviderId(provider.id);
                const profileKeyStored = isCredentialProfileConfigured(effectiveProfile);
                const usingEnvAuth =
                  draft.credentialSource === "env" && Boolean(draft.credentialEnv?.trim());
                const providerModels = modelCatalog.options.filter(
                  (model) => model.routeProvider === provider.id,
                );
                const selectableModelCount = providerModels.filter((model) => model.available).length;
                const statusLabel =
                  draft.credentialKind === "none"
                    ? t("modelUi.noAuth")
                    : credentialReady
                      ? draft.credentialKind === "oauth"
                        ? t("settings.connectedViaOAuth")
                        : usingEnvAuth
                          ? t("settings.providerEnvReady")
                          : t("modelUi.credentialsPresent")
                      : t("modelUi.credentialsMissing");
                const statusTone =
                  draft.credentialKind === "none"
                    ? "idle"
                    : credentialReady
                      ? "success"
                      : "waiting";
                const credentialFeedback = credentialMessages[provider.id];
                const isFeedbackError =
                  credentialFeedback === t("settings.failedSaveKey")
                  || credentialFeedback === t("settings.failedRemoveKey");

                return (
                  <div className="settings-provider-detail" key={provider.id}>
                    <form
                      id="setup-provider-editor"
                      className="settings-provider-editor"
                      onSubmit={(event) => {
                        event.preventDefault();
                        void onSaveProviderConfig(provider.id);
                      }}
                    >
                      <header className="settings-provider-detail-head">
                        <div className="settings-provider-detail-brand">
                          <ProviderLogo providerId={provider.id} size="lg" />
                          <div className="settings-provider-detail-title">
                            <h2>{providerPresentation(provider.id).label}</h2>
                            <div className="settings-provider-meta-pills">
                              <code>{provider.id}</code>
                              <span>{formatTransportLabel(provider.transport)}</span>
                              <span>
                                {isCustom
                                  ? t("settings.providerSourceCustom")
                                  : provider.configuredInConfig
                                    ? t("settings.providerSourceConfig")
                                    : t("settings.builtinDefaults")}
                              </span>
                            </div>
                          </div>
                        </div>
                        <StatusChip tone={statusTone}>{statusLabel}</StatusChip>
                      </header>

                      {credentialReady && !providersWithModels.has(provider.id) ? (
                        <p className="settings-provider-hint">{t("settings.noModelsForProvider")}</p>
                      ) : null}

                      {draft.credentialKind === "none" ? (
                        <p className="settings-hint">{t("settings.noCredentialsRequired")}</p>
                      ) : null}

                      {draft.apiKeySupported && draft.oauthSupported ? (
                        <div className="settings-form-row">
                          <label>
                            <span>{t("settings.authMode")}</span>
                            <select
                              value={authMode}
                              onChange={(event) => {
                                const nextMode = event.target.value;
                                if (nextMode === "oauth") {
                                  onUpdateProviderDraft(provider.id, {
                                    credentialKind: "oauth",
                                    credentialSource: "credential_profile",
                                    credentialProfile: draft.credentialProfile?.trim() || provider.id,
                                    credentialEnv: "",
                                    credentialExternal: "",
                                  });
                                  return;
                                }
                                onUpdateProviderDraft(provider.id, {
                                  credentialKind: "api_key",
                                  credentialSource: "credential_profile",
                                  credentialProfile: draft.credentialProfile?.trim() || `${provider.id}:default`,
                                  credentialEnv: "",
                                  credentialExternal: "",
                                });
                              }}
                            >
                              <option value="api_key">{t("settings.authModeApiKey")}</option>
                              <option value="oauth">{t("settings.authModeOAuth")}</option>
                            </select>
                          </label>
                        </div>
                      ) : null}

                      {isProviderKeyCredential(draft.credentialKind) ? (
                        <div className="settings-api-key-section">
                          <div className="settings-credential-source-bar">
                            <span>
                              {profileKeyStored
                                ? t("settings.credentialStoredInProfile", { profile: effectiveProfile })
                                : usingEnvAuth
                                  ? provider.credentialConfigured
                                    ? t("settings.credentialUsingEnvReady", { env: draft.credentialEnv })
                                    : t("settings.credentialUsingEnvMissing", { env: draft.credentialEnv })
                                  : t("settings.credentialWillSaveToProfile", { profile: effectiveProfile })}
                            </span>
                          </div>
                          <label>
                            <span>{t("settings.apiKeyLabel")}</span>
                            <input
                              type="password"
                              placeholder={
                                profileKeyStored
                                  ? t("settings.replaceApiKeyPlaceholder")
                                  : t("settings.pasteApiKeyProfile")
                              }
                              value={apiKeyDrafts[provider.id] ?? ""}
                              onChange={(event) =>
                                setApiKeyDrafts((prev) => ({ ...prev, [provider.id]: event.target.value }))
                              }
                            />
                          </label>
                        </div>
                      ) : null}

                      {draft.credentialKind === "oauth" ? (
                        <div className="settings-device-login-section">
                          <div className="settings-credential-source-bar">
                            <span>
                              {provider.credentialConfigured
                                ? t("settings.oauthConnectedHint", {
                                    profile: draft.credentialProfile || provider.id,
                                  })
                                : t("settings.oauthLoginHint")}
                            </span>
                            {(codexDeviceLogin.status === "idle" || codexDeviceLogin.status === "failed") ? (
                              <Button
                                type="button"
                                variant={provider.credentialConfigured ? "outline" : "secondary"}
                                disabled={credentialStoreLoading}
                                onClick={() => {
                                  onSetDeviceLoginProviderId(provider.id);
                                  void onStartCodexDeviceLogin(provider.id);
                                }}
                              >
                                {provider.credentialConfigured ? t("settings.reLogin") : t("settings.loginDeviceFlow")}
                              </Button>
                            ) : null}
                          </div>
                          {codexDeviceLogin.status === "failed" ? (
                            <div className="settings-device-login-error">{codexDeviceLogin.error}</div>
                          ) : null}
                          {codexDeviceLogin.status === "starting" ? (
                            <p className="settings-hint">{t("settings.startingDeviceLogin")}</p>
                          ) : null}
                          {codexDeviceLogin.status === "waiting" ? (
                            <div className="settings-device-login-panel">
                              <div className="settings-actions">
                                <Button
                                  type="button"
                                  variant="secondary"
                                  onClick={() =>
                                    window.open(codexDeviceLogin.verificationUrl, "_blank", "noopener,noreferrer")
                                  }
                                >
                                  {t("settings.openDeviceLoginPage")} <ArrowRight size={14} />
                                </Button>
                                <Button type="button" variant="outline" onClick={onClearCodexDeviceLogin}>
                                  {t("common.cancel")}
                                </Button>
                              </div>
                              <p className="settings-hint">{t("settings.enterDeviceCode")}</p>
                              <div className="settings-device-login-code">{codexDeviceLogin.userCode}</div>
                              <p className="settings-muted">{t("settings.waitingForAuthorization")}</p>
                            </div>
                          ) : null}
                          {codexDeviceLogin.status === "completed" ? (
                            <div className="settings-device-login-panel">
                              <div className="settings-device-login-header" role="status">
                                <StatusChip tone="success">{t("settings.loginSuccessful")}</StatusChip>
                                <Button type="button" variant="outline" onClick={onClearCodexDeviceLogin}>
                                  {t("common.dismiss")}
                                </Button>
                              </div>
                            </div>
                          ) : null}
                        </div>
                      ) : null}

                      {draft.credentialKind !== "none"
                        && !isProviderKeyCredential(draft.credentialKind)
                        && draft.credentialKind !== "oauth" ? (
                        <p className="settings-hint">
                          {t("settings.thisProviderUses")}
                          <code>{draft.credentialKind}</code>
                          {t("settings.authVia")}
                          <code>{draft.credentialSource}</code>
                          {t("settings.configureIn")}
                          <code>{configFilePath ?? "config.json"}</code>.
                        </p>
                      ) : null}

                      <details
                        className="settings-advanced"
                        open={draft.credentialKind === "none" || isCustom || undefined}
                      >
                        <summary>{t("settings.providerAdvancedSummary")}</summary>
                        <div className="settings-advanced-body">
                          <div className="settings-form-row">
                            <label>
                              <span>{t("settings.baseUrl")}</span>
                              <input
                                value={draft.baseUrl}
                                onChange={(event) =>
                                  onUpdateProviderDraft(provider.id, { baseUrl: event.target.value })
                                }
                              />
                            </label>
                            <label>
                              <span>
                                {t("settings.transportLabel")}{" "}
                                <small className="settings-muted">{t("settings.readOnlySuffix")}</small>
                              </span>
                              <input value={provider.transport} readOnly disabled />
                            </label>
                          </div>
                          <div className="settings-form-row">
                            <label>
                              <span>{t("settings.discoveryKind")}</span>
                              <select
                                value={draft.discoveryKind}
                                onChange={(event) => {
                                  const nextKind = event.target.value;
                                  onUpdateProviderDraft(
                                    provider.id,
                                    nextKind === "openai_models"
                                      ? { discoveryKind: nextKind }
                                      : { discoveryKind: nextKind, discoveryPath: "", discoveryDecoder: "" },
                                  );
                                }}
                              >
                                <option value="">{t("settings.discoveryKindDefault")}</option>
                                <option value="openai_models">{t("settings.discoveryKindOpenAiModels")}</option>
                                <option value="disabled">{t("settings.discoveryKindDisabled")}</option>
                              </select>
                            </label>
                            {draft.discoveryKind === "openai_models" ? (
                              <>
                                <label>
                                  <span>{t("settings.discoveryPath")}</span>
                                  <input
                                    value={draft.discoveryPath}
                                    placeholder="/v1/models"
                                    onChange={(event) =>
                                      onUpdateProviderDraft(provider.id, { discoveryPath: event.target.value })
                                    }
                                  />
                                </label>
                                <label>
                                  <span>{t("settings.discoveryDecoder")}</span>
                                  <select
                                    value={draft.discoveryDecoder}
                                    onChange={(event) =>
                                      onUpdateProviderDraft(provider.id, { discoveryDecoder: event.target.value })
                                    }
                                  >
                                    <option value="">{t("settings.discoveryDecoderDefault")}</option>
                                    <option value="openai_compatible">openai_compatible</option>
                                    <option value="magpie">magpie</option>
                                    <option value="aiapi_network">aiapi_network</option>
                                    <option value="martllm">martllm</option>
                                    <option value="hugging_face">hugging_face</option>
                                    <option value="kilo">kilo</option>
                                    <option value="arcee">arcee</option>
                                    <option value="near_ai">near_ai</option>
                                    <option value="open_code_go">open_code_go</option>
                                    <option value="open_router">open_router</option>
                                    <option value="synthetic">synthetic</option>
                                    <option value="tencent_token_hub">tencent_token_hub</option>
                                    <option value="trusted_router">trusted_router</option>
                                    <option value="venice">venice</option>
                                    <option value="vercel_ai_gateway">vercel_ai_gateway</option>
                                  </select>
                                </label>
                              </>
                            ) : null}
                          </div>
                        </div>
                      </details>

                      <div className="settings-provider-actions-bar">
                        <div className="settings-actions">
                          <Button type="submit" disabled={runtimeConfigSaving || runtimeConfigLoading}>
                            {runtimeConfigSaving
                              ? t("settings.saving")
                              : t("settings.saveProvider", { name: provider.id })}
                          </Button>
                          {credentialFeedback ? (
                            <span className={`settings-save-message${isFeedbackError ? " settings-error" : ""}`}>
                              {credentialFeedback}
                            </span>
                          ) : providerSaveMessage ? (
                            <span className="settings-save-message">{providerSaveMessage}</span>
                          ) : null}
                        </div>
                        <div className="settings-actions">
                          {isProviderKeyCredential(draft.credentialKind) && profileKeyStored ? (
                            <Button
                              type="button"
                              variant="outline"
                              onClick={() => void onRemoveApiKey(provider.id, effectiveProfile)}
                            >
                              {t("settings.removeKey")}
                            </Button>
                          ) : null}
                          {provider.configuredInConfig ? (
                            <Button
                              type="button"
                              variant="outline"
                              disabled={runtimeConfigSaving || runtimeConfigLoading}
                              title={t("settings.removeConfigHint")}
                              onClick={() => void onRemoveProviderConfig(provider.id)}
                            >
                              {t("settings.removeConfig")}
                            </Button>
                          ) : null}
                        </div>
                      </div>
                    </form>

                    <section className="settings-provider-models-panel">
                      <div className="settings-provider-models-head">
                        <div>
                          <h3>{t("modelUi.providerModels")}</h3>
                          <p className="settings-hint">
                            {providerModels.length > 0
                              ? t("settings.providerModelsImmediateHint")
                              : t("settings.noModelsForProvider")}
                          </p>
                        </div>
                        <div className="settings-actions">
                          <span className="settings-muted">
                            {t("modelUi.modelCount", { count: selectableModelCount })}
                          </span>
                          <Button
                            type="button"
                            variant="outline"
                            size="sm"
                            disabled={modelCatalogLoading}
                            onClick={() => void onRefreshModels()}
                          >
                            <RefreshCw size={13} />
                            {modelCatalogLoading ? t("settings.refreshing") : t("agentPage.refreshModelList")}
                          </Button>
                        </div>
                      </div>
                      {providerModels.length > 0 ? (
                        <ModelList
                          options={providerModels}
                          value={
                            providerModels.some((model) => model.routeRef === modelDefault)
                              ? modelDefault
                              : undefined
                          }
                          onSelect={(model) => {
                            void onSelectAsDefaultModel(model.routeRef);
                          }}
                        />
                      ) : null}
                    </section>
                  </div>
                );
              })}
          </div>
        )}
      </Card>

      {surface ? (
        <AddProviderModal
          open={providerCatalogOpen}
          providers={sortedProviders}
          usedProviders={usedProviders}
          customProviderDraft={customProviderDraft}
          setCustomProviderDraft={setCustomProviderDraft}
          customProviderMessage={customProviderMessage}
          setCustomProviderMessage={setCustomProviderMessage}
          runtimeConfigSaving={runtimeConfigSaving}
          credentialStoreLoading={credentialStoreLoading}
          onSelectProvider={handleSelectFromCatalog}
          onCreateCustomProvider={onCreateCustomProvider}
          onClose={() => setProviderCatalogOpen(false)}
        />
      ) : null}
    </div>
  );
}

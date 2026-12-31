import { useCallback, useEffect, useMemo, useRef, useState, type FormEvent } from "react";
import { PackageHttpMapping } from "./PackageHttpMapping";
import { ArrowRight, Check, Copy, KeyRound, X } from "lucide-react";
import { useTranslation } from "react-i18next";

import { Badge } from "../../../components/ui/Badge";
import { Button } from "../../../components/ui/Button";
import { createRuntimeClient } from "../../../runtime/client";
import type {
  ConnectorDefinitionConfig,
  CredentialMutationResult,
  CredentialStoreState,
  InstalledConnectorPackage,
  RuntimeConnection,
  SetCredentialOptions,
} from "../../../runtime/types";
import {
  buildMcpPackageInstanceDefinition,
  buildPackageInstanceDefinition,
  compatibleHttpProfiles,
  compatibleMcpProfiles,
  defaultPackageInstanceId,
  initialMcpConfigValues,
  isAnonymousPackageAuth,
  isGraphqlPackage,
  isJsonrpcPackage,
  isMcpStdioPackage,
  isRemoteMcpPackage,
  isSupportedPackageAuth,
  packageBranchKind,
  packageCredentialFields,
  packageRequiresBearerAuth,
  UNSUPPORTED_PACKAGE_AUTH_ERROR,
} from "./connector-package-helpers";

interface ExistingPackageInstance {
  connectorId: string;
  description?: string | null;
  credentialProfile?: string | null;
  config?: Record<string, string>;
}

interface ConnectorPackageConfigureModalProps {
  connection?: RuntimeConnection;
  pkg: InstalledConnectorPackage;
  existingConnectorIds: string[];
  existingInstance?: ExistingPackageInstance;
  credentialStore: CredentialStoreState;
  saving: boolean;
  onSave: (connectorId: string, definition: ConnectorDefinitionConfig) => Promise<void>;
  onCreateCredential: (
    profile: string,
    kind: string,
    material: string,
    options?: SetCredentialOptions,
  ) => Promise<CredentialMutationResult | undefined>;
  onRefreshCredentials?: () => Promise<void>;
  onOpenCredentials: () => void;
  onClose: () => void;
}

type OAuthDeviceLoginState =
  | { status: "idle" }
  | { status: "starting"; profile: string }
  | {
      status: "waiting";
      profile: string;
      jobId: string;
      verificationUri: string;
      verificationUriComplete?: string;
      userCode: string;
      interval: number;
      expiresAt: string;
      notice?: string;
    }
  | { status: "completed"; profile: string }
  | { status: "cancelled"; profile: string; message: string }
  | { status: "denied"; profile: string; error: string }
  | { status: "expired"; profile: string; error: string }
  | { status: "failed"; profile: string; error: string };

type OAuthAuthCodeCapabilityState =
  | { status: "idle" }
  | { status: "checking" }
  | {
      status: "supported";
      redirectUri: string;
      issuer?: string | null;
      scopesSupported?: string[];
    }
  | {
      status: "callback_unavailable";
      callbackBaseUrlIsLoopback: boolean;
      unavailableCode?: string | null;
      unavailableReason?: string | null;
    }
  | { status: "unsupported" };

type OAuthAuthCodeLoginState =
  | { status: "idle" }
  | { status: "starting"; profile: string }
  | {
      status: "waiting";
      profile: string;
      sessionId: string;
      authorizationUrl: string;
      redirectUri: string;
      expiresAt: string;
      error?: string;
    }
  | {
      status: "completing";
      profile: string;
      sessionId: string;
      authorizationUrl: string;
      redirectUri: string;
      expiresAt: string;
    }
  | { status: "completed"; profile: string }
  | { status: "expired"; profile: string; error: string }
  | { status: "denied"; profile: string; error: string }
  | { status: "failed"; profile: string; error: string };

interface ActiveDeviceLoginSession {
  jobId: string;
  profile: string;
  pollIntervalMs: number;
}

function safeVerificationUrl(raw: string | undefined): string | null {
  if (!raw) return null;
  try {
    const parsed = new URL(raw);
    return parsed.protocol === "https:" || parsed.protocol === "http:" ? parsed.toString() : null;
  } catch {
    return null;
  }
}

/**
 * Register or update a connector instance for an installed catalog package
 * (OpenAPI or MCP stdio). This is a separate, explicit step after install and
 * before launch approval / agent binding; it never grants tool permissions or
 * enables MCP launch by itself.
 */
export function ConnectorPackageConfigureModal({
  connection,
  pkg,
  existingConnectorIds,
  existingInstance,
  credentialStore,
  saving,
  onSave,
  onCreateCredential,
  onRefreshCredentials,
  onOpenCredentials,
  onClose,
}: ConnectorPackageConfigureModalProps) {
  const { t } = useTranslation();
  const client = useMemo(
    () => (connection ? createRuntimeClient(connection) : null),
    [connection],
  );
  const branch = packageBranchKind(pkg);
  const mcpPackage = isMcpStdioPackage(pkg);
  const remoteMcpPackage = isRemoteMcpPackage(pkg);
  const graphqlPackage = isGraphqlPackage(pkg.protocol);
  const jsonrpcPackage = isJsonrpcPackage(pkg.protocol);
  const simpleAuthOnly = remoteMcpPackage || graphqlPackage || jsonrpcPackage;
  const mcpSpec = mcpPackage ? (pkg.mcp ?? null) : null;
  const mcpSlots = mcpSpec?.credentials ?? [];
  const mcpHasCredentials = mcpSlots.length > 0;
  const mcpRequiresCredential = mcpSlots.some((slot) => slot.required);
  const mcpSingleSlot = mcpSlots.length === 1;

  const profiles = mcpPackage
    ? compatibleMcpProfiles(credentialStore.profiles, mcpSpec)
    : compatibleHttpProfiles(credentialStore.profiles, pkg.authType, pkg.httpAuth);
  const fields = mcpPackage
    ? mcpSlots.map((slot) => slot.name)
    : packageCredentialFields(pkg.authType, pkg.httpAuth);
  const bearer = mcpPackage ? mcpSingleSlot : packageRequiresBearerAuth(pkg.authType);
  const unsupportedAuth = mcpPackage
    ? !mcpSpec
    : !isSupportedPackageAuth(pkg.authType) ||
      (simpleAuthOnly &&
        pkg.authType !== "none" &&
        pkg.authType !== "bearer" &&
        pkg.authType !== "oauth") ||
      (pkg.authType === "headers" && !fields.length);
  const isAnonymous = mcpPackage ? !mcpHasCredentials : isAnonymousPackageAuth(pkg.authType);
  const protocolBadgeLabel =
    branch === "mcp_stdio"
      ? t("settings.connectors.catalog.protocolMcp")
      : branch === "mcp_streamable_http"
        ? t("settings.connectors.catalog.protocolRemoteMcp")
        : branch === "graphql"
          ? t("settings.connectors.catalog.protocolGraphql")
          : branch === "jsonrpc"
            ? t("settings.connectors.catalog.protocolJsonrpc")
            : null;

  const [connectorId, setConnectorId] = useState(() =>
    existingInstance?.connectorId ?? defaultPackageInstanceId(pkg.id, existingConnectorIds),
  );
  const [description, setDescription] = useState(() => existingInstance?.description ?? "");
  const [credentialProfile, setCredentialProfile] = useState(
    () => existingInstance?.credentialProfile ?? "",
  );
  const [mcpConfigValues, setMcpConfigValues] = useState<Record<string, string>>(() =>
    mcpPackage ? initialMcpConfigValues(mcpSpec, existingInstance?.config) : {},
  );
  const [formError, setFormError] = useState<string | undefined>();

  const [newProfileId, setNewProfileId] = useState(() =>
    mcpPackage ? `${pkg.id}-cred` : `${pkg.id}-${pkg.authType}`,
  );
  const [values, setValues] = useState<Record<string, string>>({});
  const [credentialSaving, setCredentialSaving] = useState(false);
  const [credentialError, setCredentialError] = useState<string | undefined>();
  const [credentialStatus, setCredentialStatus] = useState<string | undefined>();

  const isOAuthPackage = !mcpPackage && pkg.authType === "oauth";
  const canProbeOAuthDevice = isOAuthPackage && Boolean(client && connection?.baseUrl);
  const [deviceCapability, setDeviceCapability] = useState<"checking" | "supported" | "unsupported">(
    () => (canProbeOAuthDevice ? "checking" : "unsupported"),
  );
  const [deviceLogin, setDeviceLogin] = useState<OAuthDeviceLoginState>({ status: "idle" });
  const [deviceCancelling, setDeviceCancelling] = useState(false);
  const [deviceCodeCopied, setDeviceCodeCopied] = useState(false);
  const [deviceScopes, setDeviceScopes] = useState("");
  const [deviceRegistrationRedirectUri, setDeviceRegistrationRedirectUri] = useState("");
  const deviceScopesEditedRef = useRef(false);
  const deviceRedirectEditedRef = useRef(false);

  const [authCodeCapability, setAuthCodeCapability] = useState<OAuthAuthCodeCapabilityState>({
    status: "idle",
  });
  const [authCodeLogin, setAuthCodeLogin] = useState<OAuthAuthCodeLoginState>({ status: "idle" });
  const [authCodeScopes, setAuthCodeScopes] = useState("");
  const [authCodeCallbackInput, setAuthCodeCallbackInput] = useState("");
  const [authCodeUrlCopied, setAuthCodeUrlCopied] = useState(false);

  const activeDeviceSessionRef = useRef<ActiveDeviceLoginSession | null>(null);
  const pollTimerRef = useRef<ReturnType<typeof globalThis.setTimeout> | null>(null);
  const unmountedRef = useRef(false);

  const clearPollTimer = useCallback(() => {
    if (pollTimerRef.current !== null) {
      globalThis.clearTimeout(pollTimerRef.current);
      pollTimerRef.current = null;
    }
  }, []);

  useEffect(() => {
    unmountedRef.current = false;
    return () => {
      unmountedRef.current = true;
      clearPollTimer();
      const activeJobId = activeDeviceSessionRef.current?.jobId;
      activeDeviceSessionRef.current = null;
      if (activeJobId && client) {
        void client.cancelConnectorPackageOAuthDeviceLogin(activeJobId).catch(() => {});
      }
    };
  }, [clearPollTimer, client]);

  useEffect(() => {
    deviceScopesEditedRef.current = false;
    deviceRedirectEditedRef.current = false;
    setDeviceScopes("");
    setDeviceRegistrationRedirectUri("");
    if (!canProbeOAuthDevice || !client) {
      setDeviceCapability("unsupported");
      return;
    }
    const controller = new AbortController();
    let active = true;
    setDeviceCapability("checking");
    void client
      .getConnectorPackageOAuthDeviceCapabilities(pkg.source, pkg.id, pkg.version, {
        signal: controller.signal,
      })
      .then((result) => {
        if (!active) return;
        setDeviceCapability(result.supported ? "supported" : "unsupported");
        if (result.supported) {
          if (!deviceScopesEditedRef.current && result.defaultScopes?.length) {
            setDeviceScopes(result.defaultScopes.join(" "));
          }
          if (!deviceRedirectEditedRef.current && result.defaultRegistrationRedirectUri) {
            setDeviceRegistrationRedirectUri(result.defaultRegistrationRedirectUri);
          }
        }
      })
      .catch(() => {
        if (!active) return;
        setDeviceCapability("unsupported");
      });
    return () => {
      active = false;
      controller.abort();
    };
  }, [canProbeOAuthDevice, client, pkg.id, pkg.source, pkg.version]);

  useEffect(() => {
    setAuthCodeLogin({ status: "idle" });
    setAuthCodeScopes("");
    setAuthCodeCallbackInput("");
    setAuthCodeUrlCopied(false);
    if (!canProbeOAuthDevice || !client || deviceCapability !== "unsupported") {
      setAuthCodeCapability({ status: "idle" });
      return;
    }
    const controller = new AbortController();
    let active = true;
    setAuthCodeCapability({ status: "checking" });
    void client
      .getConnectorPackageOAuthAuthorizationCodeCapabilities(pkg.source, pkg.id, pkg.version, {
        signal: controller.signal,
      })
      .then((result) => {
        if (!active) return;
        if (result.supported && result.redirectUri) {
          setAuthCodeCapability({
            status: "supported",
            redirectUri: result.redirectUri,
            issuer: result.issuer,
            scopesSupported: result.scopesSupported,
          });
        } else if (result.providerSupported && !result.callbackConfigured) {
          setAuthCodeCapability({
            status: "callback_unavailable",
            callbackBaseUrlIsLoopback: result.callbackBaseUrlIsLoopback,
            unavailableCode: result.unavailableCode,
            unavailableReason: result.unavailableReason,
          });
        } else {
          setAuthCodeCapability({ status: "unsupported" });
        }
      })
      .catch(() => {
        if (!active) return;
        setAuthCodeCapability({ status: "unsupported" });
      });
    return () => {
      active = false;
      controller.abort();
    };
  }, [canProbeOAuthDevice, client, deviceCapability, pkg.id, pkg.source, pkg.version]);

  const profileOptions = new Set(profiles.map((profile) => profile.profile));
  if (credentialProfile) profileOptions.add(credentialProfile);

  const deviceLoginInFlight =
    deviceLogin.status === "starting" || deviceLogin.status === "waiting" || deviceCancelling;
  const authCodeLoginInFlight =
    authCodeLogin.status === "starting" || authCodeLogin.status === "completing";
  const busy = saving || credentialSaving;
  const formBusy = busy || deviceLoginInFlight || authCodeLoginInFlight;
  const closeBlocked =
    busy || deviceLogin.status === "starting" || deviceCancelling || authCodeLoginInFlight;

  const applyDeviceJobState = useCallback(
    async (
      jobId: string,
      targetProfile: string,
      job: {
        status?: "queued" | "running" | "completed" | "failed";
        phase?: string;
        summary?: string;
        error?: string | null;
      },
    ): Promise<boolean> => {
      if (unmountedRef.current || activeDeviceSessionRef.current?.jobId !== jobId) {
        return true;
      }
      if (job.status === "completed") {
        activeDeviceSessionRef.current = null;
        clearPollTimer();
        try {
          await onRefreshCredentials?.();
        } catch {
          // The profile is already persisted on the host; still select it.
        }
        if (unmountedRef.current) return true;
        setCredentialProfile(targetProfile);
        setDeviceLogin({ status: "completed", profile: targetProfile });
        return true;
      }
      if (job.status === "failed") {
        activeDeviceSessionRef.current = null;
        clearPollTimer();
        if (job.phase === "denied") {
          setDeviceLogin({
            status: "denied",
            profile: targetProfile,
            error: job.error || t("settings.connectors.package.oauthDeviceDenied"),
          });
        } else if (job.phase === "expired") {
          setDeviceLogin({
            status: "expired",
            profile: targetProfile,
            error: job.error || t("settings.connectors.package.oauthDeviceExpired"),
          });
        } else if (job.phase === "cancelled") {
          setDeviceLogin({
            status: "cancelled",
            profile: targetProfile,
            message: job.error || t("settings.connectors.package.oauthDeviceCancelled"),
          });
        } else {
          setDeviceLogin({
            status: "failed",
            profile: targetProfile,
            error: job.error || job.summary || t("settings.connectors.package.oauthDeviceFailed"),
          });
        }
        return true;
      }
      return false;
    },
    [clearPollTimer, onRefreshCredentials, t],
  );

  const pollDeviceJobRef = useRef<(jobId: string) => Promise<void>>(async () => {});

  const scheduleDevicePoll = useCallback(
    (jobId: string, pollIntervalMs: number) => {
      clearPollTimer();
      pollTimerRef.current = globalThis.setTimeout(() => {
        void pollDeviceJobRef.current(jobId);
      }, pollIntervalMs);
    },
    [clearPollTimer],
  );

  async function pollDeviceJob(jobId: string): Promise<void> {
    const session = activeDeviceSessionRef.current;
    if (unmountedRef.current || !session || session.jobId !== jobId || !client) return;
    clearPollTimer();
    try {
      const job = await client.getJob(jobId);
      if (unmountedRef.current || activeDeviceSessionRef.current?.jobId !== jobId) return;
      const terminal = await applyDeviceJobState(jobId, session.profile, job);
      if (terminal) return;
      if (job.phase === "waiting_for_user") {
        setDeviceLogin((current) =>
          current.status === "waiting" && current.jobId === jobId && current.notice
            ? { ...current, notice: undefined }
            : current,
        );
      }
    } catch (error) {
      if (unmountedRef.current || activeDeviceSessionRef.current?.jobId !== jobId) return;
      if ((error as { status?: number } | null)?.status === 404) {
        activeDeviceSessionRef.current = null;
        clearPollTimer();
        try {
          await onRefreshCredentials?.();
        } catch {
          // Best-effort refresh so any profile saved before a host restart appears.
        }
        if (unmountedRef.current) return;
        setDeviceLogin({
          status: "failed",
          profile: session.profile,
          error: t("settings.connectors.package.oauthDeviceJobNotFound"),
        });
        return;
      }
      setDeviceLogin((current) =>
        current.status === "waiting" && current.jobId === jobId
          ? {
              ...current,
              notice: t("settings.connectors.package.oauthDeviceStatusCheckFailed"),
            }
          : current,
      );
    }
    if (!unmountedRef.current && activeDeviceSessionRef.current?.jobId === jobId) {
      scheduleDevicePoll(jobId, session.pollIntervalMs);
    }
  }
  pollDeviceJobRef.current = pollDeviceJob;

  async function handleStartDeviceLogin() {
    if (!client) return;
    const profile = newProfileId.trim();
    setCredentialError(undefined);
    setCredentialStatus(undefined);
    setDeviceCodeCopied(false);
    if (!profile) {
      setCredentialError(t("settings.connectors.package.profileIdRequired"));
      return;
    }
    if (credentialStore.profiles.some((item) => item.profile === profile)) {
      setCredentialError(t("settings.connectors.package.profileExists"));
      return;
    }
    clearPollTimer();
    activeDeviceSessionRef.current = null;
    setDeviceLogin({ status: "starting", profile });
    try {
      const scopes = deviceScopes
        .split(/\s+/)
        .map((item) => item.trim())
        .filter(Boolean);
      const started = await client.startConnectorPackageOAuthDeviceLogin(
        pkg.source,
        pkg.id,
        pkg.version,
        {
          profile,
          scopes,
          registrationRedirectUri: deviceRegistrationRedirectUri.trim() || undefined,
        },
      );
      if (unmountedRef.current) {
        if (started.jobId) {
          void client.cancelConnectorPackageOAuthDeviceLogin(started.jobId).catch(() => {});
        }
        return;
      }
      const jobId = started.jobId;
      const targetProfile = started.profile || profile;
      const pollIntervalMs = Math.max((started.interval || 5) * 1000, 100);
      activeDeviceSessionRef.current = { jobId, profile: targetProfile, pollIntervalMs };
      setDeviceLogin({
        status: "waiting",
        profile: targetProfile,
        jobId,
        verificationUri: started.verificationUri,
        verificationUriComplete: started.verificationUriComplete ?? undefined,
        userCode: started.userCode,
        interval: started.interval,
        expiresAt: started.expiresAt,
      });
      scheduleDevicePoll(jobId, pollIntervalMs);
    } catch (error) {
      if (unmountedRef.current) return;
      setDeviceLogin({
        status: "failed",
        profile,
        error:
          error instanceof Error
            ? error.message
            : t("settings.connectors.package.oauthDeviceFailed"),
      });
    }
  }

  async function handleCancelDeviceLogin() {
    const session = activeDeviceSessionRef.current;
    if (!session || !client) return;
    const { jobId, profile, pollIntervalMs } = session;
    clearPollTimer();
    setDeviceCancelling(true);
    try {
      const result = await client.cancelConnectorPackageOAuthDeviceLogin(jobId);
      if (unmountedRef.current || activeDeviceSessionRef.current?.jobId !== jobId) return;
      if (result.cancelled || (result.status === "failed" && result.phase === "cancelled")) {
        activeDeviceSessionRef.current = null;
        clearPollTimer();
        setDeviceLogin({
          status: "cancelled",
          profile,
          message: t("settings.connectors.package.oauthDeviceCancelled"),
        });
        return;
      }
      const terminal = await applyDeviceJobState(jobId, profile, {
        status: result.status,
        phase: result.phase,
        error: result.error,
      });
      if (terminal) return;
      setDeviceLogin((current) =>
        current.status === "waiting" && current.jobId === jobId
          ? {
              ...current,
              notice: t("settings.connectors.package.oauthDeviceCancelNotConfirmedPersisting"),
            }
          : current,
      );
      scheduleDevicePoll(jobId, pollIntervalMs);
    } catch {
      if (unmountedRef.current || activeDeviceSessionRef.current?.jobId !== jobId) return;
      setDeviceLogin((current) =>
        current.status === "waiting" && current.jobId === jobId
          ? {
              ...current,
              notice: t("settings.connectors.package.oauthDeviceCancelRequestFailed"),
            }
          : current,
      );
      scheduleDevicePoll(jobId, pollIntervalMs);
    } finally {
      if (!unmountedRef.current) {
        setDeviceCancelling(false);
      }
    }
  }

  async function handleStartAuthCodeLogin() {
    if (!client) return;
    const profile = newProfileId.trim();
    setCredentialError(undefined);
    setCredentialStatus(undefined);
    setAuthCodeUrlCopied(false);
    setAuthCodeCallbackInput("");
    if (!profile) {
      setCredentialError(t("settings.connectors.package.profileIdRequired"));
      return;
    }
    if (credentialStore.profiles.some((item) => item.profile === profile)) {
      setCredentialError(t("settings.connectors.package.profileExists"));
      return;
    }
    setAuthCodeLogin({ status: "starting", profile });
    try {
      const scopes = authCodeScopes
        .split(/\s+/)
        .map((item) => item.trim())
        .filter(Boolean);
      const started = await client.startConnectorPackageOAuthAuthorizationCodeLogin(
        pkg.source,
        pkg.id,
        pkg.version,
        {
          profile,
          scopes,
        },
      );
      if (unmountedRef.current) return;
      setAuthCodeLogin({
        status: "waiting",
        profile: started.profile || profile,
        sessionId: started.sessionId,
        authorizationUrl: started.authorizationUrl,
        redirectUri: started.redirectUri,
        expiresAt: started.expiresAt,
      });
    } catch (error) {
      if (unmountedRef.current) return;
      setAuthCodeLogin({
        status: "failed",
        profile,
        error:
          error instanceof Error
            ? error.message
            : t("settings.connectors.package.oauthAuthCodeFailed"),
      });
    }
  }

  async function handleCompleteAuthCodeLogin() {
    if (!client || authCodeLogin.status !== "waiting") return;
    const authorizationResponse = authCodeCallbackInput.trim();
    if (!authorizationResponse) {
      setAuthCodeLogin({
        ...authCodeLogin,
        error: t("settings.connectors.package.oauthAuthCodeCallbackRequired"),
      });
      return;
    }
    const { profile, sessionId, authorizationUrl, redirectUri, expiresAt } = authCodeLogin;
    setAuthCodeLogin({
      status: "completing",
      profile,
      sessionId,
      authorizationUrl,
      redirectUri,
      expiresAt,
    });
    try {
      const completed = await client.completeConnectorPackageOAuthAuthorizationCodeLogin(
        pkg.source,
        pkg.id,
        pkg.version,
        {
          sessionId,
          profile,
          authorizationResponse,
        },
      );
      if (unmountedRef.current) return;
      setAuthCodeCallbackInput("");
      const savedProfile = completed.profile || profile;
      try {
        await onRefreshCredentials?.();
      } catch {
        // The profile is already persisted on the host; still select it.
      }
      if (unmountedRef.current) return;
      setCredentialProfile(savedProfile);
      setAuthCodeLogin({ status: "completed", profile: savedProfile });
    } catch (error) {
      if (unmountedRef.current) return;
      const code = (error as { code?: string } | null)?.code;
      const message =
        error instanceof Error
          ? error.message
          : t("settings.connectors.package.oauthAuthCodeFailed");
      if (code === "oauth_session_expired") {
        setAuthCodeCallbackInput("");
        setAuthCodeLogin({
          status: "expired",
          profile,
          error: message || t("settings.connectors.package.oauthAuthCodeExpired"),
        });
      } else if (code === "oauth_authorization_denied") {
        setAuthCodeCallbackInput("");
        setAuthCodeLogin({
          status: "denied",
          profile,
          error: message || t("settings.connectors.package.oauthAuthCodeDenied"),
        });
      } else if (
        code === "oauth_session_not_found" ||
        code === "oauth_token_exchange_failed" ||
        code === "credential_profile_exists"
      ) {
        setAuthCodeCallbackInput("");
        setAuthCodeLogin({
          status: "failed",
          profile,
          error: message,
        });
      } else {
        setAuthCodeLogin({
          status: "waiting",
          profile,
          sessionId,
          authorizationUrl,
          redirectUri,
          expiresAt,
          error: message,
        });
      }
    }
  }

  function handleModalClose() {
    if (closeBlocked) return;
    clearPollTimer();
    const activeJobId = activeDeviceSessionRef.current?.jobId;
    activeDeviceSessionRef.current = null;
    if (activeJobId && client) {
      void client.cancelConnectorPackageOAuthDeviceLogin(activeJobId).catch(() => {});
    }
    onClose();
  }

  async function handleCreateCredential() {
    const profile = newProfileId.trim();
    setCredentialError(undefined);
    setCredentialStatus(undefined);
    if (!profile) {
      setCredentialError(t("settings.connectors.package.profileIdRequired"));
      return;
    }
    if (credentialStore.profiles.some((item) => item.profile === profile)) {
      setCredentialError(t("settings.connectors.package.profileExists"));
      return;
    }
    const requiredKeys = mcpPackage
      ? (mcpSlots.filter((slot) => slot.required).map((slot) => slot.name).length > 0
          ? mcpSlots.filter((slot) => slot.required).map((slot) => slot.name)
          : fields)
      : fields;
    if (
      !requiredKeys.length ||
      requiredKeys.some((key) => !Object.hasOwn(values, key) || !values[key]?.trim())
    ) {
      setCredentialError(
        t(
          bearer
            ? "settings.connectors.package.tokenRequired"
            : "settings.connectors.package.fieldsRequired",
        ),
      );
      return;
    }
    setCredentialSaving(true);
    try {
      let result: CredentialMutationResult | undefined;
      if (mcpPackage) {
        if (mcpSingleSlot) {
          const slotName = mcpSlots[0].name;
          result = await onCreateCredential(profile, "bearer_token", values[slotName].trim());
        } else {
          const filledFields = Object.fromEntries(
            mcpSlots
              .map((slot) => [slot.name, (values[slot.name] ?? "").trim()] as const)
              .filter(([, val]) => val.length > 0),
          );
          result = await onCreateCredential(profile, "api_key", "", { fields: filledFields });
        }
      } else {
        result = bearer
          ? await onCreateCredential(profile, "bearer_token", values.token.trim())
          : await onCreateCredential(
              profile,
              "api_key",
              "",
              pkg.authType === "basic"
                ? { username: values.username, password: values.password }
                : { fields: Object.fromEntries(fields.map((key) => [key, values[key]])) },
            );
      }
      if (!result) {
        // The runtime store records the failure globally and resolves with
        // undefined; the profile must not be reported as saved and selected.
        setCredentialError(t("settings.connectors.package.profileSaveFailed"));
        return;
      }
      setCredentialProfile(profile);
      setCredentialStatus(t("settings.connectors.package.profileSaved", { profile }));
    } catch {
      setCredentialError(t("settings.connectors.package.profileSaveFailed"));
    } finally {
      setValues({});
      setCredentialSaving(false);
    }
  }

  async function handleSubmit(event: FormEvent<HTMLFormElement>) {
    event.preventDefault();
    if (deviceLoginInFlight || authCodeLoginInFlight) return;
    setFormError(undefined);
    const built = mcpPackage
      ? buildMcpPackageInstanceDefinition({
          connectorId,
          pkg,
          configValues: mcpConfigValues,
          credentialProfile: mcpHasCredentials ? credentialProfile : "",
          description,
        })
      : buildPackageInstanceDefinition({
          connectorId,
          pkg,
          credentialProfile: isAnonymousPackageAuth(pkg.authType) ? "" : credentialProfile,
          description,
        });
    if (!built.definition) {
      setFormError(
        built.error === UNSUPPORTED_PACKAGE_AUTH_ERROR
          ? t("settings.connectors.package.unsupportedAuthRejection", { authType: pkg.authType })
          : (built.error ?? t("settings.connectors.package.invalidDefinition")),
      );
      return;
    }
    try {
      await onSave(built.connectorId, built.definition);
    } catch (error) {
      setFormError(error instanceof Error ? error.message : String(error));
    }
  }

  return (
    <div
      className="modal-overlay"
      role="dialog"
      aria-modal="true"
      aria-label={t("settings.connectors.package.configureTitle")}
      onClick={(event) => {
        if (event.target === event.currentTarget && !closeBlocked) handleModalClose();
      }}
    >
      <div className="modal-card connector-modal-card">
        <div className="modal-head">
          <div>
            <strong>{t("settings.connectors.package.configureTitle")}</strong>
            <p className="settings-muted">
              {t("settings.connectors.package.configureSubtitle", {
                id: pkg.id,
                version: pkg.version,
              })}
            </p>
          </div>
          <button
            type="button"
            className="modal-close"
            aria-label={t("common.close")}
            disabled={closeBlocked}
            onClick={handleModalClose}
          >
            <X size={16} aria-hidden="true" />
          </button>
        </div>

        <form className="connector-modal-form" onSubmit={(event) => void handleSubmit(event)}>
          <div className="modal-body">
            {formError ? <div className="settings-error-banner">{formError}</div> : null}

            {unsupportedAuth && !mcpPackage ? (
              <div className="settings-error-banner">
                {t("settings.connectors.package.unsupportedAuthRejection", {
                  authType: pkg.authType,
                })}
              </div>
            ) : null}
            {mcpPackage && !mcpSpec ? (
              <div className="settings-error-banner">
                {t("settings.connectors.package.mcpMetadataMissing")}
              </div>
            ) : null}

            <div className="settings-provider-title">
              <Badge tone={pkg.source === "official" ? "accent" : "neutral"}>
                {t(`settings.connectors.package.source_${pkg.source}`)}
              </Badge>
              <code>
                {pkg.id}@{pkg.version}
              </code>
              {!mcpPackage && pkg.authType ? (
                <Badge tone="neutral">
                  {t(`settings.connectors.auth.${pkg.authType}`, { defaultValue: pkg.authType })}
                </Badge>
              ) : null}
              {protocolBadgeLabel ? <Badge tone="muted">{protocolBadgeLabel}</Badge> : null}
            </div>
            <p className="settings-muted">
              {t(
                mcpPackage
                  ? "settings.connectors.package.mcpSeparationHint"
                  : "settings.connectors.package.separationHint",
              )}
            </p>
            {remoteMcpPackage ? (
              <div className="settings-callout settings-section-stack">
                <p className="settings-muted">
                  {t("settings.connectors.package.remoteMcpAuthHint")}
                </p>
                {pkg.remoteMcp?.permissions?.length ? (
                  <p className="settings-muted">
                    {t("settings.connectors.package.mcpPermissionsLabel")}:{" "}
                    {pkg.remoteMcp.permissions.join(", ")}
                  </p>
                ) : null}
              </div>
            ) : null}
            {graphqlPackage ? (
              <div className="settings-callout">
                <p className="settings-muted">
                  {t(
                    isAnonymous
                      ? "settings.connectors.package.graphqlDynamicHint"
                      : "settings.connectors.package.graphqlIntrospectionAuthHint",
                  )}
                </p>
              </div>
            ) : null}
            {jsonrpcPackage && pkg.apiSchema ? (
              <div className="settings-callout">
                <p className="settings-muted">
                  {t("settings.connectors.package.jsonrpcLocalSchemaHint", {
                    schema: pkg.apiSchema,
                  })}
                </p>
              </div>
            ) : null}
            {mcpPackage && mcpSpec ? (
              <div className="settings-callout settings-section-stack">
                <p className="settings-muted">
                  {t("settings.connectors.package.mcpCommandLabel")}:{" "}
                  <code>{mcpSpec.command}</code>
                </p>
                <div className="settings-muted">
                  <span>{t("settings.connectors.package.mcpArgsLabel")}: </span>
                  {mcpSpec.args.length > 0 ? (
                    <ul>
                      {mcpSpec.args.map((arg, index) => (
                        <li key={`configure-mcp-arg-${index}`}>
                          <code>{arg}</code>
                        </li>
                      ))}
                    </ul>
                  ) : (
                    <span>{t("settings.connectors.package.mcpArgsNone")}</span>
                  )}
                </div>
                {mcpSpec.config.length > 0 ? (
                  <p className="settings-muted">
                    {t("settings.connectors.package.mcpConfigLabel")}:{" "}
                    {mcpSpec.config
                      .map(
                        (field) =>
                          `${field.name} (${field.type}, ${
                            field.required
                              ? t("settings.connectors.package.mcpRequiredTag")
                              : t("settings.connectors.package.mcpOptionalTag")
                          }) → ${field.env}`,
                      )
                      .join(" · ")}
                  </p>
                ) : null}
                {mcpSpec.credentials.length > 0 ? (
                  <p className="settings-muted">
                    {t("settings.connectors.package.mcpCredentialsLabel")}:{" "}
                    {mcpSpec.credentials
                      .map(
                        (slot) =>
                          `${slot.name} (${
                            slot.required
                              ? t("settings.connectors.package.mcpRequiredTag")
                              : t("settings.connectors.package.mcpOptionalTag")
                          }) → ${slot.env}`,
                      )
                      .join(" · ")}
                  </p>
                ) : null}
                {mcpSpec.permissions.length > 0 ? (
                  <p className="settings-muted">
                    {t("settings.connectors.package.mcpPermissionsLabel")}:{" "}
                    {mcpSpec.permissions.join(", ")}
                  </p>
                ) : null}
                <p className="settings-muted">
                  {t("settings.connectors.package.mcpExecutionWarning")}
                </p>
              </div>
            ) : null}

            <div className="connector-section-group">
              <div className="connector-form-grid">
                <label>
                  <span>{t("settings.connectors.package.instanceIdLabel")}</span>
                  <input
                    type="text"
                    value={connectorId}
                    disabled={busy || Boolean(existingInstance)}
                    placeholder={pkg.id}
                    onChange={(event) => setConnectorId(event.target.value)}
                  />
                </label>
                <label>
                  <span>{t("settings.connectors.descriptionLabel")}</span>
                  <input
                    type="text"
                    value={description}
                    disabled={busy}
                    placeholder={t("settings.connectors.descriptionPlaceholder")}
                    onChange={(event) => setDescription(event.target.value)}
                  />
                </label>
              </div>
              <p className="settings-muted">{t("settings.connectors.package.instanceIdHint")}</p>
              {pkg.baseUrl ? (
                <p className="settings-muted">
                  <code>{pkg.baseUrl}</code>
                </p>
              ) : null}
              <PackageHttpMapping auth={pkg.httpAuth} />
            </div>

            {mcpPackage && mcpSpec && mcpSpec.config.length > 0 ? (
              <div className="connector-section-group">
                <strong>{t("settings.connectors.package.mcpConfigHeading")}</strong>
                <div className="connector-form-grid">
                  {mcpSpec.config.map((field) => {
                    const value = mcpConfigValues[field.name] ?? "";
                    const labelText = `${field.name} (${
                      field.required
                        ? t("settings.connectors.package.mcpRequiredTag")
                        : t("settings.connectors.package.mcpOptionalTag")
                    }) → ${field.env}`;
                    return (
                      <label key={field.name}>
                        <span>{labelText}</span>
                        {field.type === "enum" && field.values?.length ? (
                          <select
                            aria-label={field.name}
                            value={value}
                            disabled={busy}
                            onChange={(event) =>
                              setMcpConfigValues({
                                ...mcpConfigValues,
                                [field.name]: event.target.value,
                              })
                            }
                          >
                            {!field.required ? (
                              <option value="">{t("settings.connectors.package.mcpUnsetValue")}</option>
                            ) : null}
                            {field.values.map((option) => (
                              <option key={option} value={option}>
                                {option}
                              </option>
                            ))}
                          </select>
                        ) : field.type === "boolean" ? (
                          <select
                            aria-label={field.name}
                            value={value}
                            disabled={busy}
                            onChange={(event) =>
                              setMcpConfigValues({
                                ...mcpConfigValues,
                                [field.name]: event.target.value,
                              })
                            }
                          >
                            <option value="">{t("settings.connectors.package.mcpUnsetValue")}</option>
                            <option value="true">true</option>
                            <option value="false">false</option>
                          </select>
                        ) : (
                          <input
                            type="text"
                            aria-label={field.name}
                            inputMode={field.type === "integer" ? "numeric" : undefined}
                            value={value}
                            disabled={busy}
                            placeholder={field.default ?? ""}
                            onChange={(event) =>
                              setMcpConfigValues({
                                ...mcpConfigValues,
                                [field.name]: event.target.value,
                              })
                            }
                          />
                        )}
                      </label>
                    );
                  })}
                </div>
              </div>
            ) : null}

            {isAnonymous ? (
              <p className="settings-muted">{t("settings.connectors.package.noCredentialNote")}</p>
            ) : null}

            {!unsupportedAuth && !isAnonymous ? (
              <div className="connector-section-group">
                <label>
                  <span>{t("settings.connectors.credentialProfileLabel")}</span>
                  <select
                    value={credentialProfile}
                    disabled={formBusy}
                    onChange={(event) => setCredentialProfile(event.target.value)}
                  >
                    <option value="">
                      {mcpPackage && !mcpRequiresCredential
                        ? t("settings.connectors.package.optionalProfileOption")
                        : t("settings.connectors.catalog.selectProfileOption")}
                    </option>
                    {Array.from(profileOptions).map((profile) => (
                      <option key={profile} value={profile}>
                        {profile}
                      </option>
                    ))}
                  </select>
                </label>
                {isOAuthPackage ? (
                  <>
                    <p className="settings-muted">
                      {t("settings.connectors.package.oauthProfileRequired")}
                    </p>
                    {deviceCapability === "checking" ? (
                      <p className="settings-muted">
                        {t("settings.connectors.package.oauthDeviceChecking")}
                      </p>
                    ) : null}
                    {deviceCapability === "supported" ? (
                      <div className="settings-callout settings-section-stack">
                        <strong>{t("settings.connectors.package.oauthDeviceHeading")}</strong>
                        <p className="settings-muted">
                          {t("settings.connectors.package.oauthDeviceHint")}
                        </p>
                        {credentialError ? (
                          <div className="settings-error-banner">{credentialError}</div>
                        ) : null}
                        {deviceLogin.status === "denied" ||
                        deviceLogin.status === "expired" ||
                        deviceLogin.status === "failed" ? (
                          <div className="settings-error-banner" role="alert">
                            {deviceLogin.error}
                          </div>
                        ) : null}
                        {deviceLogin.status === "cancelled" ? (
                          <p className="settings-muted" role="status">
                            {deviceLogin.message}
                          </p>
                        ) : null}
                        {deviceLogin.status === "completed" ? (
                          <p className="settings-muted" role="status">
                            {t("settings.connectors.package.oauthDeviceCompleted", {
                              profile: deviceLogin.profile,
                            })}
                          </p>
                        ) : null}

                        <div className="connector-form-grid">
                          <label>
                            <span>{t("settings.connectors.package.profileIdLabel")}</span>
                            <input
                              type="text"
                              value={newProfileId}
                              disabled={formBusy}
                              placeholder={`${pkg.id}-${pkg.authType}`}
                              onChange={(event) => setNewProfileId(event.target.value)}
                            />
                          </label>
                        </div>

                        <details className="connector-disclosure">
                          <summary>{t("settings.connectors.package.oauthDeviceAdvancedToggle")}</summary>
                          <div className="connector-disclosure-body settings-section-stack">
                            <div className="connector-form-grid">
                              <label>
                                <span>{t("settings.connectors.package.oauthDeviceScopesLabel")}</span>
                                <input
                                  type="text"
                                  value={deviceScopes}
                                  disabled={formBusy}
                                  placeholder={t(
                                    "settings.connectors.package.oauthDeviceScopesPlaceholder",
                                  )}
                                  onChange={(event) => {
                                    deviceScopesEditedRef.current = true;
                                    setDeviceScopes(event.target.value);
                                  }}
                                />
                              </label>
                              <label>
                                <span>
                                  {t(
                                    "settings.connectors.package.oauthDeviceRegistrationRedirectLabel",
                                  )}
                                </span>
                                <input
                                  type="text"
                                  value={deviceRegistrationRedirectUri}
                                  disabled={formBusy}
                                  placeholder={t(
                                    "settings.connectors.package.oauthDeviceRegistrationRedirectPlaceholder",
                                  )}
                                  onChange={(event) => {
                                    deviceRedirectEditedRef.current = true;
                                    setDeviceRegistrationRedirectUri(event.target.value);
                                  }}
                                />
                              </label>
                            </div>
                            <p className="settings-muted">
                              {t("settings.connectors.package.oauthDeviceRegistrationRedirectHint")}
                            </p>
                          </div>
                        </details>

                        {deviceLogin.status === "starting" ? (
                          <p className="settings-muted" role="status">
                            {t("settings.connectors.package.oauthDeviceStarting")}
                          </p>
                        ) : null}

                        {deviceLogin.status === "waiting" ? (
                          <div className="settings-device-login-panel" role="status">
                            {deviceLogin.notice ? (
                              <div className="settings-error-banner" role="alert">
                                {deviceLogin.notice}
                              </div>
                            ) : null}
                            <p className="settings-muted">
                              <span>
                                {t("settings.connectors.package.oauthDeviceVerificationUriLabel")}:{" "}
                              </span>
                              <code>{deviceLogin.verificationUri}</code>
                            </p>
                            <p className="settings-muted">
                              {t("settings.connectors.package.oauthDeviceUserCodeLabel")}:
                            </p>
                            <div className="settings-device-login-code">{deviceLogin.userCode}</div>
                            <p className="settings-muted">
                              {t("settings.connectors.package.oauthDeviceWaiting")}
                            </p>
                            <div className="settings-inline-actions">
                              {safeVerificationUrl(
                                deviceLogin.verificationUriComplete || deviceLogin.verificationUri,
                              ) ? (
                                <Button
                                  type="button"
                                  variant="secondary"
                                  onClick={() => {
                                    const target = safeVerificationUrl(
                                      deviceLogin.verificationUriComplete ||
                                        deviceLogin.verificationUri,
                                    );
                                    if (target) {
                                      window.open(target, "_blank", "noopener,noreferrer");
                                    }
                                  }}
                                >
                                  {t("settings.connectors.package.oauthDeviceOpenVerificationAction")}{" "}
                                  <ArrowRight size={14} aria-hidden="true" />
                                </Button>
                              ) : null}
                              <Button
                                type="button"
                                variant="ghost"
                                onClick={() => {
                                  if (navigator.clipboard?.writeText) {
                                    void navigator.clipboard
                                      .writeText(deviceLogin.userCode)
                                      .then(() => setDeviceCodeCopied(true))
                                      .catch(() => {});
                                  }
                                }}
                              >
                                {deviceCodeCopied ? (
                                  <Check size={14} aria-hidden="true" />
                                ) : (
                                  <Copy size={14} aria-hidden="true" />
                                )}
                                {deviceCodeCopied
                                  ? t("settings.connectors.package.oauthDeviceCodeCopied")
                                  : t("settings.connectors.package.oauthDeviceCopyCodeAction")}
                              </Button>
                              {deviceLogin.notice ? (
                                <Button
                                  type="button"
                                  variant="ghost"
                                  disabled={deviceCancelling}
                                  onClick={() => void pollDeviceJob(deviceLogin.jobId)}
                                >
                                  {t("settings.connectors.package.oauthDeviceCheckStatusAction")}
                                </Button>
                              ) : null}
                              <Button
                                type="button"
                                variant="outline"
                                disabled={deviceCancelling}
                                onClick={() => void handleCancelDeviceLogin()}
                              >
                                {deviceCancelling
                                  ? t("settings.connectors.package.oauthDeviceCancelling")
                                  : t("settings.connectors.package.oauthDeviceCancelAction")}
                              </Button>
                            </div>
                          </div>
                        ) : null}

                        {deviceLogin.status === "idle" ||
                        deviceLogin.status === "cancelled" ||
                        deviceLogin.status === "denied" ||
                        deviceLogin.status === "expired" ||
                        deviceLogin.status === "failed" ? (
                          <div className="settings-inline-actions">
                            <Button
                              type="button"
                              variant="secondary"
                              disabled={busy}
                              onClick={() => void handleStartDeviceLogin()}
                            >
                              <KeyRound size={14} aria-hidden="true" />
                              {deviceLogin.status === "idle"
                                ? t("settings.connectors.package.oauthDeviceStartAction")
                                : t("settings.connectors.package.oauthDeviceRetryAction")}
                            </Button>
                            <Button
                              type="button"
                              variant="ghost"
                              disabled={busy}
                              onClick={onOpenCredentials}
                            >
                              {t("settings.connectors.package.openCredentialsAction")}
                            </Button>
                          </div>
                        ) : null}
                      </div>
                    ) : null}
                    {deviceCapability === "unsupported" && authCodeCapability.status === "checking" ? (
                      <p className="settings-muted">
                        {t("settings.connectors.package.oauthAuthCodeChecking")}
                      </p>
                    ) : null}
                    {deviceCapability === "unsupported" &&
                    authCodeCapability.status === "callback_unavailable" ? (
                      <div className="settings-callout settings-section-stack" role="status">
                        <strong>
                          {t("settings.connectors.package.oauthAuthCodeUnavailableHeading")}
                        </strong>
                        <p className="settings-muted">
                          {authCodeCapability.callbackBaseUrlIsLoopback
                            ? t("settings.connectors.package.oauthAuthCodeLoopbackGuidance")
                            : t("settings.connectors.package.oauthAuthCodeHttpsRequiredGuidance")}
                        </p>
                        <div className="settings-inline-actions">
                          <Button
                            type="button"
                            variant="ghost"
                            disabled={busy}
                            onClick={onOpenCredentials}
                          >
                            {t("settings.connectors.package.openCredentialsAction")}
                          </Button>
                        </div>
                      </div>
                    ) : null}
                    {deviceCapability === "unsupported" && authCodeCapability.status === "supported" ? (
                      <div className="settings-callout settings-section-stack">
                        <strong>{t("settings.connectors.package.oauthAuthCodeHeading")}</strong>
                        <p className="settings-muted">
                          {t("settings.connectors.package.oauthAuthCodeHint")}
                        </p>
                        <p className="settings-muted">
                          <span>
                            {t("settings.connectors.package.oauthAuthCodeRedirectUriLabel")}:{" "}
                          </span>
                          <code>{authCodeCapability.redirectUri}</code>
                        </p>
                        <p className="settings-muted">
                          {t("settings.connectors.package.oauthAuthCodeRedirectUriHint")}
                        </p>
                        {credentialError ? (
                          <div className="settings-error-banner">{credentialError}</div>
                        ) : null}
                        {authCodeLogin.status === "denied" ||
                        authCodeLogin.status === "expired" ||
                        authCodeLogin.status === "failed" ? (
                          <div className="settings-error-banner" role="alert">
                            {authCodeLogin.error}
                          </div>
                        ) : null}
                        {authCodeLogin.status === "completed" ? (
                          <p className="settings-muted" role="status">
                            {t("settings.connectors.package.oauthAuthCodeCompleted", {
                              profile: authCodeLogin.profile,
                            })}
                          </p>
                        ) : null}

                        <div className="connector-form-grid">
                          <label>
                            <span>{t("settings.connectors.package.profileIdLabel")}</span>
                            <input
                              type="text"
                              value={newProfileId}
                              disabled={formBusy || authCodeLogin.status === "waiting"}
                              placeholder={`${pkg.id}-${pkg.authType}`}
                              onChange={(event) => setNewProfileId(event.target.value)}
                            />
                          </label>
                        </div>

                        <details className="connector-disclosure">
                          <summary>{t("settings.connectors.package.oauthDeviceAdvancedToggle")}</summary>
                          <div className="connector-disclosure-body settings-section-stack">
                            <div className="connector-form-grid">
                              <label>
                                <span>{t("settings.connectors.package.oauthDeviceScopesLabel")}</span>
                                <input
                                  type="text"
                                  value={authCodeScopes}
                                  disabled={formBusy || authCodeLogin.status === "waiting"}
                                  placeholder={t(
                                    "settings.connectors.package.oauthDeviceScopesPlaceholder",
                                  )}
                                  onChange={(event) => setAuthCodeScopes(event.target.value)}
                                />
                              </label>
                            </div>
                          </div>
                        </details>

                        {authCodeLogin.status === "starting" ? (
                          <p className="settings-muted" role="status">
                            {t("settings.connectors.package.oauthAuthCodeStarting")}
                          </p>
                        ) : null}

                        {authCodeLogin.status === "waiting" ||
                        authCodeLogin.status === "completing" ? (
                          <div className="settings-device-login-panel" role="status">
                            {authCodeLogin.status === "waiting" && authCodeLogin.error ? (
                              <div className="settings-error-banner" role="alert">
                                {authCodeLogin.error}
                              </div>
                            ) : null}
                            <p className="settings-muted">
                              <span>
                                {t("settings.connectors.package.oauthAuthCodeAuthorizationUrlLabel")}
                                :{" "}
                              </span>
                              <code>{authCodeLogin.authorizationUrl}</code>
                            </p>
                            <p className="settings-muted">
                              <span>
                                {t("settings.connectors.package.oauthAuthCodeExpiresAtLabel")}:{" "}
                              </span>
                              <code>{authCodeLogin.expiresAt}</code>
                            </p>
                            <div className="settings-inline-actions">
                              {safeVerificationUrl(authCodeLogin.authorizationUrl) ? (
                                <Button
                                  type="button"
                                  variant="secondary"
                                  onClick={() => {
                                    const target = safeVerificationUrl(
                                      authCodeLogin.authorizationUrl,
                                    );
                                    if (target) {
                                      window.open(target, "_blank", "noopener,noreferrer");
                                    }
                                  }}
                                >
                                  {t("settings.connectors.package.oauthAuthCodeOpenAuthorizationAction")}{" "}
                                  <ArrowRight size={14} aria-hidden="true" />
                                </Button>
                              ) : null}
                              <Button
                                type="button"
                                variant="ghost"
                                onClick={() => {
                                  if (navigator.clipboard?.writeText) {
                                    void navigator.clipboard
                                      .writeText(authCodeLogin.authorizationUrl)
                                      .then(() => setAuthCodeUrlCopied(true))
                                      .catch(() => {});
                                  }
                                }}
                              >
                                {authCodeUrlCopied ? (
                                  <Check size={14} aria-hidden="true" />
                                ) : (
                                  <Copy size={14} aria-hidden="true" />
                                )}
                                {authCodeUrlCopied
                                  ? t("settings.connectors.package.oauthAuthCodeUrlCopied")
                                  : t(
                                      "settings.connectors.package.oauthAuthCodeCopyAuthorizationUrlAction",
                                    )}
                              </Button>
                            </div>
                            <label>
                              <span>
                                {t("settings.connectors.package.oauthAuthCodeCallbackInputLabel")}
                              </span>
                              <input
                                type="text"
                                autoComplete="off"
                                value={authCodeCallbackInput}
                                disabled={authCodeLogin.status === "completing"}
                                placeholder={t(
                                  "settings.connectors.package.oauthAuthCodeCallbackInputPlaceholder",
                                )}
                                onChange={(event) => setAuthCodeCallbackInput(event.target.value)}
                              />
                            </label>
                            <p className="settings-muted">
                              {t("settings.connectors.package.oauthAuthCodeCallbackInputHint")}
                            </p>
                            <div className="settings-inline-actions">
                              <Button
                                type="button"
                                variant="secondary"
                                disabled={authCodeLogin.status === "completing"}
                                onClick={() => void handleCompleteAuthCodeLogin()}
                              >
                                <KeyRound size={14} aria-hidden="true" />
                                {authCodeLogin.status === "completing"
                                  ? t("settings.connectors.package.oauthAuthCodeCompleting")
                                  : t("settings.connectors.package.oauthAuthCodeCompleteAction")}
                              </Button>
                              <Button
                                type="button"
                                variant="outline"
                                disabled={authCodeLogin.status === "completing"}
                                onClick={() => {
                                  setAuthCodeCallbackInput("");
                                  setAuthCodeUrlCopied(false);
                                  setAuthCodeLogin({ status: "idle" });
                                }}
                              >
                                {t("settings.connectors.package.oauthAuthCodeResetAction")}
                              </Button>
                            </div>
                          </div>
                        ) : null}

                        {authCodeLogin.status === "idle" ||
                        authCodeLogin.status === "denied" ||
                        authCodeLogin.status === "expired" ||
                        authCodeLogin.status === "failed" ? (
                          <div className="settings-inline-actions">
                            <Button
                              type="button"
                              variant="secondary"
                              disabled={busy}
                              onClick={() => void handleStartAuthCodeLogin()}
                            >
                              <KeyRound size={14} aria-hidden="true" />
                              {authCodeLogin.status === "idle"
                                ? t("settings.connectors.package.oauthAuthCodeStartAction")
                                : t("settings.connectors.package.oauthAuthCodeRetryAction")}
                            </Button>
                            <Button
                              type="button"
                              variant="ghost"
                              disabled={busy}
                              onClick={onOpenCredentials}
                            >
                              {t("settings.connectors.package.openCredentialsAction")}
                            </Button>
                          </div>
                        ) : null}
                      </div>
                    ) : null}
                  </>
                ) : (
                  <>
                    <p className="settings-muted">
                      {t(
                        mcpPackage
                          ? mcpRequiresCredential
                            ? "settings.connectors.package.mcpProfileRequiredHint"
                            : "settings.connectors.package.mcpProfileOptionalHint"
                          : bearer
                            ? "settings.connectors.package.bearerProfileRequired"
                            : "settings.connectors.package.apiProfileRequired",
                      )}
                    </p>

                    <div className="settings-callout settings-section-stack">
                      <strong>{t("settings.connectors.package.createProfileHeading")}</strong>
                      {credentialError ? (
                        <div className="settings-error-banner">{credentialError}</div>
                      ) : null}
                      {credentialStatus ? <p className="settings-muted">{credentialStatus}</p> : null}
                      <div className="connector-form-grid">
                        <label>
                          <span>{t("settings.connectors.package.profileIdLabel")}</span>
                          <input
                            type="text"
                            value={newProfileId}
                            disabled={busy}
                            placeholder={mcpPackage ? `${pkg.id}-cred` : `${pkg.id}-${pkg.authType}`}
                            onChange={(event) => setNewProfileId(event.target.value)}
                          />
                        </label>
                        {fields.map((key) => {
                          const slot = mcpSlots.find((item) => item.name === key);
                          const fieldLabel = mcpPackage && slot
                            ? `${slot.name} → ${slot.env}`
                            : bearer
                              ? t("settings.connectors.package.tokenLabel")
                              : key;
                          return (
                            <label key={key}>
                              <span>{fieldLabel}</span>
                              <input
                                type="password"
                                autoComplete="off"
                                value={Object.hasOwn(values, key) ? values[key] : ""}
                                disabled={busy}
                                onChange={(event) => setValues({ ...values, [key]: event.target.value })}
                              />
                            </label>
                          );
                        })}
                      </div>
                      <div className="settings-inline-actions">
                        <Button
                          type="button"
                          variant="secondary"
                          disabled={busy}
                          onClick={() => void handleCreateCredential()}
                        >
                          <KeyRound size={14} aria-hidden="true" />
                          {credentialSaving
                            ? t("common.saving")
                            : t("settings.connectors.package.saveProfileAction")}
                        </Button>
                        <Button type="button" variant="ghost" disabled={busy} onClick={onOpenCredentials}>
                          {t("settings.connectors.package.openCredentialsAction")}
                        </Button>
                      </div>
                    </div>
                  </>
                )}
              </div>
            ) : null}
          </div>

          <div className="connector-modal-footer">
            <Button type="button" variant="secondary" disabled={closeBlocked} onClick={handleModalClose}>
              {t("common.cancel")}
            </Button>
            <Button type="submit" variant="accent" disabled={formBusy || unsupportedAuth}>
              {saving ? t("settings.connectors.package.saving") : t("settings.connectors.package.saveAction")}
            </Button>
          </div>
        </form>
      </div>
    </div>
  );
}

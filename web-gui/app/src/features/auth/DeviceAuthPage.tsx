import { useEffect, useState, type FormEvent } from "react";
import { ShieldAlert, Terminal } from "lucide-react";
import { useTranslation } from "react-i18next";

import holonMarkUrl from "../../assets/holon-mark.png";
import { Button } from "../../components/ui/Button";

interface AuthMethodPayload {
  mode?: string;
  device_login?: boolean;
}

interface DeviceLookupPayload {
  ok: boolean;
  confirmation_token: string;
  node_origin: string;
  user_id: string;
  display_name?: string | null;
  client_label: string;
  expires_at: string;
  shared_permissions_summary: string;
}

type AvailabilityState = "checking" | "available" | "unavailable" | "error";

export function DeviceAuthPage() {
  const { t } = useTranslation();
  const [availability, setAvailability] = useState<AvailabilityState>("checking");
  const [methodAttempt, setMethodAttempt] = useState(0);
  const [userCode, setUserCode] = useState("");
  const [pending, setPending] = useState<{ code: string; details: DeviceLookupPayload } | null>(null);
  const [result, setResult] = useState<"approved" | "denied" | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string>();

  useEffect(() => {
    const controller = new AbortController();
    setAvailability("checking");
    setError(undefined);
    void fetch("/api/auth/method", {
      signal: controller.signal,
      credentials: "include",
      headers: { Accept: "application/json" },
    })
      .then(async (response) => {
        if (!response.ok) throw new Error(t("auth.authMethodError"));
        const body = (await response.json()) as AuthMethodPayload;
        if (body.mode === "oidc" && body.device_login === true) {
          setAvailability("available");
        } else {
          setAvailability("unavailable");
        }
      })
      .catch(() => {
        if (!controller.signal.aborted) setAvailability("error");
      });
    return () => controller.abort();
  }, [methodAttempt]);

  async function lookupCode(event: FormEvent) {
    event.preventDefault();
    const trimmed = userCode.trim();
    if (!trimmed) return;
    setBusy(true);
    setError(undefined);
    try {
      const response = await fetch("/api/auth/device/lookup", {
        method: "POST",
        credentials: "include",
        headers: {
          "Content-Type": "application/json",
          Accept: "application/json",
        },
        body: JSON.stringify({ user_code: trimmed }),
      });
      if (response.status === 401) {
        window.location.replace("/login?return_to=%2Fdevice");
        return;
      }
      const payload = (await response.json().catch(() => ({}))) as Partial<DeviceLookupPayload> & {
        error?: string;
        message?: string;
      };
      if (!response.ok || !payload.ok || !payload.confirmation_token) {
        throw new Error(payload.error || payload.message || t("auth.deviceCodeInvalid"));
      }
      setPending({
        code: trimmed,
        details: payload as DeviceLookupPayload,
      });
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : t("auth.deviceCodeInvalid"));
    } finally {
      setBusy(false);
    }
  }

  async function submitDecision(decision: "approve" | "deny") {
    if (!pending) return;
    setBusy(true);
    setError(undefined);
    try {
      const response = await fetch("/api/auth/device/decision", {
        method: "POST",
        credentials: "include",
        headers: {
          "Content-Type": "application/json",
          Accept: "application/json",
        },
        body: JSON.stringify({
          user_code: pending.code,
          confirmation_token: pending.details.confirmation_token,
          decision,
        }),
      });
      if (response.status === 401) {
        window.location.replace("/login?return_to=%2Fdevice");
        return;
      }
      const payload = (await response.json().catch(() => ({}))) as {
        ok?: boolean;
        error?: string;
        message?: string;
      };
      if (!response.ok || !payload.ok) {
        throw new Error(payload.error || payload.message || t("auth.deviceDecisionError"));
      }
      setPending(null);
      setUserCode("");
      setResult(decision === "approve" ? "approved" : "denied");
    } catch (cause) {
      setError(cause instanceof Error ? cause.message : t("auth.deviceDecisionError"));
    } finally {
      setBusy(false);
    }
  }

  function resetFlow() {
    setPending(null);
    setResult(null);
    setUserCode("");
    setError(undefined);
  }

  return (
    <main className="login-page">
      <div className="login-shell">
        <div className="login-brand" aria-label="Holon">
          <img src={holonMarkUrl} alt="" />
          <span>Holon</span>
        </div>
        <section className="login-card" aria-labelledby="device-auth-title">
          <div className="login-card-header">
            <div>
              <h1 id="device-auth-title">{t("auth.deviceTitle")}</h1>
              <p className="login-description" role="status">
                {availability === "checking"
                  ? t("auth.checkingMethod")
                  : availability === "error"
                    ? t("auth.authMethodError")
                    : availability === "unavailable"
                      ? t("auth.deviceUnavailable")
                      : t("auth.deviceDescription")}
              </p>
            </div>
          </div>

          {availability === "error" ? (
            <Button variant="outline" onClick={() => setMethodAttempt((value) => value + 1)}>
              {t("connection.retry")}
            </Button>
          ) : null}

          {availability === "available" && !pending && !result ? (
            <form className="login-form" onSubmit={lookupCode}>
              <div className="login-field">
                <label htmlFor="device-user-code">{t("auth.deviceCodeLabel")}</label>
                <div className="login-input">
                  <Terminal size={17} aria-hidden="true" />
                  <input
                    id="device-user-code"
                    type="text"
                    value={userCode}
                    onChange={(event) => setUserCode(event.target.value)}
                    placeholder="XXXX-XXXX"
                    autoComplete="off"
                    spellCheck={false}
                    aria-describedby="device-code-hint"
                    autoFocus
                  />
                </div>
                <p id="device-code-hint">{t("auth.deviceCodeHint")}</p>
              </div>
              <Button
                className="login-submit"
                variant="accent"
                type="submit"
                disabled={busy || !userCode.trim()}
              >
                {busy ? t("auth.deviceVerifying") : t("auth.deviceContinue")}
              </Button>
              {error ? (
                <p className="login-error" role="alert">
                  {error}
                </p>
              ) : null}
            </form>
          ) : null}

          {availability === "available" && pending ? (
            <div className="device-auth-review">
              <dl className="device-auth-details">
                <div>
                  <dt>{t("auth.deviceNodeLabel")}</dt>
                  <dd>{pending.details.node_origin}</dd>
                </div>
                <div>
                  <dt>{t("auth.deviceIdentityLabel")}</dt>
                  <dd>
                    {pending.details.display_name
                      ? `${pending.details.display_name} (${pending.details.user_id})`
                      : pending.details.user_id}
                  </dd>
                </div>
                <div>
                  <dt>{t("auth.deviceClientLabel")}</dt>
                  <dd>{pending.details.client_label}</dd>
                </div>
                <div>
                  <dt>{t("auth.deviceSharedPermissionsLabel")}</dt>
                  <dd>{pending.details.shared_permissions_summary}</dd>
                </div>
                <div>
                  <dt>{t("auth.deviceExpiresLabel")}</dt>
                  <dd>{pending.details.expires_at}</dd>
                </div>
              </dl>

              <div className="device-auth-warning" role="note">
                <ShieldAlert size={16} aria-hidden="true" />
                <span>{t("auth.deviceConfirmWarning")}</span>
              </div>

              {error ? (
                <p className="login-error" role="alert">
                  {error}
                </p>
              ) : null}

              <div className="device-auth-actions">
                <Button
                  variant="accent"
                  type="button"
                  disabled={busy}
                  onClick={() => void submitDecision("approve")}
                >
                  {t("auth.deviceApprove")}
                </Button>
                <Button
                  variant="outline"
                  type="button"
                  disabled={busy}
                  onClick={() => void submitDecision("deny")}
                >
                  {t("auth.deviceDeny")}
                </Button>
              </div>
            </div>
          ) : null}

          {availability === "available" && result ? (
            <div className="device-auth-result">
              <p role="status">
                {result === "approved" ? t("auth.deviceApproved") : t("auth.deviceDenied")}
              </p>
              <div className="device-auth-actions">
                <Button variant="outline" type="button" onClick={resetFlow}>
                  {t("auth.deviceAnother")}
                </Button>
                <a className="login-action" href="/">
                  {t("auth.deviceReturnHome")}
                </a>
              </div>
            </div>
          ) : null}
        </section>
        <div className="login-site">
          <span>{t("connection.currentServer")}</span>
          <span className="site-address">{window.location.host}</span>
        </div>
      </div>
    </main>
  );
}

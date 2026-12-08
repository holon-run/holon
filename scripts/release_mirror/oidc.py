"""Use the protected mirror job's GitHub identity for STS or a claims-only rehearsal."""

import base64
import http.client
import json
import re
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from urllib.parse import urlencode, urlsplit

from .sync import MirrorError


ISSUER = "https://token.actions.githubusercontent.com"
REPOSITORY = "holon-run/holon"
REF = "refs/heads/main"
PRODUCTION = "aliyun-oss"
MANUAL = "aliyun-oss-manual"
REHEARSAL = "aliyun-oss-rehearsal"
AUDIENCE = "holon-cn-release-mirror"
WORKFLOW_REF = f"{REPOSITORY}/.github/workflows/release-mirror.yml@{REF}"
STS_HOST = "sts.aliyuncs.com"
HTTP_TIMEOUT = 30
CLAIMS_ONLY_FIELDS = (
    "iss", "aud", "sub", "ref", "environment", "workflow_ref", "job_workflow_ref",
    "workflow", "repository", "repository_id", "repository_owner_id", "ref_type", "event_name",
)


@dataclass(frozen=True, repr=False)
class Session:
    key_id: str
    secret: str
    token: str
    expires: datetime

    def require_live(self, now):
        if self.expires <= now + timedelta(seconds=HTTP_TIMEOUT):
            raise MirrorError("OSS: short-lived session expired or too close to expiry")


def json_request(host, method, path, headers, body=None):
    # Direct TLS: no redirects, ambient proxy configuration, CLI or step outputs.
    conn = http.client.HTTPSConnection(host, timeout=HTTP_TIMEOUT)
    try:
        conn.request(method, path, body=body, headers=headers)
        with conn.getresponse() as response:
            if response.status != 200:
                raise ValueError
            data = response.read(65537)
        if len(data) > 65536:
            raise ValueError
        return json.loads(data)
    finally:
        conn.close()


def environment_for(target, event_name):
    # Closed mapping mirroring the workflow's `environment:` expression. A
    # surviving (target, trigger) pair resolves to a pre-created,
    # branch-pinned environment; anything else fails closed before any
    # token request.
    if target == REHEARSAL and event_name in ("workflow_run", "workflow_dispatch"):
        return REHEARSAL
    if target == PRODUCTION:
        if event_name == "workflow_dispatch":
            return MANUAL
        if event_name == "workflow_run":
            return PRODUCTION
    raise MirrorError("OIDC: unsupported mirror target or trigger event")


def _github_identity(env, audience, environment, request, now):
    if (
        env.get("GITHUB_ACTIONS") != "true"
        or env.get("GITHUB_REPOSITORY") != REPOSITORY
        or env.get("GITHUB_REF") != REF
        or env.get("GITHUB_REF_PROTECTED") != "true"
        or env.get("GITHUB_WORKFLOW_REF") != WORKFLOW_REF
        or env.get("GITHUB_EVENT_NAME") not in {"workflow_run", "workflow_dispatch"}
    ):
        raise MirrorError("OIDC: mirror must run from its trusted main workflow")
    try:
        url = urlsplit(env["ACTIONS_ID_TOKEN_REQUEST_URL"])
        if (
            url.scheme != "https"
            or not re.fullmatch(r"[a-z0-9.-]+\.actions\.githubusercontent\.com", url.netloc)
            or not url.path.startswith("/")
            or url.fragment
        ):
            raise ValueError
        query = urlencode({"audience": audience})
        path = url.path + "?" + (url.query + "&" if url.query else "") + query
        token = request(url.netloc, "GET", path, {
            "Authorization": "Bearer " + env["ACTIONS_ID_TOKEN_REQUEST_TOKEN"],
        })["value"]
        if not re.fullmatch(r"[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+\.[A-Za-z0-9_-]+", token):
            raise ValueError
        data = token.split(".")[1]
        claims = json.loads(base64.urlsafe_b64decode(data + "=" * (-len(data) % 4)))
        # These checks reject wiring mistakes. Only RAM validates the signature during exchange.
        if any(claims[k] != v for k, v in {
            "iss": ISSUER, "aud": audience, "ref": REF,
            "repository": REPOSITORY, "environment": environment,
            "workflow_ref": WORKFLOW_REF,
        }.items()) or type(claims["exp"]) is not int or claims["exp"] <= now.timestamp():
            raise ValueError
        return token, claims
    except (OSError, http.client.HTTPException, ValueError, TypeError, KeyError):
        raise MirrorError("OIDC: token request or trusted claim check failed") from None


def github_token(env, audience, environment, request, now):
    token, claims = _github_identity(env, audience, environment, request, now)
    # Platform default subject: environment-scoped, no ref or workflow_ref suffix.
    if claims.get("sub") != f"repo:{REPOSITORY}:environment:{environment}":
        raise MirrorError("OIDC: token request or trusted claim check failed")
    return token


def collect_rehearsal_claims(env, target, *, request=None, clock=lambda: datetime.now(timezone.utc)):
    if target != REHEARSAL or env.get("GITHUB_EVENT_NAME") != "workflow_dispatch":
        raise MirrorError("OIDC: claims-only requires a manual rehearsal")
    if env.get("HOLON_OSS_REHEARSAL_PROTECTED_READY") != "1":
        raise MirrorError("OIDC: protected rehearsal environment setup not confirmed")
    request_token = env.get("ACTIONS_ID_TOKEN_REQUEST_TOKEN", "")
    if not request_token.strip():
        raise MirrorError("OIDC: missing runner token request credential")

    token, claims = _github_identity(env, AUDIENCE, REHEARSAL, request or json_request, clock())
    # Observe the actual subject, even when it differs from the default STS expects.
    if "sub" not in claims:
        raise MirrorError("OIDC: missing subject claim")
    sensitive = (token, token.rsplit(".", 1)[-1], request_token)
    projected = {}
    for name in CLAIMS_ONLY_FIELDS:
        if name not in claims:
            continue
        value = claims[name]
        if (not isinstance(value, str) or not value or not value.isprintable()
                or any(secret in value for secret in sensitive)):
            raise MirrorError("OIDC: invalid claims-only metadata")
        projected[name] = value
    return projected


def open_session(env, target, *, request=json_request, clock=lambda: datetime.now(timezone.utc)):
    environment = environment_for(target, env.get("GITHUB_EVENT_NAME"))
    namespace = "HOLON_OSS_" if target == PRODUCTION else "HOLON_OSS_REHEARSAL_"
    audience = env.get(namespace + "OIDC_AUDIENCE", "")
    role = env.get(namespace + "ROLE_ARN", "")
    provider = env.get(namespace + "OIDC_PROVIDER_ARN", "")
    if env.get(namespace + "PROTECTED_READY") != "1":
        raise MirrorError("OIDC: protected environment and trusted subject setup not confirmed")
    role_match = re.fullmatch(r"acs:ram::([0-9]+):role/[a-zA-Z0-9_.-]+", role)
    if (
        audience != AUDIENCE
        or not role_match
        or not re.fullmatch(rf"acs:ram::{role_match[1]}:oidc-provider/[a-zA-Z0-9_.-]+", provider)
    ):
        raise MirrorError("OIDC: explicit audience, provider and role configuration required")
    token = github_token(env, audience, environment, request, clock())
    try:
        rpc = urlencode({
            "Action": "AssumeRoleWithOIDC", "Version": "2015-04-01", "Format": "JSON",
            "Timestamp": clock().strftime("%Y-%m-%dT%H:%M:%SZ"),
        })
        data = request(STS_HOST, "POST", "/?" + rpc, {
            "Content-Type": "application/x-www-form-urlencoded",
        }, urlencode({
            "OIDCProviderArn": provider, "RoleArn": role, "OIDCToken": token,
            "RoleSessionName": "holon-release-mirror", "DurationSeconds": 2700,
        }).encode("ascii"))["Credentials"]
        key_id, secret, security_token = (
            data["AccessKeyId"], data["AccessKeySecret"], data["SecurityToken"],
        )
        if not (
            re.fullmatch(r"[a-zA-Z0-9._-]+", key_id)
            and all(isinstance(s, str) and s and s.isascii() and s.isprintable()
                    for s in (secret, security_token))
        ):
            raise ValueError
        session = Session(key_id, secret, security_token, datetime.strptime(
            data["Expiration"], "%Y-%m-%dT%H:%M:%SZ",
        ).replace(tzinfo=timezone.utc))
        session.require_live(clock())
        return session
    except (OSError, http.client.HTTPException, ValueError, TypeError, KeyError):
        raise MirrorError("STS: role exchange failed or returned invalid credentials") from None

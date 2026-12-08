"""Exchange only this protected mirror job's GitHub identity for in-memory STS."""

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
REHEARSAL = "aliyun-oss-rehearsal"
AUDIENCE = "holon-cn-release-mirror"
WORKFLOW_REF = f"{REPOSITORY}/.github/workflows/release-mirror.yml@{REF}"
STS_HOST = "sts.aliyuncs.com"
HTTP_TIMEOUT = 30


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


def github_token(env, audience, environment, request, now, subject_mode):
    if (
        env.get("GITHUB_ACTIONS") != "true"
        or env.get("GITHUB_REPOSITORY") != REPOSITORY
        or env.get("GITHUB_REF") != REF
        or env.get("GITHUB_REF_PROTECTED") != "true"
        or env.get("GITHUB_WORKFLOW_REF") != WORKFLOW_REF
        or env.get("GITHUB_EVENT_NAME") not in {"workflow_run", "workflow_dispatch"}
    ):
        raise MirrorError("OIDC: mirror must run from its trusted main workflow")
    subject = f"repo:{REPOSITORY}:environment:{environment}"
    if subject_mode == "workflow":
        # GitHub subject template: repo, context, ref, workflow_ref.
        subject += f":ref:{REF}:workflow_ref:{WORKFLOW_REF}"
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
        # These checks reject wiring mistakes before exchange. RAM validates the signature.
        if any(claims[k] != v for k, v in {
            "iss": ISSUER, "aud": audience, "sub": subject, "ref": REF,
            "repository": REPOSITORY, "environment": environment,
            "workflow_ref": WORKFLOW_REF,
        }.items()) or type(claims["exp"]) is not int or claims["exp"] <= now.timestamp():
            raise ValueError
        return token
    except (OSError, http.client.HTTPException, ValueError, TypeError, KeyError):
        raise MirrorError("OIDC: token request or trusted claim check failed") from None


def open_session(env, environment, *, request=json_request, clock=lambda: datetime.now(timezone.utc)):
    if environment not in {PRODUCTION, REHEARSAL}:
        raise MirrorError("OIDC: unsupported mirror environment")
    namespace = "HOLON_OSS_" if environment == PRODUCTION else "HOLON_OSS_REHEARSAL_"
    audience = env.get(namespace + "OIDC_AUDIENCE", "")
    role = env.get(namespace + "ROLE_ARN", "")
    provider = env.get(namespace + "OIDC_PROVIDER_ARN", "")
    subject_mode = env.get(namespace + "OIDC_SUBJECT_MODE", "")
    if (
        env.get(namespace + "PROTECTED_READY") != "1"
        or (environment == PRODUCTION and subject_mode != "workflow")
        or (environment == REHEARSAL and subject_mode not in {"environment", "workflow"})
    ):
        raise MirrorError("OIDC: protected environment and trusted subject setup not confirmed")
    role_match = re.fullmatch(r"acs:ram::([0-9]+):role/[a-zA-Z0-9_.-]+", role)
    if (
        audience != AUDIENCE
        or not role_match
        or not re.fullmatch(rf"acs:ram::{role_match[1]}:oidc-provider/[a-zA-Z0-9_.-]+", provider)
    ):
        raise MirrorError("OIDC: explicit audience, provider and role configuration required")
    token = github_token(env, audience, environment, request, clock(), subject_mode)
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

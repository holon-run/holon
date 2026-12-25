//! Transport security for remote Holon connections:
//! - HTTPS and loopback HTTP are allowed by default (tunnels never inherit local Unix trust).
//! - LAN/private HTTP (including hostnames resolving exclusively to private/loopback IPs)
//!   requires explicit per-profile, per-origin confirmation.
//! - Public HTTP, mixed public+private DNS resolution, DNS drift to public IPs on reconnect,
//!   HTTP downgrade redirects, and cross-origin redirects are rejected before credentials leave.

use std::{
    fmt,
    future::Future,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    pin::Pin,
};

use anyhow::{bail, Context, Result};
use holon_config::{normalize_profile_origin, NormalizedOrigin};
use reqwest::{header::LOCATION, redirect::Policy, StatusCode};

use crate::TuiNetworkPolicy;

/// Classification of a single resolved IP address for plaintext HTTP safety.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpClass {
    Loopback,
    LanPrivate,
    Public,
    Unspecified,
}

/// Classify an IP address, unwrapping IPv4-mapped IPv6 (`::ffff:a.b.c.d`) first.
pub fn classify_ip(ip: IpAddr) -> IpClass {
    match ip {
        IpAddr::V4(v4) => classify_ipv4(v4),
        IpAddr::V6(v6) => {
            if let Some(mapped) = v6.to_ipv4_mapped() {
                return classify_ipv4(mapped);
            }
            classify_ipv6(v6)
        }
    }
}

fn classify_ipv4(ip: Ipv4Addr) -> IpClass {
    if ip.is_unspecified() {
        return IpClass::Unspecified;
    }
    if ip.is_loopback() {
        return IpClass::Loopback;
    }
    let octets = ip.octets();
    // RFC 1918 private (10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16),
    // RFC 6598 CGNAT / Tailscale (100.64.0.0/10),
    // RFC 3927 link-local (169.254.0.0/16).
    let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
    if ip.is_private() || ip.is_link_local() || is_cgnat {
        return IpClass::LanPrivate;
    }
    IpClass::Public
}

fn classify_ipv6(ip: Ipv6Addr) -> IpClass {
    if ip.is_unspecified() {
        return IpClass::Unspecified;
    }
    if ip.is_loopback() {
        return IpClass::Loopback;
    }
    let seg0 = ip.segments()[0];
    // RFC 4193 Unique Local Address (fc00::/7, including Tailscale fd7a::/48)
    // and RFC 4291 Link-Local Unicast (fe80::/10).
    let is_ula = (seg0 & 0xfe00) == 0xfc00;
    let is_link_local = (seg0 & 0xffc0) == 0xfe80;
    if is_ula || is_link_local {
        return IpClass::LanPrivate;
    }
    IpClass::Public
}

/// Pluggable DNS resolver so production uses system resolution and tests can inject
/// deterministic private, mixed, public, or drifting DNS answers.
pub trait HostResolver: Send + Sync {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>>> + Send + 'a>>;
}

/// Default production DNS resolver backed by `tokio::net::lookup_host`.
#[derive(Debug, Default, Clone, Copy)]
pub struct SystemHostResolver;

impl HostResolver for SystemHostResolver {
    fn resolve<'a>(
        &'a self,
        host: &'a str,
        port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>>> + Send + 'a>> {
        Box::pin(async move {
            let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
                .await
                .with_context(|| format!("failed to resolve host {host:?}"))?
                .collect();
            Ok(addrs)
        })
    }
}

/// Evaluated transport category for a normalized origin.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetTransportKind {
    Https,
    LoopbackHttp,
    LanHttp,
}

/// Result of validating an origin against DNS and plaintext HTTP transport policy.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ValidatedTarget {
    pub origin: NormalizedOrigin,
    pub kind: TargetTransportKind,
    /// Validated destination socket addresses (populated for `http://` targets and pinned into reqwest).
    pub resolved: Vec<SocketAddr>,
}

/// Typed error raised when a LAN/private HTTP target lacks explicit confirmation for this profile + origin.
#[derive(Debug, Clone)]
pub struct LanHttpConfirmationRequired {
    pub origin: NormalizedOrigin,
    pub resolved: Vec<SocketAddr>,
}

impl fmt::Display for LanHttpConfirmationRequired {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(
            f,
            "plaintext LAN HTTP to {} requires explicit confirmation for this profile and address",
            self.origin
        )
    }
}

impl std::error::Error for LanHttpConfirmationRequired {}

/// Typed error raised when an HTTP redirect is refused (downgrade or cross-origin or unexpected).
#[derive(Debug, Clone)]
pub struct RedirectRefusedError {
    pub origin: String,
    pub status: u16,
    pub location: Option<String>,
    pub reason: String,
}

impl fmt::Display for RedirectRefusedError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}", self.reason)
    }
}

impl std::error::Error for RedirectRefusedError {}

/// Evaluate transport security for `origin`.
/// - `https://`: allowed immediately without LAN restrictions.
/// - `http://`: resolves host (or parses literal IP), verifies EVERY resolved IP is non-public
///   and non-unspecified, and classifies as `LoopbackHttp` (all loopback) or `LanHttp` (private/mixed-loopback).
///   Any public IP (pure public or mixed private+public) is rejected.
pub async fn evaluate_origin_transport(
    origin: &NormalizedOrigin,
    resolver: &dyn HostResolver,
) -> Result<ValidatedTarget> {
    if origin.is_https() {
        return Ok(ValidatedTarget {
            origin: origin.clone(),
            kind: TargetTransportKind::Https,
            resolved: Vec::new(),
        });
    }

    let resolved = if let Some(ip) = origin.literal_ip() {
        vec![SocketAddr::new(ip, origin.effective_port)]
    } else {
        resolver
            .resolve(origin.host_for_dial(), origin.effective_port)
            .await?
    };

    if resolved.is_empty() {
        bail!(
            "cannot verify plaintext HTTP target {}: host resolved to no addresses",
            origin
        );
    }

    let mut saw_lan_private = false;
    let mut public_ips = Vec::new();
    for addr in &resolved {
        match classify_ip(addr.ip()) {
            IpClass::Loopback => {}
            IpClass::LanPrivate => {
                saw_lan_private = true;
            }
            IpClass::Unspecified => {
                bail!(
                    "plaintext HTTP target {} resolved to unspecified address {}; refusing connection",
                    origin,
                    addr.ip()
                );
            }
            IpClass::Public => {
                public_ips.push(addr.ip().to_string());
            }
        }
    }

    if !public_ips.is_empty() {
        let joined = public_ips.join(", ");
        bail!(
            "plaintext HTTP to {} is forbidden because it resolves to public address(es) [{}]; use HTTPS instead",
            origin,
            joined
        );
    }

    let kind = if saw_lan_private {
        TargetTransportKind::LanHttp
    } else {
        TargetTransportKind::LoopbackHttp
    };

    Ok(ValidatedTarget {
        origin: origin.clone(),
        kind,
        resolved,
    })
}

/// Enforce LAN HTTP confirmation policy before any request or credential is sent.
pub fn enforce_lan_http_confirmation(
    target: &ValidatedTarget,
    confirmed_for_origin: bool,
) -> Result<()> {
    if target.kind == TargetTransportKind::LanHttp && !confirmed_for_origin {
        return Err(LanHttpConfirmationRequired {
            origin: target.origin.clone(),
            resolved: target.resolved.clone(),
        }
        .into());
    }
    Ok(())
}

/// Human-readable plaintext LAN HTTP warning showing normalized destination and explicit risks.
pub fn format_lan_http_warning(origin: &NormalizedOrigin, resolved: &[SocketAddr]) -> String {
    let addrs = resolved
        .iter()
        .map(|addr| addr.ip().to_string())
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        "WARNING: Plaintext LAN HTTP target: {origin} (resolved: {addrs})\n\
         Pairing tickets, Holon Sessions, static Tokens, and business data sent over HTTP \
         can be eavesdropped or tampered with on the network.\n\
         Prefer HTTPS (for example Tailscale Serve) whenever available.\n\
         Confirmation applies only to this profile and this exact address."
    )
}

/// Build a `reqwest::Client` that NEVER follows redirects automatically (so credentials are never
/// forwarded across origins or downgraded to HTTP) and pins validated DNS addresses for `http://`.
pub fn build_pinned_http_client(
    target: &ValidatedTarget,
    policy: TuiNetworkPolicy,
) -> Result<reqwest::Client> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(policy.connect_timeout)
        .redirect(Policy::none())
        .retry(reqwest::retry::never());

    // Pin the exact DNS answers validated by `evaluate_origin_transport` so there is no
    // TOCTOU / DNS-rebinding gap between validation and dialing.
    if target.origin.is_http()
        && target.origin.literal_ip().is_none()
        && !target.resolved.is_empty()
    {
        builder = builder.resolve_to_addrs(target.origin.host_for_dial(), &target.resolved);
    }

    builder
        .build()
        .context("failed to build remote HTTP client")
}

/// Reject any 3xx redirect response so credentials are never forwarded cross-origin or downgraded.
pub fn reject_redirect_if_present(
    origin: &NormalizedOrigin,
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Result<()> {
    if !status.is_redirection() {
        return Ok(());
    }
    let raw_location = headers
        .get(LOCATION)
        .and_then(|value| value.to_str().ok())
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(ToOwned::to_owned);

    let sanitized_location = raw_location.as_deref().map(sanitize_location_for_error);

    let reason = if let Some(location) = raw_location.as_deref() {
        if let Ok(base) = url::Url::parse(origin.as_str()) {
            if let Ok(resolved) = base.join(location) {
                let target_origin_str = match resolved.port() {
                    Some(port) => format!(
                        "{}://{}:{}",
                        resolved.scheme(),
                        resolved.host_str().unwrap_or(""),
                        port
                    ),
                    None => format!(
                        "{}://{}",
                        resolved.scheme(),
                        resolved.host_str().unwrap_or("")
                    ),
                };
                let target_origin = normalize_profile_origin(&target_origin_str).ok();
                if origin.is_https() && resolved.scheme() == "http" {
                    format!(
                        "refused HTTP downgrade redirect ({}) from {} to {}; credentials were not sent to redirect target",
                        status.as_u16(),
                        origin,
                        target_origin
                            .as_ref()
                            .map(NormalizedOrigin::as_str)
                            .unwrap_or("http://<redacted>")
                    )
                } else if target_origin
                    .as_ref()
                    .is_none_or(|target| target.canonical != origin.canonical)
                {
                    format!(
                        "refused cross-origin redirect ({}) from {} to {}; credentials are never forwarded across origins",
                        status.as_u16(),
                        origin,
                        target_origin
                            .as_ref()
                            .map(NormalizedOrigin::as_str)
                            .unwrap_or("<other-origin>")
                    )
                } else {
                    format!(
                        "refused unexpected HTTP redirect ({}) from {} (redirects are disabled for remote control requests)",
                        status.as_u16(),
                        origin
                    )
                }
            } else {
                format!(
                    "refused HTTP redirect ({}) from {} to invalid Location",
                    status.as_u16(),
                    origin
                )
            }
        } else {
            format!(
                "refused HTTP redirect ({}) from {}",
                status.as_u16(),
                origin
            )
        }
    } else {
        format!(
            "refused HTTP redirect ({}) from {} without Location header",
            status.as_u16(),
            origin
        )
    };

    Err(RedirectRefusedError {
        origin: origin.canonical.clone(),
        status: status.as_u16(),
        location: sanitized_location,
        reason,
    }
    .into())
}

fn sanitize_location_for_error(raw: &str) -> String {
    // Strip query and fragment so redirect Location values never leak tokens or tickets.
    raw.split(['?', '#']).next().unwrap_or("").to_string()
}

#[cfg(test)]
mod tests;

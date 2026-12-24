use std::{
    collections::VecDeque,
    net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr},
    sync::Mutex,
};

use super::*;
use anyhow::anyhow;

struct StaticResolver {
    answers: Mutex<VecDeque<Result<Vec<SocketAddr>>>>,
}

impl StaticResolver {
    fn from_ips(runs: Vec<Vec<IpAddr>>) -> Self {
        let answers = runs
            .into_iter()
            .map(|ips| {
                Ok(ips
                    .into_iter()
                    .map(|ip| SocketAddr::new(ip, 7878))
                    .collect())
            })
            .collect();
        Self {
            answers: Mutex::new(answers),
        }
    }
}

impl HostResolver for StaticResolver {
    fn resolve<'a>(
        &'a self,
        _host: &'a str,
        _port: u16,
    ) -> Pin<Box<dyn Future<Output = Result<Vec<SocketAddr>>> + Send + 'a>> {
        let next = self
            .answers
            .lock()
            .unwrap()
            .pop_front()
            .unwrap_or_else(|| Err(anyhow!("no more mock DNS answers")));
        Box::pin(async move { next })
    }
}

#[test]
fn ip_classification_covers_loopback_lan_cgnat_ula_v4mapped_and_public() {
    assert_eq!(
        classify_ip(IpAddr::V4(Ipv4Addr::LOCALHOST)),
        IpClass::Loopback
    );
    assert_eq!(
        classify_ip(IpAddr::V6(Ipv6Addr::LOCALHOST)),
        IpClass::Loopback
    );
    assert_eq!(
        classify_ip("::ffff:127.0.0.1".parse().unwrap()),
        IpClass::Loopback
    );

    for lan in [
        "10.0.0.5",
        "172.16.0.1",
        "192.168.1.10",
        "100.64.0.1",
        "100.127.255.254",
        "169.254.1.2",
        "fc00::1",
        "fd7a:115c:a1e0::1",
        "fe80::1",
        "::ffff:192.168.1.10",
        "::ffff:100.64.0.1",
    ] {
        assert_eq!(
            classify_ip(lan.parse().unwrap()),
            IpClass::LanPrivate,
            "expected LanPrivate for {lan}"
        );
    }

    for public in [
        "93.184.216.34",
        "8.8.8.8",
        "100.128.0.1",
        "2606:2800:220:1::1",
        "::ffff:8.8.8.8",
    ] {
        assert_eq!(
            classify_ip(public.parse().unwrap()),
            IpClass::Public,
            "expected Public for {public}"
        );
    }

    assert_eq!(
        classify_ip(IpAddr::V4(Ipv4Addr::UNSPECIFIED)),
        IpClass::Unspecified
    );
    assert_eq!(
        classify_ip(IpAddr::V6(Ipv6Addr::UNSPECIFIED)),
        IpClass::Unspecified
    );
}

#[tokio::test]
async fn evaluates_https_loopback_lan_mixed_public_and_dns_drift() {
    let https = normalize_profile_origin("https://server.example.com").unwrap();
    let resolver = StaticResolver::from_ips(vec![]);
    let target = evaluate_origin_transport(&https, &resolver).await.unwrap();
    assert_eq!(target.kind, TargetTransportKind::Https);
    enforce_lan_http_confirmation(&target, false).unwrap();

    let loopback = normalize_profile_origin("http://127.0.0.1:7878").unwrap();
    let target = evaluate_origin_transport(&loopback, &resolver)
        .await
        .unwrap();
    assert_eq!(target.kind, TargetTransportKind::LoopbackHttp);
    enforce_lan_http_confirmation(&target, false).unwrap();

    let lan_ip = normalize_profile_origin("http://192.168.1.10:7878").unwrap();
    let target = evaluate_origin_transport(&lan_ip, &resolver).await.unwrap();
    assert_eq!(target.kind, TargetTransportKind::LanHttp);
    assert!(enforce_lan_http_confirmation(&target, false).is_err());
    enforce_lan_http_confirmation(&target, true).unwrap();

    let public_ip = normalize_profile_origin("http://93.184.216.34:7878").unwrap();
    assert!(evaluate_origin_transport(&public_ip, &resolver)
        .await
        .is_err());

    // Hostname resolving to private IP, then mixed private+public, then drifting to public.
    let lan_host = normalize_profile_origin("http://lab.internal:7878").unwrap();
    let drifting = StaticResolver::from_ips(vec![
        vec!["192.168.1.20".parse().unwrap()],
        vec![
            "192.168.1.20".parse().unwrap(),
            "93.184.216.34".parse().unwrap(),
        ],
        vec!["8.8.8.8".parse().unwrap()],
    ]);
    let first = evaluate_origin_transport(&lan_host, &drifting)
        .await
        .unwrap();
    assert_eq!(first.kind, TargetTransportKind::LanHttp);
    assert!(evaluate_origin_transport(&lan_host, &drifting)
        .await
        .is_err());
    assert!(evaluate_origin_transport(&lan_host, &drifting)
        .await
        .is_err());
}

#[test]
fn redirect_check_rejects_downgrade_and_cross_origin_without_leaking_query() {
    let https = normalize_profile_origin("https://lab.example.com").unwrap();
    let mut headers = reqwest::header::HeaderMap::new();
    headers.insert(
        LOCATION,
        "http://lab.example.com/api/handshake?secret=xyz"
            .parse()
            .unwrap(),
    );
    let err = reject_redirect_if_present(&https, StatusCode::FOUND, &headers)
        .unwrap_err()
        .to_string();
    assert!(err.contains("downgrade"));
    assert!(!err.contains("secret=xyz"));

    let mut cross_headers = reqwest::header::HeaderMap::new();
    cross_headers.insert(LOCATION, "https://evil.example.com/api".parse().unwrap());
    let err = reject_redirect_if_present(&https, StatusCode::TEMPORARY_REDIRECT, &cross_headers)
        .unwrap_err()
        .to_string();
    assert!(err.contains("cross-origin"));
}

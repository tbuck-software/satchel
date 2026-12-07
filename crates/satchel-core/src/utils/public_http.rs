//! Public HTTPS requests to targets supplied by mail senders.

use reqwest::Url;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
#[error("public HTTPS request rejected")]
pub struct PublicHttpError;

/// Why a target was refused: it is not public, or its name did not resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PublicTargetError {
    #[error("target is not a public address")]
    Rejected,
    #[error("target did not resolve")]
    LookupFailed,
}

impl From<PublicHttpError> for PublicTargetError {
    fn from(_: PublicHttpError) -> Self {
        Self::Rejected
    }
}

impl From<PublicTargetError> for PublicHttpError {
    fn from(_: PublicTargetError) -> Self {
        PublicHttpError
    }
}

/// Scheme, port and literal host of a one-click POST target.
///
/// Only https on its default port: plain http offers nothing to verify, and a
/// non-standard port is how a header points at a service that never expected
/// to hear from a browser.
pub fn is_public_https_target(url: &Url) -> Result<(), PublicHttpError> {
    if url.scheme() != "https" || !url.username().is_empty() || url.password().is_some() {
        return Err(PublicHttpError);
    }
    if url.port().is_some_and(|port| port != 443) {
        return Err(PublicHttpError);
    }
    is_public_host(url)
}

/// Rejects a host that already names something unreachable from the internet.
/// A domain name passes here and is checked again after resolution.
pub fn is_public_host(url: &Url) -> Result<(), PublicHttpError> {
    let Some(host) = url.host_str() else {
        return Err(PublicHttpError);
    };
    let literal = host.trim_matches(['[', ']']);
    if let Ok(addr) = literal.parse::<IpAddr>() {
        return ensure_globally_routable(addr);
    }
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    if name == "localhost" || name.ends_with(".localhost") {
        return Err(PublicHttpError);
    }
    Ok(())
}

pub async fn resolves_to_public_addresses_only(url: &Url) -> Result<(), PublicHttpError> {
    public_addresses(url).await.map(|_| ()).map_err(Into::into)
}

async fn public_addresses(url: &Url) -> Result<Vec<std::net::SocketAddr>, PublicTargetError> {
    is_public_host(url)?;
    let host = url
        .host_str()
        .ok_or(PublicTargetError::Rejected)?
        .trim_matches(['[', ']']);
    let addresses: Vec<_> = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, url.port_or_known_default().unwrap_or(443))),
    )
    .await
    .map_err(|_| PublicTargetError::LookupFailed)?
    .map_err(|_| PublicTargetError::LookupFailed)?
    .collect();
    if addresses.is_empty() {
        return Err(PublicTargetError::LookupFailed);
    }
    ensure_all_public(&addresses)?;
    Ok(addresses)
}

/// One private answer among public ones is enough to reject: the dialer could
/// pick it.
fn ensure_all_public(addresses: &[std::net::SocketAddr]) -> Result<(), PublicHttpError> {
    addresses
        .iter()
        .try_for_each(|address| ensure_globally_routable(address.ip()))
}

/// Pin the checked answers so DNS cannot rebind between validation and dialing.
pub async fn client(url: &Url, timeout: Duration) -> Result<reqwest::Client, PublicHttpError> {
    is_public_https_target(url)?;
    let addresses = public_addresses(url).await?;
    pinned_client(url, &addresses, timeout, true)
}

/// Client for one hop of a feed fetch: http or https, any port, public hosts
/// only. Redirects are off; the caller follows them and asks for a new client
/// per hop, so every target is checked and pinned on its own.
pub async fn public_feed_client(
    url: &Url,
    timeout: Duration,
) -> Result<reqwest::Client, PublicTargetError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(PublicTargetError::Rejected);
    }
    let addresses = public_addresses(url).await?;
    Ok(pinned_client(url, &addresses, timeout, false)?)
}

fn pinned_client(
    url: &Url,
    addresses: &[std::net::SocketAddr],
    timeout: Duration,
    https_only: bool,
) -> Result<reqwest::Client, PublicHttpError> {
    guarded_builder(timeout)
        .https_only(https_only)
        .resolve_to_addrs(
            url.host_str()
                .ok_or(PublicHttpError)?
                .trim_matches(['[', ']']),
            addresses,
        )
        .build()
        .map_err(|_| PublicHttpError)
}

fn guarded_builder(timeout: Duration) -> reqwest::ClientBuilder {
    super::http::client_builder()
        .https_only(true)
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(timeout)
}

pub async fn read_limited(
    mut response: reqwest::Response,
    limit: usize,
) -> Result<Vec<u8>, PublicHttpError> {
    if response
        .content_length()
        .is_some_and(|size| size > limit as u64)
    {
        return Err(PublicHttpError);
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await.map_err(|_| PublicHttpError)? {
        if chunk.len() > limit.saturating_sub(bytes.len()) {
            return Err(PublicHttpError);
        }
        bytes.extend_from_slice(&chunk);
    }
    Ok(bytes)
}

fn ensure_globally_routable(addr: IpAddr) -> Result<(), PublicHttpError> {
    let routable = match addr {
        IpAddr::V4(ip) => is_globally_routable_v4(ip),
        IpAddr::V6(ip) => is_globally_routable_v6(ip),
    };
    if routable {
        Ok(())
    } else {
        Err(PublicHttpError)
    }
}

fn is_globally_routable_v4(ip: Ipv4Addr) -> bool {
    let [a, b, c, _] = ip.octets();
    !(ip.is_loopback()
        || ip.is_private()
        || ip.is_link_local()
        || ip.is_broadcast()
        || ip.is_documentation()
        || ip.is_multicast()
        || ip.is_unspecified()
        || a == 0
        // Carrier-grade NAT, 100.64.0.0/10.
        || (a == 100 && (64..128).contains(&b))
        // IETF protocol assignments, 192.0.0.0/24.
        || (a == 192 && b == 0 && c == 0)
        // Benchmarking networks, 198.18.0.0/15.
        || (a == 198 && (b == 18 || b == 19))
        // Reserved, 240.0.0.0/4.
        || a >= 240)
}

fn is_globally_routable_v6(ip: Ipv6Addr) -> bool {
    // `::ffff:10.0.0.1` and the deprecated `::10.0.0.1` form have to answer to
    // the IPv4 rules; read as plain IPv6 they would look like ordinary global
    // addresses. The zero-prefix test also covers `::` and `::1`.
    if let Some(mapped) = ip.to_ipv4_mapped() {
        return is_globally_routable_v4(mapped);
    }
    let segments = ip.segments();
    if segments[..6].iter().all(|segment| *segment == 0) {
        return false;
    }
    !(segments[0] & 0xe000 != 0x2000
        || (segments[0] == 0x2001 && segments[1] < 0x0200)
        || ip.is_loopback()
        || ip.is_unspecified()
        || ip.is_multicast()
        // Unique local addresses, fc00::/7.
        || segments[0] & 0xfe00 == 0xfc00
        // Link-local unicast, fe80::/10.
        || segments[0] & 0xffc0 == 0xfe80
        // Documentation, 2001:db8::/32.
        || (segments[0] == 0x2001 && segments[1] == 0x0db8))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[tokio::test]
    async fn public_client_rejects_private_targets_and_non_https_before_dialing() {
        for target in [
            "http://example.com",
            "https://localhost",
            "https://10.0.0.1",
            "https://[::ffff:127.0.0.1]",
            "https://example.com:8443",
            "https://user:pass@example.com",
        ] {
            assert!(client(&Url::parse(target).unwrap(), Duration::from_secs(1))
                .await
                .is_err());
        }
    }
    #[tokio::test]
    async fn feed_client_takes_http_but_never_a_private_target() {
        for target in [
            "http://127.0.0.1:8080/feed",
            "http://10.0.0.1/feed",
            "http://169.254.169.254/latest/meta-data",
            "http://[::1]/feed",
            "http://[::ffff:192.168.1.1]/feed",
            "http://localhost/feed",
            "http://0x7f.1/feed",
            "ftp://example.com/feed",
            "file:///etc/passwd",
        ] {
            assert!(
                public_feed_client(&Url::parse(target).unwrap(), Duration::from_secs(1))
                    .await
                    .is_err(),
                "{target}"
            );
        }
        let public: Vec<std::net::SocketAddr> = vec!["93.184.215.14:80".parse().unwrap()];
        assert!(ensure_all_public(&public).is_ok());
    }

    #[tokio::test]
    async fn a_name_that_does_not_resolve_is_a_lookup_failure_not_a_rejection() {
        let url = Url::parse("http://no-such-host.invalid/feed").unwrap();
        assert_eq!(
            public_feed_client(&url, Duration::from_secs(1)).await.err(),
            Some(PublicTargetError::LookupFailed)
        );
        let private = Url::parse("http://10.0.0.1/feed").unwrap();
        assert_eq!(
            public_feed_client(&private, Duration::from_secs(1))
                .await
                .err(),
            Some(PublicTargetError::Rejected)
        );
    }

    #[test]
    fn one_private_dns_answer_rejects_the_whole_set() {
        let mixed: Vec<std::net::SocketAddr> = vec![
            "93.184.215.14:80".parse().unwrap(),
            "10.0.0.5:80".parse().unwrap(),
        ];
        assert!(ensure_all_public(&mixed).is_err());
    }

    #[tokio::test]
    async fn pinned_client_dials_the_checked_address_not_a_fresh_lookup() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 1024];
            assert!(stream.read(&mut buffer).await.unwrap() > 0);
            stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok")
                .await
                .unwrap();
        });
        // The name does not resolve anywhere: only the pin can reach the listener.
        let url = Url::parse(&format!("http://pinned.invalid:{}/", address.port())).unwrap();
        let client = pinned_client(&url, &[address], Duration::from_secs(2), false).unwrap();
        let body = client.get(url).send().await.unwrap().text().await.unwrap();
        assert_eq!(body, "ok");
        task.await.unwrap();
    }

    #[test]
    fn mixed_dns_answers_are_not_public() {
        for ip in [
            "127.0.0.1",
            "192.168.0.1",
            "100.64.0.1",
            "198.18.0.1",
            "fd00::1",
            "::1",
        ] {
            assert!(
                ensure_globally_routable(ip.parse().unwrap()).is_err(),
                "{ip}"
            );
        }
        assert!(ensure_globally_routable("93.184.215.14".parse().unwrap()).is_ok());
    }
    #[tokio::test]
    async fn sender_requests_never_follow_redirects() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let task = tokio::spawn(async move {
            let (mut stream, _) = listener.accept().await.unwrap();
            let mut buffer = [0; 1024];
            assert!(stream.read(&mut buffer).await.unwrap() > 0);
            stream.write_all(b"HTTP/1.1 302 Found\r\nLocation: http://127.0.0.1:1/private\r\nContent-Length: 0\r\n\r\n").await.unwrap();
        });
        let response = guarded_builder(Duration::from_secs(1))
            .https_only(false)
            .build()
            .unwrap()
            .get(format!("http://{address}"))
            .send()
            .await
            .unwrap();
        assert_eq!(response.status(), reqwest::StatusCode::FOUND);
        task.await.unwrap();
    }

    #[tokio::test]
    async fn response_limit_applies_to_chunked_bodies_and_declared_lengths() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for headers in [
            "Content-Length: 9\r\n\r\n123456789",
            "Transfer-Encoding: chunked\r\n\r\n9\r\n123456789\r\n0\r\n\r\n",
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let address = listener.local_addr().unwrap();
            let task = tokio::spawn(async move {
                let (mut stream, _) = listener.accept().await.unwrap();
                let mut buffer = [0; 1024];
                assert!(stream.read(&mut buffer).await.unwrap() > 0);
                stream
                    .write_all(format!("HTTP/1.1 200 OK\r\n{headers}").as_bytes())
                    .await
                    .unwrap();
            });
            let response = super::super::http::client()
                .get(format!("http://{address}"))
                .send()
                .await
                .unwrap();
            assert!(read_limited(response, 8).await.is_err());
            task.await.unwrap();
        }
    }
}

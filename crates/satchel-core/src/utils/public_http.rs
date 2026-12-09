//! Requests to targets supplied by mail senders and feed addresses.

use reqwest::Url;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

#[derive(Debug, thiserror::Error)]
#[error("public HTTPS request rejected")]
pub struct PublicHttpError;

/// Why a target was refused: it is not allowed, it is on the local network, or
/// its name did not resolve.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum PublicTargetError {
    #[error("target is not a public address")]
    Rejected,
    /// A feed may be allowed to read it; see [`FeedGuard`].
    #[error("target is on the local network")]
    LocalNetwork,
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
    if is_localhost_name(&name) {
        return Err(PublicHttpError);
    }
    Ok(())
}

fn is_localhost_name(host: &str) -> bool {
    let name = host.trim_end_matches('.').to_ascii_lowercase();
    name == "localhost" || name.ends_with(".localhost")
}

pub async fn resolves_to_public_addresses_only(url: &Url) -> Result<(), PublicHttpError> {
    public_addresses(url).await.map(|_| ()).map_err(Into::into)
}

async fn public_addresses(url: &Url) -> Result<Vec<SocketAddr>, PublicTargetError> {
    is_public_host(url)?;
    let addresses = resolve(url).await?;
    ensure_all_public(&addresses)?;
    Ok(addresses)
}

/// The one lookup of a request; whatever is checked here is what gets dialed.
async fn resolve(url: &Url) -> Result<Vec<SocketAddr>, PublicTargetError> {
    let host = url
        .host_str()
        .ok_or(PublicTargetError::Rejected)?
        .trim_matches(['[', ']']);
    let port = url.port_or_known_default().unwrap_or(443);
    // Loopback by definition (RFC 6761), whatever a resolver would say.
    if is_localhost_name(host) {
        return Ok(vec![
            (Ipv4Addr::LOCALHOST, port).into(),
            (Ipv6Addr::LOCALHOST, port).into(),
        ]);
    }
    let addresses: Vec<_> = tokio::time::timeout(
        Duration::from_secs(5),
        tokio::net::lookup_host((host, port)),
    )
    .await
    .map_err(|_| PublicTargetError::LookupFailed)?
    .map_err(|_| PublicTargetError::LookupFailed)?
    .collect();
    if addresses.is_empty() {
        return Err(PublicTargetError::LookupFailed);
    }
    Ok(addresses)
}

/// One private answer among public ones is enough to reject: the dialer could
/// pick it.
fn ensure_all_public(addresses: &[SocketAddr]) -> Result<(), PublicHttpError> {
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

/// Where an address leads, as far as a feed is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Network {
    Public,
    /// Loopback, RFC 1918, shared (100.64/10) or unique local.
    Local,
    LinkLocalV6,
    /// Never dialed: metadata services, IPv4 link-local and the reserved rest.
    Forbidden,
}

fn network_of(ip: IpAddr) -> Network {
    // `::ffff:a.b.c.d` answers to the IPv4 rules.
    let ip = ip.to_canonical();
    if is_cloud_metadata(ip) {
        return Network::Forbidden;
    }
    if ensure_globally_routable(ip).is_ok() {
        return Network::Public;
    }
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, ..] = ip.octets();
            if ip.is_loopback() || ip.is_private() || (a == 100 && (64..128).contains(&b)) {
                Network::Local
            } else {
                Network::Forbidden
            }
        }
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            if ip.is_loopback() || first & 0xfe00 == 0xfc00 {
                Network::Local
            } else if first & 0xffc0 == 0xfe80 {
                Network::LinkLocalV6
            } else {
                Network::Forbidden
            }
        }
    }
}

/// Cloud instance metadata, which hands out credentials to whoever asks.
fn is_cloud_metadata(ip: IpAddr) -> bool {
    match ip {
        // All of link-local (AWS, Azure, GCP, ECS), Alibaba and Azure's wire server.
        IpAddr::V4(ip) => {
            ip.is_link_local() || matches!(ip.octets(), [100, 100, 100, 200] | [168, 63, 129, 16])
        }
        // AWS's fd00:ec2::/32 and GCP's fd20:ce::254.
        IpAddr::V6(ip) => matches!(
            ip.segments(),
            [0xfd00, 0x0ec2, ..] | [0xfd20, 0x00ce, 0, 0, 0, 0, 0, 0x0254]
        ),
    }
}

/// An answer set as a whole: every address public, or every one local. A mix is
/// refused, because the dialer could pick either. Link-local IPv6 answers, which
/// `.local` names carry alongside a LAN address, are never dialed.
fn feed_network(addresses: &[SocketAddr]) -> Result<(Network, Vec<SocketAddr>), PublicTargetError> {
    let all = |wanted: Network, set: &[SocketAddr]| {
        !set.is_empty() && set.iter().all(|address| network_of(address.ip()) == wanted)
    };
    if all(Network::Public, addresses) {
        return Ok((Network::Public, addresses.to_vec()));
    }
    let usable: Vec<SocketAddr> = addresses
        .iter()
        .copied()
        .filter(|address| network_of(address.ip()) != Network::LinkLocalV6)
        .collect();
    if all(Network::Local, &usable) {
        return Ok((Network::Local, usable));
    }
    Err(PublicTargetError::Rejected)
}

/// Scheme, host and port of a feed address: what a local-network permission
/// names. `src/utils/feedAddress.ts` has the same rules, held to one fixture.
pub fn feed_origin(url: &Url) -> Option<String> {
    if !matches!(url.scheme(), "http" | "https") {
        return None;
    }
    // The parser's host, a trailing dot included: the resolver gets that
    // spelling, and `nas.` need not be the host a search suffix makes of `nas`.
    let host = url.host_str()?;
    // `port()` is `None` for the scheme's own port.
    let port = url
        .port()
        .map(|port| format!(":{port}"))
        .unwrap_or_default();
    Some(format!("{}://{host}{port}", url.scheme()))
}

/// Scheme and literal host of a feed address, without a lookup. Names are
/// checked again, after resolution, whenever they are fetched.
///
/// Public targets need no permission, over plain http too: such feeds were
/// readable before the local-network opt-in and stay so.
pub fn check_feed_address(url: &Url) -> Result<(), PublicTargetError> {
    if !matches!(url.scheme(), "http" | "https") {
        return Err(PublicTargetError::Rejected);
    }
    let host = url
        .host_str()
        .ok_or(PublicTargetError::Rejected)?
        .trim_matches(['[', ']'])
        .trim_end_matches('.');
    match host.parse::<IpAddr>() {
        Ok(ip) => match network_of(ip) {
            Network::Public => Ok(()),
            Network::Local => Err(PublicTargetError::LocalNetwork),
            Network::LinkLocalV6 | Network::Forbidden => Err(PublicTargetError::Rejected),
        },
        Err(_) if is_localhost_name(host) => Err(PublicTargetError::LocalNetwork),
        Err(_) => Ok(()),
    }
}

/// The checks of one feed poll or preview, across its redirects and the feed a
/// page links to. Public targets always pass. A local one passes only for the
/// origin the person allowed, and only while no public server has been asked:
/// what the internet says never leads into the local network.
#[derive(Debug, Default)]
pub struct FeedGuard {
    local_origin: Option<String>,
    asked: AtomicBool,
    asked_public: AtomicBool,
    used_local: AtomicBool,
}

impl FeedGuard {
    /// `local_origin` is a [`feed_origin`] the person allowed, if any.
    pub fn new(local_origin: Option<String>) -> Self {
        Self {
            local_origin,
            ..Self::default()
        }
    }

    /// Whether the permission was needed, wherever the requests went afterwards.
    pub fn used_local(&self) -> bool {
        self.used_local.load(Ordering::SeqCst)
    }

    /// Client for one hop: http or https, any port. Redirects are off; the
    /// caller follows them and asks again, so every target is checked and
    /// pinned on its own.
    pub async fn client(
        &self,
        url: &Url,
        timeout: Duration,
    ) -> Result<reqwest::Client, PublicTargetError> {
        if !matches!(url.scheme(), "http" | "https") {
            return Err(PublicTargetError::Rejected);
        }
        let addresses = self.admit(url, &resolve(url).await?)?;
        Ok(pinned_client(url, &addresses, timeout, false)?)
    }

    /// The addresses of this hop that may be dialed. Public for tests that
    /// cannot resolve a public name.
    #[doc(hidden)]
    pub fn admit(
        &self,
        url: &Url,
        addresses: &[SocketAddr],
    ) -> Result<Vec<SocketAddr>, PublicTargetError> {
        let first = !self.asked.swap(true, Ordering::SeqCst);
        let (network, addresses) = feed_network(addresses)?;
        if network == Network::Public {
            self.asked_public.store(true, Ordering::SeqCst);
            return Ok(addresses);
        }
        let allowed = self.local_origin.is_some()
            && self.local_origin == feed_origin(url)
            && !self.asked_public.load(Ordering::SeqCst);
        if allowed {
            self.used_local.store(true, Ordering::SeqCst);
        }
        match (allowed, first) {
            (true, _) => Ok(addresses),
            // The address the person typed: they can be asked about it.
            (false, true) => Err(PublicTargetError::LocalNetwork),
            (false, false) => Err(PublicTargetError::Rejected),
        }
    }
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
    async fn feed_client(url: &Url) -> Result<reqwest::Client, PublicTargetError> {
        FeedGuard::default()
            .client(url, Duration::from_secs(1))
            .await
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
                feed_client(&Url::parse(target).unwrap()).await.is_err(),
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
            feed_client(&url).await.err(),
            Some(PublicTargetError::LookupFailed)
        );
        let private = Url::parse("http://10.0.0.1/feed").unwrap();
        assert_eq!(
            feed_client(&private).await.err(),
            Some(PublicTargetError::LocalNetwork)
        );
    }

    fn url(target: &str) -> Url {
        Url::parse(target).unwrap()
    }

    fn answers(ips: &[&str]) -> Vec<SocketAddr> {
        ips.iter()
            .map(|ip| SocketAddr::new(ip.parse().unwrap(), 80))
            .collect()
    }

    const PUBLIC: &str = "93.184.215.14";

    fn allowing(origin: &str) -> FeedGuard {
        FeedGuard::new(Some(origin.into()))
    }

    #[test]
    fn an_allowed_origin_may_be_on_the_local_network() {
        for ip in [
            "192.168.1.5",
            "10.0.0.2",
            "172.16.4.1",
            "127.0.0.1",
            "100.101.102.103",
            "::1",
            "fd12:3456::1",
            "::ffff:192.168.1.5",
        ] {
            assert!(
                allowing("http://nas.lan")
                    .admit(&url("http://nas.lan/feed"), &answers(&[ip]))
                    .is_ok(),
                "{ip}"
            );
            assert_eq!(
                FeedGuard::default().admit(&url("http://nas.lan/feed"), &answers(&[ip])),
                Err(PublicTargetError::LocalNetwork),
                "{ip} without the opt-in"
            );
        }
        // The permission names one origin.
        assert!(allowing("http://other.lan")
            .admit(&url("http://nas.lan/feed"), &answers(&["192.168.1.5"]))
            .is_err());
    }

    #[test]
    fn metadata_and_link_local_stay_closed_with_the_opt_in() {
        for ip in [
            "169.254.169.254",
            "169.254.170.2",
            "::ffff:169.254.169.254",
            "100.100.100.200",
            "168.63.129.16",
            "fd00:ec2::254",
            "fd00:ec2::23",
            "fd20:ce::254",
            "fe80::a9fe:a9fe",
            "64:ff9b::a9fe:a9fe",
            "0.0.0.0",
            "::",
            "224.0.0.1",
        ] {
            assert_eq!(
                allowing("http://nas.lan").admit(&url("http://nas.lan/"), &answers(&[ip])),
                Err(PublicTargetError::Rejected),
                "{ip}"
            );
        }
        assert_eq!(
            allowing("http://169.254.169.254").admit(
                &url("http://169.254.169.254/"),
                &answers(&["169.254.169.254"])
            ),
            Err(PublicTargetError::Rejected)
        );
        // One metadata answer spoils the set.
        assert!(allowing("http://nas.lan")
            .admit(
                &url("http://nas.lan/"),
                &answers(&["192.168.1.5", "169.254.169.254"])
            )
            .is_err());
    }

    #[test]
    fn mixed_public_and_local_answers_are_refused_and_link_local_v6_is_skipped() {
        let nas = url("http://nas.local/");
        assert!(allowing("http://nas.local")
            .admit(&nas, &answers(&[PUBLIC, "192.168.1.5"]))
            .is_err());
        assert_eq!(
            allowing("http://nas.local").admit(&nas, &answers(&["fe80::1", "192.168.1.5"])),
            Ok(answers(&["192.168.1.5"]))
        );
    }

    #[test]
    fn a_public_server_never_leads_into_the_local_network() {
        // Redirect or discovered link from a public feed, opted in or not.
        for guard in [FeedGuard::default(), allowing("http://nas.lan")] {
            guard
                .admit(&url("http://blog.example/"), &answers(&[PUBLIC]))
                .unwrap();
            for ip in ["192.168.1.5", "127.0.0.1", "169.254.1.1"] {
                assert_eq!(
                    guard.admit(&url("http://nas.lan/"), &answers(&[ip])),
                    Err(PublicTargetError::Rejected),
                    "{ip}"
                );
            }
        }
        // The same name rebinding between hops: public first, local afterwards.
        let guard = allowing("http://feed.example");
        let feed = url("http://feed.example/");
        guard.admit(&feed, &answers(&[PUBLIC])).unwrap();
        assert!(guard.admit(&feed, &answers(&["127.0.0.1"])).is_err());
        assert!(!guard.used_local());
    }

    #[test]
    fn a_local_feed_redirects_only_within_its_own_origin() {
        let guard = allowing("http://nas.lan");
        let local = answers(&["192.168.1.5"]);
        guard.admit(&url("http://nas.lan/feed"), &local).unwrap();
        for same in ["http://NAS.lan/moved", "http://nas.lan:80/feed?page=2"] {
            assert!(guard.admit(&url(same), &local).is_ok(), "{same}");
        }
        for other in [
            "http://nas.lan:8080/admin",
            "https://nas.lan/feed",
            "https://nas.lan:80/feed",
            "http://nas.lan./feed",
            "http://router.lan/",
        ] {
            assert_eq!(
                guard.admit(&url(other), &local),
                Err(PublicTargetError::Rejected),
                "{other}"
            );
        }
        // Leaving the network is fine; coming back is not. The permission was
        // still needed for the address that was typed.
        guard
            .admit(&url("http://blog.example/"), &answers(&[PUBLIC]))
            .unwrap();
        assert!(guard.admit(&url("http://nas.lan/feed"), &local).is_err());
        assert!(guard.used_local());
    }

    #[test]
    fn a_trailing_dot_names_another_origin() {
        let local = answers(&["192.168.1.5"]);
        let dotted = allowing("http://nas.");
        assert!(dotted.admit(&url("http://nas./feed"), &local).is_ok());
        assert!(dotted.admit(&url("http://nas/feed"), &local).is_err());
        assert_eq!(
            allowing("http://nas").admit(&url("http://nas./feed"), &local),
            Err(PublicTargetError::LocalNetwork)
        );
    }

    #[test]
    fn feed_addresses_match_the_fixture_the_frontend_uses() {
        let cases: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../tests/fixtures/feed_addresses.json")).unwrap();
        assert!(cases.len() > 30);
        for case in cases {
            let target = case["url"].as_str().unwrap();
            let parsed = Url::parse(target).ok();
            let address = match parsed.as_ref().map(check_feed_address) {
                Some(Ok(())) => "public",
                Some(Err(PublicTargetError::LocalNetwork)) => "local",
                _ => "rejected",
            };
            assert_eq!(case["address"], address, "{target}");
            assert_eq!(
                case["origin"].as_str(),
                parsed.as_ref().and_then(feed_origin).as_deref(),
                "{target}"
            );
        }
    }

    #[test]
    fn one_private_dns_answer_rejects_the_whole_set() {
        let mixed: Vec<SocketAddr> = vec![
            "93.184.215.14:80".parse().unwrap(),
            "10.0.0.5:80".parse().unwrap(),
        ];
        assert!(ensure_all_public(&mixed).is_err());
    }

    #[tokio::test]
    async fn pinned_client_dials_the_checked_address_not_a_fresh_lookup() {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        for name in ["pinned.invalid", "pinned.invalid."] {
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
            let url = Url::parse(&format!("http://{name}:{}/", address.port())).unwrap();
            let client = pinned_client(&url, &[address], Duration::from_secs(2), false).unwrap();
            let body = client.get(url).send().await.unwrap().text().await.unwrap();
            assert_eq!(body, "ok", "{name}");
            task.await.unwrap();
        }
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

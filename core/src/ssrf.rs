//! SSRF protection for `web_fetch`:
//! - Validates URL schemes, hostnames, and IP literals before connecting and on every redirect hop.
//! - Provides `SafeDnsResolver` (`reqwest::dns::Resolve`) so the exact IP address validated
//!   against private/metadata ranges is the IP dialed by the TCP connector (closing DNS rebinding TOCTOU).

use reqwest::dns::{Addrs, Name, Resolve, Resolving};
use std::io;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};
use std::time::Duration;
use url::{Host, Url};

const DNS_TIMEOUT: Duration = Duration::from_secs(5);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CidrRange {
    addr: IpAddr,
    prefix: u8,
}

impl CidrRange {
    fn parse(raw: &str) -> Option<Self> {
        let (ip_str, pref_str) = raw.trim().split_once('/')?;
        let addr: IpAddr = ip_str.trim().parse().ok()?;
        let prefix: u8 = pref_str.trim().parse().ok()?;
        let max_bits = match addr {
            IpAddr::V4(_) => 32,
            IpAddr::V6(_) => 128,
        };
        // Reject `/0` so a misconfigured allowlist can never silently disable SSRF protection.
        (prefix >= 1 && prefix <= max_bits).then_some(Self { addr, prefix })
    }

    fn contains(&self, ip: IpAddr) -> bool {
        match (self.addr, ip) {
            (IpAddr::V4(net), IpAddr::V4(cand)) => {
                if self.prefix == 0 {
                    return true;
                }
                let mask = u32::MAX << (32 - self.prefix);
                (u32::from(net) & mask) == (u32::from(cand) & mask)
            }
            (IpAddr::V6(net), IpAddr::V6(cand)) => {
                if self.prefix == 0 {
                    return true;
                }
                let mask = u128::MAX << (128 - self.prefix);
                (u128::from(net) & mask) == (u128::from(cand) & mask)
            }
            _ => false,
        }
    }
}

pub fn has_allowed_cidrs() -> bool {
    !allowed_private_cidrs().is_empty()
}

fn allowed_private_cidrs() -> Vec<CidrRange> {
    std::env::var("WEB_FETCH_ALLOW_CIDRS")
        .ok()
        .map(|raw| raw.split(',').filter_map(CidrRange::parse).collect())
        .unwrap_or_default()
}

fn is_ip_allowed_by_cidrs(ip: IpAddr, cidrs: &[CidrRange]) -> bool {
    cidrs.iter().any(|c| c.contains(ip))
}

/// Returns `true` if `ip` belongs to a non-public range (loopback, RFC1918 private,
/// CGNAT `100.64.0.0/10`, link-local / cloud metadata `169.254.0.0/16`, ULA `fc00::/7`,
/// multicast, reserved, or IPv6 transition prefixes encoding private IPv4 addresses).
pub fn is_private_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => is_private_v4(v4),
        IpAddr::V6(v6) => is_private_v6(v6),
    }
}

fn is_private_v4(v4: Ipv4Addr) -> bool {
    let o = v4.octets();
    // 0.0.0.0/8 (unspecified / "this network")
    o[0] == 0
        // 10.0.0.0/8 (RFC1918)
        || o[0] == 10
        // 100.64.0.0/10 (RFC6598 CGNAT)
        || (o[0] == 100 && (o[1] & 0xc0) == 64)
        // 127.0.0.0/8 (loopback)
        || o[0] == 127
        // 169.254.0.0/16 (link-local & cloud metadata 169.254.169.254)
        || (o[0] == 169 && o[1] == 254)
        // 172.16.0.0/12 (RFC1918)
        || (o[0] == 172 && (o[1] & 0xf0) == 16)
        // 192.0.0.0/24 (IETF protocol assignments) & 192.0.2.0/24 (TEST-NET-1)
        || (o[0] == 192 && o[1] == 0 && (o[2] == 0 || o[2] == 2))
        // 192.168.0.0/16 (RFC1918)
        || (o[0] == 192 && o[1] == 168)
        // 198.18.0.0/15 (benchmarking)
        || (o[0] == 198 && (o[1] & 0xfe) == 18)
        // 198.51.100.0/24 (TEST-NET-2)
        || (o[0] == 198 && o[1] == 51 && o[2] == 100)
        // 203.0.113.0/24 (TEST-NET-3)
        || (o[0] == 203 && o[1] == 0 && o[2] == 113)
        // 224.0.0.0/3 (multicast 224/4, reserved 240/4, broadcast 255.255.255.255)
        || o[0] >= 224
}

fn is_private_v6(v6: Ipv6Addr) -> bool {
    if let Some(v4) = v6.to_ipv4_mapped() {
        return is_private_v4(v4);
    }
    let seg = v6.segments();
    // Deprecated IPv4-compatible IPv6 (::/96, e.g. ::127.0.0.1)
    if seg[0] == 0 && seg[1] == 0 && seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0 {
        let embedded = Ipv4Addr::new(
            (seg[6] >> 8) as u8,
            (seg[6] & 0xff) as u8,
            (seg[7] >> 8) as u8,
            (seg[7] & 0xff) as u8,
        );
        if embedded != Ipv4Addr::new(0, 0, 0, 1) {
            return is_private_v4(embedded);
        }
    }
    // NAT64 well-known (64:ff9b::/96) and local-use (64:ff9b:1::/48)
    if seg[0] == 0x0064 && seg[1] == 0xff9b {
        if seg[2] == 0x0001 {
            return true;
        }
        if seg[2] == 0 && seg[3] == 0 && seg[4] == 0 && seg[5] == 0 {
            let embedded = Ipv4Addr::new(
                (seg[6] >> 8) as u8,
                (seg[6] & 0xff) as u8,
                (seg[7] >> 8) as u8,
                (seg[7] & 0xff) as u8,
            );
            return is_private_v4(embedded);
        }
    }
    // 6to4 (2002::/16 — embeds IPv4 in segments 1..2)
    if seg[0] == 0x2002 {
        let embedded = Ipv4Addr::new(
            (seg[1] >> 8) as u8,
            (seg[1] & 0xff) as u8,
            (seg[2] >> 8) as u8,
            (seg[2] & 0xff) as u8,
        );
        if is_private_v4(embedded) {
            return true;
        }
    }
    // Teredo (2001:0000::/32)
    if seg[0] == 0x2001 && seg[1] == 0x0000 {
        return true;
    }
    v6.is_unspecified()
        || v6.is_loopback()
        || v6.is_multicast()
        // fc00::/7 (Unique Local Addresses)
        || (seg[0] & 0xfe00) == 0xfc00
        // fe80::/10 (Link-Local) & fec0::/10 (deprecated Site-Local)
        || (seg[0] & 0xffc0) == 0xfe80
        || (seg[0] & 0xffc0) == 0xfec0
}

pub fn is_blocked_hostname(host: &str) -> bool {
    let h = host.trim().trim_end_matches('.').to_ascii_lowercase();
    h == "localhost"
        || h.ends_with(".localhost")
        || h == "metadata.google.internal"
        || h.ends_with(".internal")
        || h.ends_with(".local")
}

/// Fast pre-connect URL validation (scheme, blocked hostnames, and IP literals).
/// Domain DNS resolution is enforced inside `SafeDnsResolver` at connect time to prevent
/// DNS rebinding (TOCTOU) attacks.
pub fn validate_public_url_syntax(raw: &str) -> Result<Url, String> {
    let parsed = Url::parse(raw).map_err(|e| format!("invalid URL {raw}: {e}"))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(format!(
            "unsupported URL scheme `{}` (only http/https allowed): {raw}",
            parsed.scheme()
        ));
    }
    let Some(host) = parsed.host() else {
        return Err(format!("URL is missing host: {raw}"));
    };
    let allow_cidrs = allowed_private_cidrs();
    match host {
        Host::Ipv4(v4) => {
            let ip = IpAddr::V4(v4);
            if is_private_v4(v4) && !is_ip_allowed_by_cidrs(ip, &allow_cidrs) {
                return Err(blocked_msg(raw, &v4.to_string()));
            }
        }
        Host::Ipv6(v6) => {
            let ip = IpAddr::V6(v6);
            if is_private_v6(v6) && !is_ip_allowed_by_cidrs(ip, &allow_cidrs) {
                return Err(blocked_msg(raw, &v6.to_string()));
            }
        }
        Host::Domain(domain) => {
            if is_blocked_hostname(domain) {
                return Err(blocked_msg(raw, domain));
            }
        }
    }
    Ok(parsed)
}

/// Custom `reqwest::dns::Resolve` that validates every resolved address right before TCP dial,
/// preventing DNS rebinding between pre-check and connection establishment.
#[derive(Debug, Default, Clone, Copy)]
pub struct SafeDnsResolver;

impl Resolve for SafeDnsResolver {
    fn resolve(&self, name: Name) -> Resolving {
        let host = name.as_str().to_string();
        Box::pin(async move {
            if is_blocked_hostname(&host) {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::PermissionDenied,
                    blocked_msg(&host, &host),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let lookup =
                tokio::time::timeout(DNS_TIMEOUT, tokio::net::lookup_host((host.as_str(), 0)))
                    .await
                    .map_err(|_| {
                        Box::new(io::Error::new(
                            io::ErrorKind::TimedOut,
                            format!("DNS lookup timed out for {host}"),
                        )) as Box<dyn std::error::Error + Send + Sync>
                    })?
                    .map_err(|e| Box::new(e) as Box<dyn std::error::Error + Send + Sync>)?;

            let allow_cidrs = allowed_private_cidrs();
            let mut allowed: Vec<SocketAddr> = Vec::new();
            for sock in lookup {
                if is_private_ip(sock.ip()) && !is_ip_allowed_by_cidrs(sock.ip(), &allow_cidrs) {
                    return Err(Box::new(io::Error::new(
                        io::ErrorKind::PermissionDenied,
                        blocked_msg(&host, &sock.ip().to_string()),
                    ))
                        as Box<dyn std::error::Error + Send + Sync>);
                }
                allowed.push(sock);
            }
            if allowed.is_empty() {
                return Err(Box::new(io::Error::new(
                    io::ErrorKind::AddrNotAvailable,
                    format!("DNS returned no addresses for {host}"),
                ))
                    as Box<dyn std::error::Error + Send + Sync>);
            }
            let addrs: Addrs = Box::new(allowed.into_iter());
            Ok(addrs)
        })
    }
}

fn blocked_msg(target: &str, detail: &str) -> String {
    format!(
        "blocked private/local address ({detail}) for {target}; pass --allow-private (or WEB_FETCH_ALLOW_PRIVATE=1) if you explicitly want to fetch a local host"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_private_loopback_metadata_and_ipv6_transition_ips() {
        let blocked = [
            "0.0.0.0",
            "10.0.0.1",
            "100.64.0.1",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.254",
            "192.168.1.1",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "::127.0.0.1",
            "64:ff9b::127.0.0.1",
            "64:ff9b::169.254.169.254",
            "64:ff9b:1::1",
            "2002:7f00:0001::",
            "2002:a9fe:a9fe::",
            "2001:0::1",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "ff02::1",
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.5",
        ];
        for s in blocked {
            let ip: IpAddr = s.parse().unwrap();
            assert!(is_private_ip(ip), "expected {s} to be blocked");
        }

        let allowed = [
            "1.1.1.1",
            "8.8.8.8",
            "93.184.216.34",
            "100.128.0.1",
            "172.15.0.1",
            "172.32.0.1",
            "2606:4700:4700::1111",
            "64:ff9b::1.1.1.1",
            "2002:0101:0101::",
        ];
        for s in allowed {
            let ip: IpAddr = s.parse().unwrap();
            assert!(!is_private_ip(ip), "expected {s} to be public");
        }
    }

    #[test]
    fn blocks_internal_hostnames_and_private_url_literals() {
        assert!(is_blocked_hostname("localhost"));
        assert!(is_blocked_hostname("LOCALHOST."));
        assert!(is_blocked_hostname("api.localhost"));
        assert!(is_blocked_hostname("metadata.google.internal"));
        assert!(is_blocked_hostname("printer.local"));
        assert!(!is_blocked_hostname("docs.rs"));

        assert!(validate_public_url_syntax("http://169.254.169.254/latest/meta-data/").is_err());
        assert!(validate_public_url_syntax("http://127.0.0.1:8888/stats").is_err());
        assert!(validate_public_url_syntax("http://[::1]:8080/").is_err());
        assert!(validate_public_url_syntax("http://localhost:3000/").is_err());
        assert!(validate_public_url_syntax("file:///etc/passwd").is_err());
        assert!(validate_public_url_syntax("https://docs.rs/reqwest").is_ok());

        let cidr = CidrRange::parse("198.18.0.0/15").unwrap();
        assert!(cidr.contains("198.18.0.42".parse().unwrap()));
        assert!(cidr.contains("198.19.255.1".parse().unwrap()));
        assert!(!cidr.contains("127.0.0.1".parse().unwrap()));
        assert!(!cidr.contains("169.254.169.254".parse().unwrap()));
    }
}

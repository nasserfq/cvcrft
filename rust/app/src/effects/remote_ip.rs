//! `request.remote_ip` as Rails computes it behind the front door (actionpack 8.1.4
//! `ActionDispatch::RemoteIp::GetIp#calculate_ip`, default trusted proxies, spoofing check on):
//! the `X-Forwarded-For` Rails receives (what the client sent, then the peer, `original::
//! forwarded_for`), read from the right, the first address that is not a trusted proxy (loopback
//! and private ranges); with none, the leftmost one; with none at all, `REMOTE_ADDR` (the front
//! door: loopback).
//!
//! Rust answers for lists of plain IPv4 and IPv6 addresses: an IPv6 entry is what `IPAddr.new`
//! reads as one (eight groups of one to four hex digits, or fewer around one `::`), trusted when it
//! is `::1`, in `fc00::/7` or in `fe80::/10`, and printed as written. An edge proxy that reaches
//! the origin over IPv6 (Cloudflare, kamal-proxy's `X-Forwarded-For`) puts such an address in the
//! list. `None` (Rails answers) for a `Client-IP` or `Forwarded` header (Rack would read them),
//! and any other entry (a dotted quad with leading zeros, IPv6 with an embedded IPv4 part, brackets
//! or a zone, ports, ranges, words IPAddr would drop).

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr};

use axum::http::HeaderMap;

/// `REMOTE_ADDR` as Puma sees the front door.
const REMOTE_ADDR: &str = "127.0.0.1";

pub fn remote_ip(headers: &HeaderMap, peer: Option<IpAddr>) -> Option<String> {
    if headers.contains_key("client-ip") || headers.contains_key("forwarded") {
        return None;
    }
    let forwarded = match crate::original::forwarded_for(headers, peer) {
        Some(value) => value.to_str().ok()?.to_string(),
        None => String::new(),
    };
    let ips: Vec<&str> = forwarded
        .trim_matches(|c: char| c.is_ascii_whitespace() || c == '\0')
        .split(|c: char| c == ',' || c.is_ascii_whitespace())
        .filter(|ip| !ip.is_empty())
        .collect();
    let mut parsed = Vec::with_capacity(ips.len());
    for ip in &ips {
        let address = match dotted_quad(ip) {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(plain_ipv6(ip)?),
        };
        parsed.push((*ip, address));
    }
    // Reversed: the nearest hop first.
    let untrusted = parsed
        .iter()
        .rev()
        .find(|(_, ip)| !trusted(*ip))
        .map(|(text, _)| text.to_string());
    Some(untrusted.unwrap_or_else(|| {
        parsed
            .first()
            .map_or(REMOTE_ADDR.to_string(), |(text, _)| text.to_string())
    }))
}

/// A plain IPv4 address, as `IPAddr.new` reads it: four decimal parts, 0 to 255, no leading zero.
fn dotted_quad(text: &str) -> Option<Ipv4Addr> {
    let parts: Vec<&str> = text.split('.').collect();
    if parts.len() != 4 {
        return None;
    }
    let mut octets = [0u8; 4];
    for (octet, part) in octets.iter_mut().zip(&parts) {
        if part.is_empty()
            || part.len() > 3
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *octet = part.parse().ok()?;
    }
    Some(Ipv4Addr::from(octets))
}

/// An IPv6 address in hex groups only, as IPAddr's `RE_IPV6ADDRLIKE_FULL` (eight groups) and
/// `RE_IPV6ADDRLIKE_COMPRESSED` (at most seven around one `::`) read it, case-insensitive.
fn plain_ipv6(text: &str) -> Option<Ipv6Addr> {
    let group = |g: &str| (1..=4).contains(&g.len()) && g.bytes().all(|b| b.is_ascii_hexdigit());
    let groups = |part: &str| -> Option<usize> {
        if part.is_empty() {
            return Some(0);
        }
        let parts: Vec<&str> = part.split(':').collect();
        parts.iter().all(|g| group(g)).then_some(parts.len())
    };
    let plain = match text.split_once("::") {
        None => groups(text)? == 8,
        Some((left, right)) => !right.contains("::") && groups(left)? + groups(right)? <= 7,
    };
    if plain { text.parse().ok() } else { None }
}

/// `TRUSTED_PROXIES`: 127/8, `::1`, fc00::/7, 10/8, 172.16/12, 192.168/16, 169.254/16, fe80::/10
/// (an address only matches a range of its own family, as `IPAddr#include?` checks).
fn trusted(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(ip) => {
            let [a, b, _, _] = ip.octets();
            a == 127
                || a == 10
                || (a == 172 && (16..32).contains(&b))
                || (a == 192 && b == 168)
                || (a == 169 && b == 254)
        }
        IpAddr::V6(ip) => {
            let first = ip.segments()[0];
            ip == Ipv6Addr::LOCALHOST || first & 0xfe00 == 0xfc00 || first & 0xffc0 == 0xfe80
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ip(forwarded: Option<&str>) -> Option<String> {
        let mut headers = HeaderMap::new();
        if let Some(value) = forwarded {
            headers.insert("x-forwarded-for", value.parse().expect("a value"));
        }
        remote_ip(&headers, Some(IpAddr::from([127, 0, 0, 1])))
    }

    #[test]
    fn reads_the_visitor_as_rails_does() {
        assert_eq!(ip(None).as_deref(), Some("127.0.0.1"));
        assert_eq!(ip(Some("203.0.113.7")).as_deref(), Some("203.0.113.7"));
        assert_eq!(
            ip(Some("198.51.100.1, 203.0.113.7")).as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(
            ip(Some("203.0.113.7, 10.0.0.2")).as_deref(),
            Some("203.0.113.7")
        );
        assert_eq!(
            ip(Some("10.0.0.3, 192.168.1.1")).as_deref(),
            Some("10.0.0.3")
        );
        assert_eq!(ip(Some("172.15.0.1")).as_deref(), Some("172.15.0.1"));
        // Every hop trusted: the leftmost.
        assert_eq!(ip(Some("172.31.0.1")).as_deref(), Some("172.31.0.1"));
        assert_eq!(ip(Some("203.0.113.07")), None);
        assert_eq!(ip(Some("203.0.113.7:443")), None);
        assert_eq!(ip(Some("unknown")), None);
        // IPv6, as an edge proxy reaching the origin over IPv6 appends it, printed as written.
        assert_eq!(ip(Some("2001:DB8::1")).as_deref(), Some("2001:DB8::1"));
        assert_eq!(
            ip(Some("203.0.113.7, 2a06:98c0:3600::103")).as_deref(),
            Some("2a06:98c0:3600::103")
        );
        assert_eq!(
            ip(Some("2001:db8::1, ::1, fd00::2, fe80::3")).as_deref(),
            Some("2001:db8::1")
        );
        assert_eq!(
            ip(Some("2001:db8:0:0:0:0:0:1, 10.0.0.1")).as_deref(),
            Some("2001:db8:0:0:0:0:0:1")
        );
        // Every hop trusted: the leftmost.
        assert_eq!(ip(Some("::1")).as_deref(), Some("::1"));
        // `::ffff:...` is IPv6 to IPAddr: not the trusted IPv4 range.
        assert_eq!(ip(Some("::ffff:7f00:1")).as_deref(), Some("::ffff:7f00:1"));
        for unsure in [
            "[2001:db8::1]",
            "2001:db8::1%eth0",
            "::ffff:127.0.0.1",
            "2001:db8::1/128",
            "1:2:3:4:5:6:7:8:9",
            "1::2::3",
            "1:2:3:4:5:6:7::8",
            "12345::1",
            ":1:2",
        ] {
            assert_eq!(ip(Some(unsure)), None, "{unsure}");
        }
        let mut headers = HeaderMap::new();
        headers.insert("client-ip", "203.0.113.7".parse().expect("a value"));
        assert_eq!(remote_ip(&headers, None), None);
        assert_eq!(
            remote_ip(&HeaderMap::new(), None).as_deref(),
            Some("127.0.0.1")
        );
    }
}

//! `request.remote_ip` as Rails computes it behind the front door (actionpack 8.1.4
//! `ActionDispatch::RemoteIp::GetIp#calculate_ip`, default trusted proxies, spoofing check on):
//! the `X-Forwarded-For` Rails receives (what the client sent, then the peer, `original::
//! forwarded_for`), read from the right, the first address that is not a trusted proxy (loopback
//! and private ranges); with none, the leftmost one; with none at all, `REMOTE_ADDR` (the front
//! door: loopback).
//!
//! Rust answers only for plain IPv4 lists. `None` (Rails answers) for a `Client-IP` or `Forwarded`
//! header (Rack would read them), and any entry that is not a dotted quad without leading zeros
//! (IPv6, ports, ranges, words IPAddr would drop).

use std::net::{IpAddr, Ipv4Addr};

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
        parsed.push((*ip, dotted_quad(ip)?));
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

/// `TRUSTED_PROXIES`, IPv4 part: 127/8, 10/8, 172.16/12, 192.168/16, 169.254/16.
fn trusted(ip: Ipv4Addr) -> bool {
    let [a, b, _, _] = ip.octets();
    a == 127
        || a == 10
        || (a == 172 && (16..32).contains(&b))
        || (a == 192 && b == 168)
        || (a == 169 && b == 254)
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
        assert_eq!(ip(Some("2001:db8::1")), None);
        assert_eq!(ip(Some("203.0.113.07")), None);
        assert_eq!(ip(Some("203.0.113.7:443")), None);
        assert_eq!(ip(Some("unknown")), None);
        let mut headers = HeaderMap::new();
        headers.insert("client-ip", "203.0.113.7".parse().expect("a value"));
        assert_eq!(remote_ip(&headers, None), None);
        assert_eq!(
            remote_ip(&HeaderMap::new(), None).as_deref(),
            Some("127.0.0.1")
        );
    }
}

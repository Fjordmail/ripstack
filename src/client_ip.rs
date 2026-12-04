//! Finds the requester's IP for `/check`, honouring `X-Forwarded-For` only
//! when the connection comes from a trusted proxy.

use std::net::IpAddr;

use axum::http::HeaderMap;
use ipnet::IpNet;

pub fn resolve(peer: IpAddr, headers: &HeaderMap, trusted: &[IpNet]) -> IpAddr {
    let is_trusted = |ip: &IpAddr| trusted.iter().any(|net| net.contains(ip));

    let mut ip = peer.to_canonical();
    if !is_trusted(&ip) {
        return ip;
    }

    // Walk the chain from the closest hop back, stopping at the first address
    // not owned by a trusted proxy: anything before it could be forged.
    let hops: Vec<&str> = headers
        .get_all("x-forwarded-for")
        .iter()
        .filter_map(|value| value.to_str().ok())
        .flat_map(|value| value.split(','))
        .map(str::trim)
        .collect();

    for hop in hops.into_iter().rev() {
        let Ok(hop) = hop.parse::<IpAddr>() else {
            break;
        };
        ip = hop.to_canonical();
        if !is_trusted(&ip) {
            break;
        }
    }
    ip
}

#[cfg(test)]
mod tests {
    use super::*;

    fn headers(xff: &[&str]) -> HeaderMap {
        let mut headers = HeaderMap::new();
        for value in xff {
            headers.append("x-forwarded-for", value.parse().unwrap());
        }
        headers
    }

    fn ip(s: &str) -> IpAddr {
        s.parse().unwrap()
    }

    #[test]
    fn ignores_header_from_untrusted_peer() {
        let trusted = ["10.0.0.0/8".parse().unwrap()];
        let got = resolve(ip("203.0.113.7"), &headers(&["1.2.3.4"]), &trusted);
        assert_eq!(got, ip("203.0.113.7"));
    }

    #[test]
    fn uses_first_untrusted_hop_from_the_right() {
        let trusted = ["10.0.0.0/8".parse().unwrap()];
        let got = resolve(
            ip("10.0.0.1"),
            &headers(&["6.6.6.6, 1.2.3.4", "10.0.0.2"]),
            &trusted,
        );
        assert_eq!(got, ip("1.2.3.4"));
    }

    #[test]
    fn stops_at_garbage() {
        let trusted = ["10.0.0.0/8".parse().unwrap()];
        let got = resolve(ip("10.0.0.1"), &headers(&["1.2.3.4, nope"]), &trusted);
        assert_eq!(got, ip("10.0.0.1"));
    }

    #[test]
    fn unwraps_ipv4_mapped_peers() {
        let got = resolve(ip("::ffff:192.0.2.1"), &HeaderMap::new(), &[]);
        assert_eq!(got, ip("192.0.2.1"));
    }
}

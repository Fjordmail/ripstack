//! Private and reserved addresses (IANA special-purpose registries) are
//! answered locally: ipstack cannot locate them, so asking would waste a
//! credit and tell a third party about our internal addressing.
//!
//! The answer has ipstack's shape for such addresses: `ip` and `type` set,
//! every other field `null` (latitude and longitude `0.0`), modules as
//! objects of nulls.

use std::net::IpAddr;
use std::sync::LazyLock;

use ipnet::IpNet;
use serde_json::{Map, Value, json};

/// Ranges that are not globally routable. Not included, as they embed public
/// IPv4 addresses: NAT64 (`64:ff9b::/96`), 6to4 (`2002::/16`) and Teredo.
const RANGES: &[&str] = &[
    // IPv4
    "0.0.0.0/8",       // "this network"
    "10.0.0.0/8",      // private
    "100.64.0.0/10",   // carrier-grade NAT
    "127.0.0.0/8",     // loopback
    "169.254.0.0/16",  // link-local
    "172.16.0.0/12",   // private
    "192.0.0.0/24",    // IETF protocol assignments
    "192.0.2.0/24",    // documentation (TEST-NET-1)
    "192.88.99.0/24",  // deprecated 6to4 relay anycast
    "192.168.0.0/16",  // private
    "198.18.0.0/15",   // benchmarking
    "198.51.100.0/24", // documentation (TEST-NET-2)
    "203.0.113.0/24",  // documentation (TEST-NET-3)
    "224.0.0.0/4",     // multicast
    "240.0.0.0/4",     // reserved, and the broadcast address
    // IPv6
    "::/128",         // unspecified
    "::1/128",        // loopback
    "64:ff9b:1::/48", // local-use NAT64
    "100::/64",       // discard-only
    "2001:db8::/32",  // documentation
    "3fff::/20",      // documentation
    "5f00::/16",      // segment routing (SRv6) SIDs
    "fc00::/7",       // unique local
    "fe80::/10",      // link-local
    "ff00::/8",       // multicast
];

static NETWORKS: LazyLock<Vec<IpNet>> = LazyLock::new(|| {
    RANGES
        .iter()
        .map(|range| range.parse().expect("valid range"))
        .collect()
});

/// Whether `ip` is private or reserved. IPv4-mapped IPv6 addresses are
/// expected in their IPv4 form (`IpAddr::to_canonical`).
pub fn is_reserved(ip: IpAddr) -> bool {
    NETWORKS.iter().any(|network| network.contains(&ip))
}

/// The answer for a reserved address, with the requested modules.
pub fn answer(ip: IpAddr, hostname: bool, security: bool) -> Value {
    let mut answer = Map::new();
    answer.insert("ip".into(), ip.to_string().into());
    if hostname {
        answer.insert("hostname".into(), Value::Null);
    }
    answer.insert(
        "type".into(),
        if ip.is_ipv4() { "ipv4" } else { "ipv6" }.into(),
    );
    for key in [
        "continent_code",
        "continent_name",
        "country_code",
        "country_name",
        "region_code",
        "region_name",
        "city",
        "zip",
    ] {
        answer.insert(key.into(), Value::Null);
    }
    answer.insert("latitude".into(), json!(0.0));
    answer.insert("longitude".into(), json!(0.0));
    for key in ["msa", "dma", "radius", "ip_routing_type", "connection_type"] {
        answer.insert(key.into(), Value::Null);
    }

    let mut modules = vec![
        (
            "location",
            &[
                "geoname_id",
                "capital",
                "languages",
                "country_flag",
                "country_flag_emoji",
                "country_flag_emoji_unicode",
                "calling_code",
                "is_eu",
            ][..],
        ),
        (
            "time_zone",
            &[
                "id",
                "current_time",
                "gmt_offset",
                "code",
                "is_daylight_saving",
            ][..],
        ),
        (
            "currency",
            &["code", "name", "plural", "symbol", "symbol_native"][..],
        ),
        (
            "connection",
            &[
                "asn",
                "isp",
                "sld",
                "tld",
                "carrier",
                "home",
                "organization_type",
                "isic_code",
                "naics_code",
            ][..],
        ),
    ];
    if security {
        modules.push((
            "security",
            &[
                "is_proxy",
                "proxy_type",
                "is_crawler",
                "crawler_name",
                "crawler_type",
                "is_tor",
                "threat_level",
                "threat_types",
                "proxy_last_detected",
                "proxy_level",
                "vpn_service",
                "anonymizer_status",
                "hosting_facility",
            ][..],
        ));
    }
    for (module, keys) in modules {
        let nulls = keys.iter().map(|key| ((*key).to_owned(), Value::Null));
        answer.insert(module.into(), Value::Object(nulls.collect()));
    }
    Value::Object(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn reserved(ip: &str) -> bool {
        is_reserved(ip.parse().unwrap())
    }

    #[test]
    fn reserved_addresses() {
        for ip in [
            "0.0.0.0",
            "10.1.2.3",
            "100.64.0.1",
            "100.127.255.255",
            "127.0.0.1",
            "169.254.169.254",
            "172.16.0.1",
            "172.31.255.255",
            "192.0.2.1",
            "192.168.1.1",
            "198.18.0.1",
            "198.51.100.7",
            "203.0.113.9",
            "224.0.0.1",
            "255.255.255.255",
            "::",
            "::1",
            "2001:db8::1",
            "3fff::1",
            "fd00::1",
            "fe80::1",
            "ff02::1",
        ] {
            assert!(reserved(ip), "{ip} should be reserved");
        }
    }

    #[test]
    fn public_addresses() {
        for ip in [
            "1.1.1.1",
            "8.8.8.8",
            "100.63.255.255",
            "100.128.0.0",
            "172.15.255.255",
            "172.32.0.0",
            "192.167.255.255",
            "198.20.0.0",
            "223.255.255.255",
            "2606:4700:4700::1111",
            "2001:4860:4860::8888",
            // These embed public IPv4 addresses.
            "64:ff9b::808:808",
            "2002:808:808::1",
        ] {
            assert!(!reserved(ip), "{ip} should be public");
        }
    }

    #[test]
    fn answer_has_ipstacks_shape() {
        let answer = answer("10.0.0.1".parse().unwrap(), false, false);
        let keys: Vec<&str> = answer
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(keys.first(), Some(&"ip"));
        assert_eq!(answer["type"], "ipv4");
        assert_eq!(answer["latitude"], json!(0.0));
        assert_eq!(answer["country_code"], Value::Null);
        assert_eq!(answer["location"]["is_eu"], Value::Null);
        assert_eq!(answer["time_zone"]["id"], Value::Null);
        assert!(answer.get("hostname").is_none());
        assert!(answer.get("security").is_none());

        let answer = answer_with_modules();
        assert_eq!(answer["type"], "ipv6");
        let keys: Vec<&str> = answer
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect();
        assert_eq!(&keys[..3], ["ip", "hostname", "type"]);
        assert_eq!(answer["security"]["is_proxy"], Value::Null);
    }

    /// What ipstack itself answered for 10.0.0.1 (2026-12-04), key order included.
    #[test]
    fn matches_ipstacks_own_answer() {
        let ipstack = r#"{"ip":"10.0.0.1","type":"ipv4","continent_code":null,"continent_name":null,"country_code":null,"country_name":null,"region_code":null,"region_name":null,"city":null,"zip":null,"latitude":0.0,"longitude":0.0,"msa":null,"dma":null,"radius":null,"ip_routing_type":null,"connection_type":null,"location":{"geoname_id":null,"capital":null,"languages":null,"country_flag":null,"country_flag_emoji":null,"country_flag_emoji_unicode":null,"calling_code":null,"is_eu":null},"time_zone":{"id":null,"current_time":null,"gmt_offset":null,"code":null,"is_daylight_saving":null},"currency":{"code":null,"name":null,"plural":null,"symbol":null,"symbol_native":null},"connection":{"asn":null,"isp":null,"sld":null,"tld":null,"carrier":null,"home":null,"organization_type":null,"isic_code":null,"naics_code":null}}"#;
        let ours = answer("10.0.0.1".parse().unwrap(), false, false);
        assert_eq!(ours.to_string(), ipstack);
    }

    fn answer_with_modules() -> Value {
        answer("fd00::1".parse().unwrap(), true, true)
    }
}

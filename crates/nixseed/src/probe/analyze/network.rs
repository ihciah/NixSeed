//! Network analysis from iproute2 JSON, sysfs and resolv.conf.

use std::net::IpAddr;

use anyhow::{Context, Result};
use nixseed_core::facts::{Address, Interface, Network, Route};
use serde::Deserialize;

use super::storage::parse_drivers;
use crate::probe::raw::Raw;

#[derive(Deserialize)]
struct IpLink {
    ifname: String,
    #[serde(default)]
    addr_info: Vec<IpAddrInfo>,
}

#[derive(Deserialize)]
struct IpAddrInfo {
    local: String,
    prefixlen: u8,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    dynamic: bool,
    #[serde(default)]
    temporary: bool,
}

#[derive(Deserialize)]
struct IpRoute {
    dst: String,
    dev: Option<String>,
    gateway: Option<String>,
    protocol: Option<String>,
    metric: Option<u32>,
    #[serde(default)]
    flags: Vec<String>,
    /// Present only for non-unicast routes (local, unreachable, multicast, ...).
    #[serde(rename = "type")]
    kind: Option<String>,
}

fn parse<T: for<'de> Deserialize<'de>>(raw: &Raw, rel: &str) -> Result<Vec<T>> {
    match raw.text(rel) {
        Some(text) if !text.trim().is_empty() => {
            serde_json::from_str(&text).with_context(|| format!("parsing {rel}"))
        }
        _ => Ok(Vec::new()),
    }
}

pub(super) fn analyze(raw: &Raw) -> Result<Network> {
    let links: Vec<IpLink> = parse(raw, "ip/addr.json")?;
    let routes: Vec<(u8, IpRoute)> = parse::<IpRoute>(raw, "ip/route4.json")?
        .into_iter()
        .map(|r| (4, r))
        .chain(
            parse::<IpRoute>(raw, "ip/route6.json")?
                .into_iter()
                .map(|r| (6, r)),
        )
        .collect();

    let mut interfaces = Vec::new();
    for name in raw.entries("net") {
        let dir = format!("net/{name}");
        // Only Ethernet-type interfaces backed by a device; this skips
        // loopback and virtual interfaces (bridges, veth, tunnels).
        let drivers = raw.text(&format!("{dir}/drivers"));
        if drivers.is_none() || raw.line(&format!("{dir}/type")).as_deref() != Some("1") {
            continue;
        }
        let Some(mac) = raw.line(&format!("{dir}/address")) else {
            continue;
        };
        let addresses: Vec<Address> = links
            .iter()
            .filter(|l| l.ifname == name)
            .flat_map(|l| &l.addr_info)
            .filter(|a| a.scope == "global" && !a.temporary)
            .map(|a| Address {
                address: a.local.clone(),
                prefix_len: a.prefixlen,
                dynamic: a.dynamic,
            })
            .collect();
        let iface_routes = routes
            .iter()
            .filter(|(_, r)| r.dev.as_deref() == Some(name.as_str()) && r.kind.is_none())
            .filter(|(_, r)| r.protocol.as_deref() != Some("kernel"))
            .filter(|(_, r)| !r.dst.starts_with("fe80:") && !r.dst.starts_with("ff00:"))
            .map(|&(family, ref r)| Route {
                family,
                destination: r.dst.clone(),
                onlink: r.flags.iter().any(|f| f == "onlink")
                    || r.gateway
                        .as_deref()
                        .is_some_and(|gw| !reachable(gw, &addresses)),
                gateway: r.gateway.clone(),
                protocol: r.protocol.clone().unwrap_or_else(|| "boot".to_owned()),
                metric: r.metric,
            })
            .collect();
        interfaces.push(Interface {
            mtu: raw
                .line(&format!("{dir}/mtu"))
                .and_then(|m| m.parse().ok())
                .unwrap_or(1500),
            kernel_modules: parse_drivers(&drivers.unwrap_or_default()),
            name,
            mac,
            addresses,
            routes: iface_routes,
        });
    }

    let (nameservers, search) = resolvers(raw);
    Ok(Network {
        interfaces,
        nameservers,
        search,
    })
}

/// Whether `gateway` is directly reachable: inside one of the interface's
/// prefixes, or an IPv6 link-local address (always on-link).
fn reachable(gateway: &str, addresses: &[Address]) -> bool {
    let Ok(gw) = gateway.parse::<IpAddr>() else {
        return true;
    };
    if let IpAddr::V6(v6) = gw
        && v6.is_unicast_link_local()
    {
        return true;
    }
    addresses.iter().any(|a| {
        a.address
            .parse::<IpAddr>()
            .is_ok_and(|addr| same_prefix(addr, gw, a.prefix_len))
    })
}

fn same_prefix(a: IpAddr, b: IpAddr, prefix_len: u8) -> bool {
    let mask = |bits: u32, len: u8| {
        let len = u32::from(len).min(bits);
        if len == 0 {
            0
        } else {
            u128::MAX << (128 - len) >> (128 - bits)
        }
    };
    match (a, b) {
        (IpAddr::V4(a), IpAddr::V4(b)) => {
            let m = mask(32, prefix_len);
            (u128::from(a.to_bits()) & m) == (u128::from(b.to_bits()) & m)
        }
        (IpAddr::V6(a), IpAddr::V6(b)) => {
            let m = mask(128, prefix_len);
            (a.to_bits() & m) == (b.to_bits() & m)
        }
        _ => false,
    }
}

/// Upstream resolvers, looking through a local stub (systemd-resolved) when present.
fn resolvers(raw: &Raw) -> (Vec<String>, Vec<String>) {
    let parse = |text: &str| {
        let mut servers = Vec::new();
        let mut search = Vec::new();
        for line in text.lines() {
            let mut words = line.split_whitespace();
            match words.next() {
                Some("nameserver") => servers.extend(words.next().map(str::to_owned)),
                // `search .` is resolved's way of saying "no search domains".
                Some("search" | "domain") => {
                    search = words.filter(|w| *w != ".").map(str::to_owned).collect()
                }
                _ => {}
            }
        }
        servers.retain(|s| !s.parse::<IpAddr>().is_ok_and(|ip| ip.is_loopback()));
        let mut seen = std::collections::BTreeSet::new();
        servers.retain(|s| seen.insert(s.clone()));
        (servers, search)
    };
    let main = parse(&raw.text("dns/resolv.conf").unwrap_or_default());
    match raw.text("dns/resolved.conf") {
        Some(upstream) if main.0.is_empty() => parse(&upstream),
        _ => main,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn addr(a: &str, len: u8) -> Address {
        Address {
            address: a.to_owned(),
            prefix_len: len,
            dynamic: false,
        }
    }

    #[test]
    fn detects_onlink_gateways() {
        let v4 = [addr("10.0.2.15", 24)];
        assert!(reachable("10.0.2.2", &v4));
        assert!(!reachable("172.31.1.1", &[addr("203.0.113.7", 32)]));
        let v6 = [addr("2001:db8::5", 64)];
        assert!(reachable("2001:db8::1", &v6));
        assert!(reachable("fe80::1", &v6));
        assert!(!reachable("2001:db9::1", &v6));
        assert!(!reachable("2001:db8::1", &[]));
    }

    #[test]
    fn zero_length_prefix_matches_everything() {
        assert!(same_prefix(
            "1.2.3.4".parse().unwrap(),
            "9.9.9.9".parse().unwrap(),
            0
        ));
    }
}

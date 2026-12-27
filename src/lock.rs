//! The kill switch, which lets nothing out but through a VPN, and the leak check, which tells
//! whether anything gets out another way.

use std::fs;
use std::net::IpAddr;
use std::path::Path;

use anyhow::{Result, ensure};
use serde::Serialize;

use crate::{measure, sys};

/// There while the kill switch is on. Like its rules, a restart clears it.
const MARK: &str = "/run/vpn-cli.lock";
/// The marks of packets that per-site rules send into a tunnel or drop, all but the last byte:
/// only root can set one.
pub const SITES: u32 = 0x5650_4e00;
/// The kinds of network interface that VPNs make.
const TUNNELS: [&str; 4] = ["wireguard", "tun", "ovpn", "amneziawg"];

pub fn is_on() -> bool {
    Path::new(MARK).exists()
}

pub fn set(on: bool) -> Result<()> {
    if is_on() == on {
        println!(
            "The kill switch is {} already",
            if on { "on" } else { "off" }
        );
        return Ok(());
    }
    let status = sys::as_root()?
        .args(["root-lock", if on { "on" } else { "off" }])
        .status()?;
    ensure!(status.success(), "the kill switch didn't change");
    match on {
        true => println!(
            "The kill switch is on: without a VPN, your programs have no internet. It lasts until \
             `vpn lock off` or a restart, and doesn't hold back what runs as root."
        ),
        false => println!("The kill switch is off"),
    }
    Ok(())
}

/// As root: puts the rules in place, or takes them away.
pub fn set_as_root(on: bool) -> Result<()> {
    if on {
        // NetworkManager's OpenVPN runs as a user of its own.
        let users = fs::read_to_string("/etc/passwd").unwrap_or_default();
        let openvpn = users.lines().find_map(|line| {
            line.strip_prefix("nm-openvpn:")?
                .split(':')
                .nth(1)?
                .parse()
                .ok()
        });
        sys::run(&["nft", "-f", "-"], Some(&rules(openvpn)))?;
        fs::write(MARK, "")?;
    } else {
        // Added first, so that deleting works whether it's there or not.
        let rules = "add table inet vpn_cli_lock\ndelete table inet vpn_cli_lock\n";
        sys::run(&["nft", "-f", "-"], Some(rules))?;
        if is_on() {
            fs::remove_file(MARK)?;
        }
    }
    Ok(())
}

/// Lets out what goes through a tunnel, and what the VPNs' own services send, which run as root
/// or as `openvpn`. WireGuard's packets come from the kernel, and belong to no user. The rest may
/// only reach the local network, and not for DNS, which would tell the names looked up.
fn rules(openvpn: Option<u32>) -> String {
    let tunnels = TUNNELS
        .map(|kind| format!("meta oifkind \"{kind}\" accept"))
        .join("\n    ");
    let openvpn = openvpn
        .map(|user| format!("meta skuid {user} accept"))
        .unwrap_or_default();
    format!(
        "add table inet vpn_cli_lock
delete table inet vpn_cli_lock
table inet vpn_cli_lock {{
  chain out {{
    type filter hook output priority filter; policy accept;
    oifname \"lo\" accept
    {tunnels}
    meta mark & 0xffffff00 == {SITES:#x} accept
    meta skuid 0 accept
    {openvpn}
    meta skuid 1-4294967294 goto shut
  }}
  chain forward {{
    type filter hook forward priority filter; policy accept;
    {tunnels}
    goto shut
  }}
  chain shut {{
    tcp dport {{ 53, 853 }} reject with tcp reset
    udp dport {{ 53, 853 }} reject
    ip daddr {{ 10.0.0.0/8, 172.16.0.0/12, 192.168.0.0/16, 169.254.0.0/16, 224.0.0.0/4, 255.255.255.255 }} accept
    ip6 daddr {{ fe80::/10, fc00::/7, ff00::/8 }} accept
    meta l4proto tcp reject with tcp reset
    reject with icmpx admin-prohibited
  }}
}}
"
    )
}

/// One way out, and whether it's through a VPN.
#[derive(Debug, Serialize)]
pub struct Way {
    pub what: String,
    pub safe: bool,
    pub says: String,
}

/// Every way out there is. Which interface each takes is the kernel's word, asked without sending
/// anything; where the internet sees it is Cloudflare's.
pub fn ways() -> Vec<Way> {
    let mut ways = Vec::new();
    for (what, flag, there) in [
        ("IPv4", "-4", "1.1.1.1"),
        ("IPv6", "-6", "2606:4700:4700::1111"),
    ] {
        let (safe, mut says) = match route(there) {
            None => (true, "has no way out".to_owned()),
            Some(dev) if is_tunnel(&dev) => (true, format!("goes through the VPN ({dev})")),
            Some(dev) if is_on() => (
                true,
                format!("goes to {dev}, where the kill switch stops it"),
            ),
            Some(dev) => (false, format!("goes out {dev}, not through a VPN")),
        };
        if let Some(seen) = measure::look(flag) {
            says += &format!("; the internet sees {}", seen.says());
        }
        ways.push(Way {
            what: what.into(),
            safe,
            says,
        });
    }
    for server in dns_servers() {
        let (safe, says) = match route(&server.to_string()) {
            None => (true, "can't be reached".to_owned()),
            Some(dev) if is_tunnel(&dev) => (true, format!("is asked through the VPN ({dev})")),
            Some(dev) if is_on() => (true, format!("is on {dev}, where the kill switch stops it")),
            Some(dev) => (
                false,
                format!("is asked over {dev}: it sees the names you look up"),
            ),
        };
        ways.push(Way {
            what: format!("DNS {server}"),
            safe,
            says,
        });
    }
    ways
}

/// The interface that a packet to `there` would take, or none where there's no way.
fn route(there: &str) -> Option<String> {
    let said = sys::run(&["ip", "route", "get", there], None).ok()?;
    let mut words = said.split_whitespace();
    words.find(|word| *word == "dev")?;
    words.next().map(str::to_owned)
}

fn is_tunnel(dev: &str) -> bool {
    let said = sys::run(&["ip", "-d", "-j", "link", "show", "dev", dev], None);
    let link: serde_json::Value = said
        .ok()
        .and_then(|said| serde_json::from_str(&said).ok())
        .unwrap_or_default();
    let kind = link[0]["linkinfo"]["info_kind"].as_str();
    kind.is_some_and(|kind| TUNNELS.contains(&kind))
}

/// The DNS servers asked in the end: a resolver on this computer hands on to its own.
fn dns_servers() -> Vec<IpAddr> {
    let conf = fs::read_to_string("/etc/resolv.conf").unwrap_or_default();
    let mut servers: Vec<IpAddr> = (conf.lines())
        .filter_map(|line| line.trim().strip_prefix("nameserver")?.trim().parse().ok())
        .collect();
    if servers.iter().any(IpAddr::is_loopback) {
        let script = "resolvectl dns 2>/dev/null; nmcli -g IP4.DNS,IP6.DNS device show 2>/dev/null";
        let said = sys::said(5, script, &[]);
        let words = said.split(|c: char| c.is_whitespace() || c == '|');
        servers.retain(|server| !server.is_loopback());
        servers.extend(words.filter_map(|word| word.replace("\\:", ":").parse::<IpAddr>().ok()));
    }
    servers.sort_unstable();
    servers.dedup();
    servers
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_rules_let_out_tunnels_and_the_vpns_own_services() {
        let rules = rules(Some(132));
        for line in ["meta oifkind \"wireguard\" accept", "meta skuid 132 accept"] {
            assert!(rules.contains(line), "{line}");
        }
        // DNS is refused before the local network is let through.
        assert!(rules.find("dport { 53").unwrap() < rules.find("192.168.0.0/16").unwrap());
        assert!(rules.contains("meta mark & 0xffffff00 == 0x56504e00 accept"));
    }
}

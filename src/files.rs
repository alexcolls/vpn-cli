//! The user's own WireGuard and OpenVPN files. Each is rebuilt from the settings known to be safe
//! before it's kept: both kinds can name programs to run as root, and none of those get through.

use std::fmt::Write as _;
use std::fs;
use std::net::IpAddr;
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, bail, ensure};

use crate::{providers, sys};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    WireGuard,
    OpenVpn,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::WireGuard => "WireGuard",
            Kind::OpenVpn => "OpenVPN",
        }
    }
}

/// A tunnel file, cleaned: one the user added, or a VPN Gate server's.
#[derive(Clone, Debug, PartialEq)]
pub struct Tunnel {
    pub name: String,
    pub kind: Kind,
    pub path: PathBuf,
}

impl Tunnel {
    pub fn at(path: PathBuf) -> Option<Tunnel> {
        let kind = match path.extension()?.to_str()? {
            "conf" => Kind::WireGuard,
            "ovpn" => Kind::OpenVpn,
            _ => return None,
        };
        let name = path.file_stem()?.to_str()?.to_owned();
        Some(Tunnel { name, kind, path })
    }

    /// Where its username and password are, a line each, if it asks for them.
    pub fn login(&self) -> Option<PathBuf> {
        Some(self.path.with_extension("login")).filter(|path| path.is_file())
    }
}

fn folder() -> Result<PathBuf> {
    let folder = sys::folder()?.join("tunnels");
    sys::private_folder(&folder)?;
    Ok(folder)
}

pub fn all() -> Result<Vec<Tunnel>> {
    let mut all: Vec<Tunnel> = fs::read_dir(folder()?)?
        .filter_map(|entry| Tunnel::at(entry.ok()?.path()))
        .collect();
    all.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(all)
}

/// Whether `name` can be a tunnel's: a network interface's name too, so 15 letters at most.
fn is_name(name: &str) -> bool {
    (1..=15).contains(&name.len())
        && name.starts_with(|c: char| c.is_ascii_alphanumeric())
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Cleans and keeps `file` as `name`, or as its own name. Says what it left out.
pub fn add(file: &Path, name: Option<&str>) -> Result<(Tunnel, Vec<String>)> {
    let text =
        fs::read_to_string(file).with_context(|| format!("can't read {}", file.display()))?;
    let own = file.file_stem().unwrap_or_default().to_string_lossy();
    let name = name.map_or_else(
        || {
            let safe = own.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-', "-");
            safe.trim_matches('-').chars().take(15).collect()
        },
        str::to_owned,
    );
    ensure!(
        is_name(&name),
        "{name:?} can't be a name: use up to 15 letters, digits, - and _ (--name)"
    );
    ensure!(
        !providers::is_taken(&name)
            && all()?
                .iter()
                .all(|own| !own.name.eq_ignore_ascii_case(&name)),
        "{name} is another VPN's name already: pick one with --name"
    );
    let is_openvpn = file.extension().is_some_and(|ext| ext == "ovpn")
        || !text
            .lines()
            .any(|line| line.trim().eq_ignore_ascii_case("[interface]"));
    let (extension, clean, dropped, asks) = if is_openvpn {
        let conf = openvpn(&text, file.parent())?;
        ("ovpn", conf.text, conf.dropped, conf.asks)
    } else {
        let conf = WireGuard::parse(&text)?;
        ("conf", conf.clean(), conf.dropped, false)
    };
    let path = folder()?.join(format!("{name}.{extension}"));
    let tunnel = Tunnel::at(path).context("a tunnel file has a name")?;
    if asks {
        let user = sys::ask("Username:")?.unwrap_or_default();
        let password = sys::ask_secret("Password:")?.unwrap_or_default();
        ensure!(
            !user.is_empty() && !password.is_empty(),
            "{name} needs its username and password: run this in a terminal"
        );
        let login = tunnel.path.with_extension("login");
        sys::write_private(&login, &format!("{user}\n{password}\n"))?;
    }
    sys::write_private(&tunnel.path, &clean)?;
    Ok((tunnel, dropped))
}

pub fn remove(tunnel: &Tunnel) -> Result<()> {
    if let Some(login) = tunnel.login() {
        fs::remove_file(login)?;
    }
    fs::remove_file(&tunnel.path).with_context(|| format!("can't remove {}", tunnel.path.display()))
}

/// An address and how many of its first bits count, all of them unless it says.
pub fn cidr(text: &str) -> Option<(IpAddr, u8)> {
    let (ip, bits) = match text.split_once('/') {
        Some((ip, bits)) => (ip, Some(bits)),
        None => (text, None),
    };
    let ip: IpAddr = ip.trim().parse().ok()?;
    let most = if ip.is_ipv4() { 32 } else { 128 };
    let bits = bits.map_or(Some(most), |bits| bits.trim().parse().ok())?;
    (bits <= most).then_some((ip, bits))
}

/// A WireGuard file's settings.
#[derive(Debug, Default, PartialEq)]
pub struct WireGuard {
    key: String,
    pub addresses: Vec<(IpAddr, u8)>,
    pub dns: Vec<IpAddr>,
    pub mtu: Option<u32>,
    /// The [Peer] sections, cleaned.
    peers: String,
    /// The settings left out.
    pub dropped: Vec<String>,
}

impl WireGuard {
    pub fn parse(text: &str) -> Result<WireGuard> {
        let mut conf = WireGuard::default();
        let mut section = String::new();
        for line in text.lines() {
            let line = line.split('#').next().unwrap_or_default().trim();
            if line.is_empty() {
                continue;
            }
            if line.starts_with('[') {
                section = line.to_ascii_lowercase();
                match section.as_str() {
                    "[interface]" => {}
                    "[peer]" => conf.peers.push_str("\n[Peer]\n"),
                    _ => bail!("WireGuard has no section {line}"),
                }
                continue;
            }
            let (key, value) = line
                .split_once('=')
                .with_context(|| format!("not a WireGuard setting: {line}"))?;
            let (key, value) = (key.trim(), value.trim());
            let list = || {
                value
                    .split(',')
                    .map(str::trim)
                    .filter(|item| !item.is_empty())
            };
            match (section.as_str(), key.to_ascii_lowercase().as_str()) {
                ("[interface]", "privatekey") => conf.key = value.to_owned(),
                ("[interface]", "address") => {
                    for item in list() {
                        let address =
                            cidr(item).with_context(|| format!("{item} isn't an address"))?;
                        conf.addresses.push(address);
                    }
                }
                // Names in it are search domains.
                ("[interface]", "dns") => {
                    conf.dns
                        .extend(list().filter_map(|item| item.parse::<IpAddr>().ok()));
                }
                ("[interface]", "mtu") => {
                    let mtu = value.parse().ok().filter(|mtu| (576..=9000).contains(mtu));
                    conf.mtu = Some(mtu.with_context(|| format!("{value} isn't an MTU"))?);
                }
                // A client needs neither, and two tunnels with the same would clash.
                ("[interface]", "listenport" | "fwmark" | "table" | "saveconfig") => {}
                ("[interface]", "preup" | "postup" | "predown" | "postdown") => {
                    conf.dropped.push(line.to_owned());
                }
                (
                    "[peer]",
                    "publickey"
                    | "presharedkey"
                    | "allowedips"
                    | "endpoint"
                    | "persistentkeepalive",
                ) => {
                    let _ = writeln!(conf.peers, "{key} = {value}");
                }
                _ => bail!("plain WireGuard doesn't know {key}: is this file for another program?"),
            }
        }
        ensure!(
            !conf.key.is_empty(),
            "this WireGuard file has no PrivateKey"
        );
        ensure!(
            !conf.addresses.is_empty(),
            "this WireGuard file has no Address"
        );
        let peers = conf.peers.to_ascii_lowercase();
        ensure!(
            peers.contains("publickey") && peers.contains("endpoint"),
            "this WireGuard file has no [Peer] with a PublicKey and an Endpoint"
        );
        Ok(conf)
    }

    /// As `wg setconf` takes it: without what `ip` sets.
    pub fn setconf(&self) -> String {
        format!("[Interface]\nPrivateKey = {}\n{}", self.key, self.peers)
    }

    fn clean(&self) -> String {
        let list = |items: Vec<String>| items.join(", ");
        let mut text = format!(
            "[Interface]\nPrivateKey = {}\nAddress = {}\n",
            self.key,
            list(
                self.addresses
                    .iter()
                    .map(|(ip, bits)| format!("{ip}/{bits}"))
                    .collect()
            )
        );
        if !self.dns.is_empty() {
            let _ = writeln!(
                text,
                "DNS = {}",
                list(self.dns.iter().map(IpAddr::to_string).collect())
            );
        }
        if let Some(mtu) = self.mtu {
            let _ = writeln!(text, "MTU = {mtu}");
        }
        text + &self.peers
    }
}

/// What an OpenVPN file may set. None of these runs a program, loads one or writes a file.
const OPENVPN: &[&str] = &[
    "client",
    "tls-client",
    "pull",
    "proto",
    "remote",
    "remote-random",
    "remote-random-hostname",
    "port",
    "rport",
    "nobind",
    "float",
    "resolv-retry",
    "connect-retry",
    "connect-retry-max",
    "connect-timeout",
    "server-poll-timeout",
    "persist-key",
    "persist-tun",
    "cipher",
    "data-ciphers",
    "data-ciphers-fallback",
    "ncp-ciphers",
    "auth",
    "auth-nocache",
    "auth-retry",
    "tls-version-min",
    "tls-version-max",
    "tls-cipher",
    "tls-ciphersuites",
    "tls-cert-profile",
    "tls-groups",
    "remote-cert-tls",
    "remote-cert-eku",
    "remote-cert-ku",
    "verify-x509-name",
    "peer-fingerprint",
    "key-direction",
    "compress",
    "comp-lzo",
    "allow-compression",
    "tun-mtu",
    "tun-mtu-extra",
    "fragment",
    "mssfix",
    "sndbuf",
    "rcvbuf",
    "ping",
    "ping-restart",
    "ping-exit",
    "keepalive",
    "explicit-exit-notify",
    "reneg-sec",
    "hand-window",
    "tran-window",
    "topology",
    "redirect-gateway",
    "dhcp-option",
    "verb",
    "mute",
];
/// What it may hold, or name a file for, which then goes in it.
const INLINE: &[&str] = &[
    "ca",
    "cert",
    "key",
    "extra-certs",
    "tls-auth",
    "tls-crypt",
    "tls-crypt-v2",
];
/// OpenVPN cuts lines at 255 letters and reads the rest as a line of its own.
const LONGEST: usize = 200;

#[derive(Debug, Default, PartialEq)]
pub struct OpenVpn {
    pub text: String,
    /// The settings left out.
    pub dropped: Vec<String>,
    /// Whether it asks for a username and password.
    pub asks: bool,
}

/// `text` with only the settings known to be safe. The files it names are read from `folder`; with
/// none, naming one is an error.
pub fn openvpn(text: &str, folder: Option<&Path>) -> Result<OpenVpn> {
    let mut conf = OpenVpn {
        text: "dev tun\n".into(),
        ..OpenVpn::default()
    };
    clean(text, folder, &mut conf)?;
    ensure!(
        conf.text.contains("\nremote "),
        "this OpenVPN file names no server to connect to"
    );
    Ok(conf)
}

fn clean(text: &str, folder: Option<&Path>, conf: &mut OpenVpn) -> Result<()> {
    let mut lines = text.lines().map(str::trim);
    while let Some(line) = lines.next() {
        if line.is_empty() || line.starts_with(['#', ';']) {
            continue;
        }
        ensure!(
            line.len() <= LONGEST,
            "a line in this OpenVPN file is too long"
        );
        if let Some(tag) = line
            .strip_prefix('<')
            .and_then(|rest| rest.strip_suffix('>'))
        {
            let end = format!("</{tag}>");
            let mut inner = String::new();
            loop {
                let line = lines
                    .next()
                    .with_context(|| format!("<{tag}> never ends"))?;
                if line == end {
                    break;
                }
                ensure!(
                    line.len() <= LONGEST,
                    "a line in this OpenVPN file is too long"
                );
                inner.push_str(line);
                inner.push('\n');
            }
            if tag == "connection" {
                conf.text.push_str("<connection>\n");
                clean(&inner, folder, conf)?;
                conf.text.push_str("</connection>\n");
            } else if INLINE.contains(&tag) {
                let _ = write!(conf.text, "<{tag}>\n{inner}{end}\n");
            } else {
                conf.dropped.push(format!("<{tag}>"));
            }
            continue;
        }
        let words: Vec<&str> = line.split_whitespace().collect();
        let Some((&word, rest)) = words.split_first() else {
            continue;
        };
        match word {
            // The file's device is tun, whatever it's called.
            "dev" | "dev-type" => {
                ensure!(
                    !rest.iter().any(|dev| dev.starts_with("tap")),
                    "tap OpenVPN isn't supported"
                );
            }
            "auth-user-pass" => {
                conf.asks = true;
                conf.text.push_str("auth-user-pass\n");
            }
            word if INLINE.contains(&word) => {
                let (Some(folder), Some(file)) = (folder, rest.first()) else {
                    bail!("it names a file: {line}");
                };
                let file = folder.join(file.trim_matches(['"', '\'']));
                let inner = fs::read_to_string(&file)
                    .with_context(|| format!("can't read {}, which it names", file.display()))?;
                let end = format!("</{word}>");
                ensure!(
                    inner
                        .lines()
                        .all(|line| line.len() <= LONGEST && !line.contains(&end)),
                    "{} isn't a key or a certificate",
                    file.display()
                );
                let _ = write!(conf.text, "<{word}>\n{}\n{end}\n", inner.trim());
                if let (Some(way @ ("0" | "1")), "tls-auth") = (rest.get(1).copied(), word) {
                    let _ = writeln!(conf.text, "key-direction {way}");
                }
            }
            "pkcs12" => bail!("PKCS #12 files aren't supported: split it into ca, cert and key"),
            word if OPENVPN.contains(&word) => {
                conf.text.push_str(&words.join(" "));
                conf.text.push('\n');
            }
            _ => conf.dropped.push(line.to_owned()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const WG: &str = "[Interface]\nPrivateKey = a2V5\nAddress = 10.2.0.2/32, fd00::2/128 # mine\n\
        DNS = 10.2.0.1, lan\nListenPort = 51820\nPostUp = touch /pwned\nMTU = 1380\n\n\
        [Peer]\nPublicKey = cGVlcg==\nAllowedIPs = 0.0.0.0/0, ::/0\nEndpoint = 192.0.2.1:51820\n";

    #[test]
    fn a_wireguard_file_keeps_its_settings_and_loses_its_commands() {
        let conf = WireGuard::parse(WG).unwrap();
        assert_eq!(conf.addresses.len(), 2);
        assert_eq!(conf.dns, ["10.2.0.1".parse::<IpAddr>().unwrap()]);
        assert_eq!(conf.mtu, Some(1380));
        assert_eq!(conf.dropped, ["PostUp = touch /pwned"]);
        let clean = conf.clean();
        assert!(
            !clean.contains("pwned") && !clean.contains("ListenPort"),
            "{clean}"
        );
        let again = WireGuard::parse(&clean).unwrap();
        assert_eq!(
            (again.addresses, again.peers),
            (conf.addresses, conf.peers.clone())
        );
        assert!(!conf_has_ip_settings(
            &WireGuard::parse(WG).unwrap().setconf()
        ));
    }

    fn conf_has_ip_settings(text: &str) -> bool {
        ["Address", "DNS", "MTU"]
            .iter()
            .any(|key| text.contains(key))
    }

    #[test]
    fn a_wireguard_file_that_cannot_connect_is_refused() {
        for (without, why) in [
            ("PrivateKey = a2V5\n", "PrivateKey"),
            ("Endpoint = 192.0.2.1:51820\n", "Endpoint"),
        ] {
            let error = WireGuard::parse(&WG.replace(without, "")).unwrap_err();
            assert!(error.to_string().contains(why), "{error}");
        }
        assert!(
            WireGuard::parse(&WG.replace("MTU = 1380", "Jc = 4")).is_err(),
            "AmneziaWG's"
        );
    }

    #[test]
    fn an_openvpn_file_never_keeps_what_runs_or_writes() {
        let conf = openvpn(
            "client\r\ndev tun0\r\nremote 192.0.2.1 443\r\nscript-security 2\nup /tmp/evil\n\
             plugin evil.so\n\"up\" /tmp/evil\n--up /tmp/evil\nlog /etc/passwd\n<ca>\nUP\n</ca>\n\
             <connection>\nremote 192.0.2.2 1194 udp\nup /tmp/evil\n</connection>\n",
            None,
        )
        .unwrap();
        assert_eq!(
            conf.text,
            "dev tun\nclient\nremote 192.0.2.1 443\n<ca>\nUP\n</ca>\n\
             <connection>\nremote 192.0.2.2 1194 udp\n</connection>\n"
        );
        assert_eq!(conf.dropped.len(), 7);
        assert!(!conf.asks);
    }

    #[test]
    fn an_openvpn_line_too_long_for_openvpn_is_refused() {
        let long = format!(
            "remote 192.0.2.1 443\nverb {}up /tmp/evil\n",
            " 3".repeat(125)
        );
        assert!(openvpn(&long, None).is_err());
        let long = format!(
            "remote 192.0.2.1 443\n<ca>\n{}</ca>\nup x\n</ca>\n",
            "A".repeat(255)
        );
        assert!(openvpn(&long, None).is_err());
    }

    #[test]
    fn an_openvpn_file_only_reads_files_beside_one_of_the_users() {
        let folder = std::env::temp_dir().join(format!("vpn-cli-files-{}", std::process::id()));
        fs::create_dir_all(&folder).unwrap();
        fs::write(folder.join("ta.key"), "SECRET\n").unwrap();
        let text = "remote 192.0.2.1 443\ntls-auth ta.key 1\nauth-user-pass login.txt\n";
        let conf = openvpn(text, Some(&folder)).unwrap();
        fs::remove_dir_all(&folder).unwrap();
        assert!(
            conf.text
                .contains("<tls-auth>\nSECRET\n</tls-auth>\nkey-direction 1\n")
        );
        assert!(conf.asks && !conf.text.contains("login.txt"));
        assert!(openvpn(text, None).is_err());
    }

    #[test]
    fn names_are_interface_names() {
        assert!(is_name("home-ch_1"));
        for bad in ["", "-x", "a/b", "a b", "sixteen-letters-", "..", "ñ"] {
            assert!(!is_name(bad), "{bad}");
        }
        assert_eq!(cidr("10.0.0.0/8"), Some(("10.0.0.0".parse().unwrap(), 8)));
        assert_eq!(cidr("::1").map(|(_, bits)| bits), Some(128));
        assert_eq!((cidr("10.0.0.0/33"), cidr("example.com")), (None, None));
    }
}

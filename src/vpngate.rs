//! VPN Gate: free servers run by volunteers, no account needed. Its list and its servers' files
//! come from strangers, so each file is rebuilt from settings known to be safe, and one that asks
//! for anything else is passed over.

use std::fs;
use std::io::{BufRead as _, BufReader};
use std::net::{IpAddr, SocketAddr, TcpStream};
use std::path::Path;
use std::process::Stdio;
use std::sync::mpsc::channel;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};

use crate::files::{self, Tunnel};
use crate::sys;

const LIST: &str = "https://www.vpngate.net/api/iphone/";
const FRESH: Duration = Duration::from_secs(3600);
/// How many servers are timed, and how many go in a tunnel's file, to try in turn: they often
/// turn people away.
const TIMED: usize = 24;
pub const TRIES: usize = 6;
/// How long a server has to let us in when asked.
const PATIENCE: Duration = Duration::from_secs(12);

#[derive(Clone, Debug, PartialEq)]
pub struct Server {
    pub ip: IpAddr,
    pub country: String,
    port: u16,
    proto: &'static str,
    /// Its certificate authority, cipher and digest: servers that share them go in one file.
    settings: String,
}

/// The servers in `country`, or anywhere, the quickest to answer from here first.
pub fn servers(country: Option<&str>) -> Result<Vec<Server>> {
    let mut servers: Vec<Server> = parse(&list()?)
        .into_iter()
        .filter(|server| country.is_none_or(|country| server.country == country))
        .take(TIMED)
        .collect();
    ensure!(
        !servers.is_empty(),
        "VPN Gate has no server {}right now",
        country
            .map(|country| format!("in {country} "))
            .unwrap_or_default()
    );
    let times: Vec<Duration> = std::thread::scope(|scope| {
        let timing: Vec<_> = servers
            .iter()
            .map(|server| scope.spawn(|| time(server)))
            .collect();
        timing
            .into_iter()
            .map(|time| time.join().unwrap_or(Duration::MAX))
            .collect()
    });
    let mut timed: Vec<_> = times.into_iter().zip(servers.drain(..)).collect();
    // Stable: those that can't be timed keep the list's order, best first.
    timed.sort_by_key(|(time, _)| *time);
    let mut servers: Vec<Server> = timed.into_iter().map(|(_, server)| server).collect();
    if let Some(at) = willing(&servers[..servers.len().min(TRIES)])? {
        servers[..=at].rotate_right(1);
    }
    Ok(servers)
}

/// The first of `servers` to let us in, asked side by side: many turn people away, and finding
/// that out in turn takes most of a minute. OpenVPN's null device needs no root, and changes
/// nothing on this computer.
fn willing(servers: &[Server]) -> Result<Option<usize>> {
    let folder = sys::folder()?.join("run");
    sys::private_folder(&folder)?;
    let (tx, answers) = channel();
    let mut asking = Vec::new();
    for (at, server) in servers.iter().enumerate() {
        let file = folder.join(format!("ask-{}-{at}.ovpn", std::process::id()));
        let tunnel = write(std::slice::from_ref(server), &file)?;
        let login = file.with_extension("login");
        let child = sys::command("openvpn")
            .arg("--config")
            .arg(&file)
            .arg("--auth-user-pass")
            .arg(&login)
            .args([
                "--dev",
                "null",
                "--ifconfig-noexec",
                "--route-noexec",
                "--script-security",
                "1",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn();
        if let Ok(mut child) = child {
            if let Some(said) = child.stdout.take() {
                let tx = tx.clone();
                std::thread::spawn(move || {
                    let mut lines = BufReader::new(said).lines().map_while(Result::ok);
                    if lines.any(|line| line.contains("Initialization Sequence Completed")) {
                        // Another may have answered first, and nobody's listening.
                        let _ = tx.send(at);
                    }
                });
            }
            asking.push((child, tunnel));
        }
    }
    // Once every one has said no, there's nothing to wait for.
    drop(tx);
    let first = answers.recv_timeout(PATIENCE).ok();
    for (mut child, tunnel) in asking {
        let _ = child.kill();
        let _ = child.wait();
        files::remove(&tunnel)?;
    }
    Ok(first)
}

/// How long it takes to answer, or the longest there is if it doesn't, or it's on UDP.
fn time(server: &Server) -> Duration {
    let start = Instant::now();
    let address = SocketAddr::new(server.ip, server.port);
    match server.proto {
        "tcp" if TcpStream::connect_timeout(&address, Duration::from_secs(2)).is_ok() => {
            start.elapsed()
        }
        _ => Duration::MAX,
    }
}

/// The list, fetched once an hour at most.
fn list() -> Result<String> {
    let file = sys::folder()?.join("vpngate.csv");
    let age = fs::metadata(&file).and_then(|meta| meta.modified()).ok();
    if age
        .and_then(|at| at.elapsed().ok())
        .is_some_and(|age| age < FRESH)
    {
        return Ok(fs::read_to_string(&file)?);
    }
    let said = sys::run(
        &["curl", "-fsS", "--proto", "=https", "-m", "40", LIST],
        None,
    );
    match said {
        Ok(list) if !parse(&list).is_empty() => {
            sys::write_private(&file, &list)?;
            Ok(list)
        }
        // An old list beats none.
        _ if file.exists() => Ok(fs::read_to_string(&file)?),
        Ok(_) => anyhow::bail!("VPN Gate's list has no usable server"),
        Err(why) => Err(why.context("can't get VPN Gate's list")),
    }
}

/// The servers in the list whose files are safe, in its order.
fn parse(list: &str) -> Vec<Server> {
    (list.lines())
        .filter(|line| !line.starts_with(['*', '#']))
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(',').collect();
            let country = fields.get(6).filter(|code| code.len() == 2)?;
            let file = String::from_utf8(base64(fields.last()?)?).ok()?;
            server(&file, country)
        })
        .collect()
}

fn server(file: &str, country: &str) -> Option<Server> {
    let conf = files::openvpn(file, None)
        .ok()
        .filter(|conf| conf.dropped.is_empty())?;
    let value = |key: &str| {
        let mut words = conf.text.lines().map(str::split_whitespace);
        words.find_map(|mut words| (words.next() == Some(key)).then(|| words.collect::<Vec<_>>()))
    };
    let remote = value("remote")?;
    let ca = conf.text.split_once("<ca>")?.1.split_once("</ca>")?.0;
    Some(Server {
        ip: remote.first()?.parse().ok()?,
        port: remote.get(1)?.parse().ok()?,
        proto: if value("proto")?.first()?.starts_with("tcp") {
            "tcp"
        } else {
            "udp"
        },
        country: country.to_ascii_uppercase(),
        settings: format!(
            "data-ciphers {}\nauth {}\n<ca>{ca}</ca>\n",
            value("data-ciphers").or_else(|| value("cipher"))?.first()?,
            value("auth")?.first()?,
        ),
    })
}

/// Writes a file that tries `servers` in turn, those that share the first's settings, with VPN
/// Gate's public login. Its certificates are from Let's Encrypt, as anyone's can be, so the name
/// on them has to be VPN Gate's.
pub fn write(servers: &[Server], path: &Path) -> Result<Tunnel> {
    let first = servers.first().context("no VPN Gate server left to try")?;
    let mut text = String::from(
        "client\ndev tun\nnobind\nauth-user-pass\nauth-retry nointeract\nconnect-timeout 8\n\
         connect-retry 1 2\nresolv-retry 0\nverify-x509-name opengw.net name\n",
    );
    for server in servers
        .iter()
        .filter(|server| server.settings == first.settings)
    {
        text += &format!("remote {} {} {}\n", server.ip, server.port, server.proto);
    }
    text += &first.settings;
    sys::write_private(path, &text)?;
    sys::write_private(&path.with_extension("login"), "vpn\nvpn\n")?;
    Tunnel::at(path.to_owned()).context("a tunnel file has a name")
}

fn base64(text: &str) -> Option<Vec<u8>> {
    let mut bytes = Vec::with_capacity(text.len() / 4 * 3);
    let (mut held, mut bits) = (0u32, 0);
    for letter in text.trim().trim_end_matches('=').bytes() {
        let value = match letter {
            b'A'..=b'Z' => letter - b'A',
            b'a'..=b'z' => letter - b'a' + 26,
            b'0'..=b'9' => letter - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        held = (held << 6) | u32::from(value);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            bytes.push(u8::try_from((held >> bits) & 0xff).ok()?);
        }
    }
    Some(bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// As VPN Gate's files read, less their comments.
    const FILE: &str = "dev tun\r\nproto tcp\r\nremote 192.0.2.7 443\r\ncipher AES-128-CBC\r\n\
        data-ciphers AES-128-CBC\r\nauth SHA1\r\nresolv-retry infinite\r\nnobind\r\npersist-key\r\n\
        persist-tun\r\nclient\r\nverb 3\r\n<ca>\r\nCA\r\n</ca>\r\n<cert>\r\nOLD\r\n</cert>\r\n\
        <key>\r\nOLD\r\n</key>\r\n";

    fn encoded(text: &str) -> String {
        sys::run(&["base64", "-w0"], Some(text)).unwrap()
    }

    #[test]
    fn a_file_that_runs_something_is_passed_over() {
        let good = encoded(FILE);
        let bad = encoded(&format!("{FILE}up /tmp/evil\r\n"));
        let list = format!(
            "*vpn_servers\r\n#HostName,IP,...\r\n\
             a,192.0.2.7,1,12,9,Japan,JP,8,5,1,7,2weeks,Someone,,{good}\r\n\
             b,192.0.2.8,1,12,9,Japan,JP,8,5,1,7,2weeks,Someone,,{bad}\r\n*\r\n"
        );
        let servers = parse(&list);
        assert_eq!(servers.len(), 1);
        assert_eq!((servers[0].port, servers[0].country.as_str()), (443, "JP"));
    }

    #[test]
    fn a_written_file_pins_the_name_and_tries_servers_alike() {
        let first = server(FILE, "JP").unwrap();
        let second = Server {
            ip: "192.0.2.8".parse().unwrap(),
            ..first.clone()
        };
        let other = Server {
            settings: "auth MD5\n".into(),
            ..first.clone()
        };
        let path = std::env::temp_dir().join(format!("vpn-cli-gate-{}.ovpn", std::process::id()));
        write(&[first, other, second], &path).unwrap();
        let text = fs::read_to_string(&path).unwrap();
        fs::remove_file(&path).unwrap();
        fs::remove_file(path.with_extension("login")).unwrap();
        assert!(text.contains("verify-x509-name opengw.net name\n"));
        assert!(text.contains("remote 192.0.2.7 443 tcp\nremote 192.0.2.8 443 tcp\ndata-ciphers"));
        assert!(!text.contains("OLD"), "its weak certificate isn't used");
        assert!(files::openvpn(&text, None).unwrap().dropped.is_empty());
    }
}

//! Tunnels that hold one app, or one site's traffic, instead of the whole computer.
//!
//! `vpn run` gives each hop a network namespace of its own. A tunnel's interface is made in the
//! namespace before it, so what it sends leaves from there, then moved into its own, where it's
//! the only way out. The app runs in the last: with a tunnel down it has no internet, and never
//! the computer's own.

use std::fs;
use std::io::Read as _;
use std::net::IpAddr;
use std::os::unix::process::{CommandExt, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::files::{Kind, Tunnel, WireGuard, cidr};
use crate::{measure, providers, sys, vpngate};

/// What an app's tunnel is called in its namespace.
const DEV: &str = "vpn0";
/// Asked through the tunnel when it names no DNS server: Quad9, which keeps no addresses.
const DNS: &str = "9.9.9.9";
/// The mark on what a per-site tunnel sends itself, so that no rule sends it back in.
pub const OWN: u32 = crate::lock::SITES | 0xff;
/// Worse than any other route, for when a tunnel's own is gone.
const LAST: &str = "4278198272";

/// Where a tunnel's interface goes, and what goes through it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Place {
    /// The namespace it's in, or the computer's own.
    pub ns: Option<String>,
    pub dev: String,
    /// The table its routes go in, when only what a rule picks goes through it.
    pub table: Option<u32>,
    /// How many tunnels it's inside of: each leaves less room in a packet.
    pub depth: u32,
}

/// `ip`, in a namespace or the computer's own.
fn ip(ns: Option<&str>, args: &[&str]) -> Vec<String> {
    let ns = ns.map(|ns| ["-n", ns]);
    let words = ["ip"]
        .into_iter()
        .chain(ns.into_iter().flatten())
        .chain(args.iter().copied());
    words.map(str::to_owned).collect()
}

/// The commands that move interface `dev` from one namespace to `place`, give it its addresses
/// and send traffic through it. Where a family has no address, that traffic is refused.
fn steps(
    dev: &str,
    from: Option<&str>,
    place: &Place,
    addresses: &[(IpAddr, u8)],
    mtu: Option<u32>,
) -> Vec<Vec<String>> {
    let to = place.ns.as_deref();
    let own = place.dev.as_str();
    let mut steps = Vec::new();
    match (from == to, to) {
        (false, Some(ns)) => {
            steps.push(ip(from, &["link", "set", dev, "netns", ns, "name", own]));
            steps.push(ip(to, &["link", "set", "lo", "up"]));
        }
        _ => steps.push(ip(to, &["link", "set", dev, "name", own])),
    }
    for (address, bits) in addresses {
        let address = format!("{address}/{bits}");
        steps.push(ip(to, &["address", "add", &address, "dev", own]));
    }
    // WireGuard needs 80 bytes of each packet, over IPv6.
    let mtu = mtu.unwrap_or(1420).min(1420 - 80 * place.depth).to_string();
    steps.push(ip(to, &["link", "set", own, "mtu", &mtu, "up"]));
    for (family, has) in [
        ("-4", addresses.iter().any(|(ip, _)| ip.is_ipv4())),
        ("-6", addresses.iter().any(|(ip, _)| ip.is_ipv6())),
    ] {
        let table = place.table.map(|table| table.to_string());
        let table = table.as_deref().map(|table| ["table", table]);
        let mut route = |args: &[&str]| {
            let args: Vec<&str> = [family]
                .iter()
                .chain(args)
                .chain(table.iter().flatten())
                .copied()
                .collect();
            steps.push(ip(to, &args));
        };
        if has {
            route(&["route", "add", "default", "dev", own]);
        }
        if place.table.is_some() {
            route(&["route", "add", "unreachable", "default", "metric", LAST]);
        }
    }
    steps
}

fn run(step: &[String], stdin: Option<&str>) -> Result<String> {
    let step: Vec<&str> = step.iter().map(String::as_str).collect();
    sys::run(&step, stdin)
}

/// As root: brings `tunnel` up at `place`, sending from namespace `from`. OpenVPN's process is
/// handed back: the tunnel lasts as long as it does.
pub fn bring_up(tunnel: &Tunnel, from: Option<&str>, place: &Place) -> Result<Option<Child>> {
    if let Some(ns) = &place.ns {
        sys::run(&["ip", "netns", "add", ns], None)?;
    }
    // Interfaces share names with everything else in `from` until they're moved.
    let made = format!("vpn{}{}", std::process::id() % 10_000_000, place.depth);
    match tunnel.kind {
        Kind::WireGuard => {
            let conf = WireGuard::parse(&fs::read_to_string(&tunnel.path)?)?;
            run(&ip(from, &["link", "add", &made, "type", "wireguard"]), None).context(
                "this kernel has no WireGuard: update it, or install your system's wireguard package",
            )?;
            let up = || -> Result<()> {
                // Its server's name is looked up from here, before the interface moves.
                let inside = from.map(|ns| ["ip", "netns", "exec", ns]);
                let wg = |args: &[&str], stdin: Option<&str>| {
                    let args: Vec<&str> = inside
                        .iter()
                        .flatten()
                        .chain(["wg"].iter())
                        .chain(args)
                        .copied()
                        .collect();
                    sys::run(&args, stdin)
                };
                wg(&["setconf", &made, "/dev/stdin"], Some(&conf.setconf()))?;
                if place.table.is_some() {
                    wg(&["set", &made, "fwmark", &OWN.to_string()], None)?;
                }
                settle(&made, from, place, &conf.addresses, conf.mtu, &conf.dns)
            };
            up().inspect_err(|_| {
                // Gone already if it was moved: its namespace goes with it.
                let _ = run(&ip(from, &["link", "delete", &made]), None);
            })?;
            Ok(None)
        }
        Kind::OpenVpn => openvpn(tunnel, from, place, &made).map(Some),
    }
}

/// Moves and routes an interface, and gives its namespace the tunnel's DNS.
fn settle(
    dev: &str,
    from: Option<&str>,
    place: &Place,
    addresses: &[(IpAddr, u8)],
    mtu: Option<u32>,
    dns: &[IpAddr],
) -> Result<()> {
    if let Some(ns) = &place.ns {
        // `ip netns exec` puts these over /etc's. Without the second, a resolver on the computer
        // could be asked, outside the tunnel.
        let folder = Path::new("/etc/netns").join(ns);
        fs::create_dir_all(&folder)?;
        let servers = if dns.is_empty() {
            vec![DNS.parse()?]
        } else {
            dns.to_vec()
        };
        let conf: String = servers
            .iter()
            .map(|server: &IpAddr| format!("nameserver {server}\n"))
            .collect();
        fs::write(folder.join("resolv.conf"), conf)?;
        let switch = fs::read_to_string("/etc/nsswitch.conf").unwrap_or_default();
        let others = switch
            .lines()
            .filter(|line| !line.trim_start().starts_with("hosts:"));
        let switch: String = others
            .chain(["hosts: files dns"])
            .flat_map(|line| [line, "\n"])
            .collect();
        fs::write(folder.join("nsswitch.conf"), switch)?;
    }
    for step in steps(dev, from, place, addresses, mtu) {
        run(&step, None)?;
    }
    if place.ns.is_none() {
        // Answers come from addresses that the computer's own routes send elsewhere.
        let _ = fs::write(
            format!("/proc/sys/net/ipv4/conf/{}/rp_filter", place.dev),
            "2",
        );
    }
    Ok(())
}

/// The command that runs OpenVPN for `place`. It sets no address, route or DNS itself: it hands
/// them to `vpn root-hook`, which does.
pub fn openvpn_command(
    tunnel: &Tunnel,
    from: Option<&str>,
    place: &Place,
    made: &str,
) -> Result<Vec<String>> {
    let own = std::env::current_exe()?;
    let own = own
        .to_str()
        .filter(|path| !path.contains(['"', '\\', '\'']));
    let own = own.context("vpn's own path has a quote in it")?;
    let place_json = serde_json::to_string(place)?;
    // OpenVPN splits this into words itself, and takes what single quotes hold as it is.
    let hook = format!(
        "'{own}' root-hook '{place_json}' '{}'",
        from.unwrap_or_default()
    );
    let mut command: Vec<String> = from
        .iter()
        .flat_map(|ns| ["ip", "netns", "exec", ns])
        .map(str::to_owned)
        .collect();
    command.extend(["openvpn", "--config"].map(str::to_owned));
    command.push(
        tunnel
            .path
            .to_str()
            .context("its path isn't text")?
            .to_owned(),
    );
    command.extend(["--dev", made, "--dev-type", "tun", "--disable-dco"].map(str::to_owned));
    command.extend(["--ifconfig-noexec", "--route-noexec", "--auth-nocache"].map(str::to_owned));
    if sys::said(5, "openvpn --help", &[]).contains("--dns-updown") {
        command.extend(["--dns-updown", "disable"].map(str::to_owned));
    }
    command.extend(["--script-security", "2", "--up"].map(str::to_owned));
    command.push(hook);
    if let Some(login) = tunnel.login() {
        let login = login.to_str().context("its path isn't text")?.to_owned();
        command.extend(["--auth-user-pass".to_owned(), login]);
    }
    if place.table.is_some() {
        command.extend(["--mark".to_owned(), OWN.to_string()]);
    }
    Ok(command)
}

fn openvpn(tunnel: &Tunnel, from: Option<&str>, place: &Place, made: &str) -> Result<Child> {
    let command = openvpn_command(tunnel, from, place, made)?;
    let (program, args) = command.split_first().context("nothing to run")?;
    let mut child = sys::command(program)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        // Ctrl+C is for the app, not for the tunnel under it.
        .process_group(0)
        .spawn()
        .context("can't run openvpn: is it installed?")?;
    let mut said = child.stdout.take().context("openvpn has an output")?;
    // Read to its end, or OpenVPN would stop once the pipe is full.
    let log = Arc::new(std::sync::Mutex::new(String::new()));
    let kept = Arc::clone(&log);
    thread::spawn(move || {
        let mut part = [0; 4096];
        while let Ok(read @ 1..) = said.read(&mut part) {
            if let Ok(mut log) = kept.lock()
                && log.len() < 64 * 1024
            {
                log.push_str(&String::from_utf8_lossy(&part[..read]));
            }
        }
    });
    let start = Instant::now();
    loop {
        let says = |text: &str| log.lock().is_ok_and(|log| log.contains(text));
        if says("Initialization Sequence Completed") {
            return Ok(child);
        }
        let ended = child.try_wait()?.is_some();
        if ended || start.elapsed() > Duration::from_secs(60) {
            let _ = child.kill();
            let _ = child.wait();
            let log = log.lock().map(|log| log.clone()).unwrap_or_default();
            let last: Vec<&str> = log.lines().rev().take(4).collect();
            let last: Vec<&str> = last.into_iter().rev().collect();
            bail!("OpenVPN didn't connect:\n{}", last.join("\n"));
        }
        thread::sleep(Duration::from_millis(100));
    }
}

/// As root, run by OpenVPN once it's connected: routes its interface as [`bring_up`] does
/// WireGuard's. What the server chose comes in the environment, and none of it is trusted.
pub fn hook(place: &str, from: &str) -> Result<()> {
    let place: Place = serde_json::from_str(place)?;
    let from = (!from.is_empty()).then_some(from);
    let env = |key: &str| std::env::var(key).ok();
    let dev = env("dev").context("OpenVPN named no interface")?;
    let mut addresses = Vec::new();
    if let Some(ip) = env("ifconfig_local") {
        addresses.push(cidr(&ip).context("the server's address isn't one")?);
    }
    if let Some(ip) = env("ifconfig_ipv6_local") {
        addresses.push(cidr(&ip).context("the server's address isn't one")?);
    }
    ensure!(!addresses.is_empty(), "the server gave no address");
    let dns: Vec<IpAddr> = (1..=32)
        .map_while(|at| env(&format!("foreign_option_{at}")))
        .filter_map(|option| {
            option
                .strip_prefix("dhcp-option DNS")?
                .trim_start_matches('6')
                .trim()
                .parse()
                .ok()
        })
        .collect();
    let mtu = env("tun_mtu")
        .and_then(|mtu| mtu.parse().ok())
        .filter(|mtu| (576..=9000).contains(mtu));
    settle(&dev, from, &place, &addresses, mtu, &dns)
}

/// The tunnels `via` names, VPN Gate's as `vpngate` or `vpngate:JP`.
pub fn named(via: &[String]) -> Result<Vec<Tunnel>> {
    ensure!(!via.is_empty(), "name a tunnel: --via NAME");
    via.iter()
        .enumerate()
        .map(|(at, name)| tunnel(name, at))
        .collect()
}

fn tunnel(name: &str, at: usize) -> Result<Tunnel> {
    let (id, country) = name
        .split_once(':')
        .map_or((name, None), |(id, to)| (id, Some(to)));
    if id.eq_ignore_ascii_case(providers::GATE) {
        let country = country.map(measure::place);
        let servers = vpngate::servers(country.as_deref())?;
        let folder = sys::folder()?.join("run");
        sys::private_folder(&folder)?;
        let best = &servers[..servers.len().min(vpngate::TRIES)];
        // Its own file for each hop of each run: two may use VPN Gate at once.
        let file = format!("vpngate-{}-{at}.ovpn", std::process::id());
        return vpngate::write(best, &folder.join(file));
    }
    match providers::find(name)? {
        providers::Target::File(tunnel) => Ok(tunnel),
        other => bail!(
            "{} takes the whole computer, not one app: add a WireGuard or OpenVPN file of yours \
             with `vpn add`, or use vpngate",
            other.name()
        ),
    }
}

/// Programs that hand what they're asked to a copy of themselves that's already running.
const SINGLE: [&str; 14] = [
    "firefox",
    "chrom",
    "brave",
    "msedge",
    "opera",
    "vivaldi",
    "thunderbird",
    "code",
    "slack",
    "discord",
    "spotify",
    "telegram",
    "gnome-terminal",
    "nautilus",
];

fn is_running_already(program: &str) -> bool {
    let name = Path::new(program)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();
    let Some(single) = SINGLE.iter().find(|single| name.contains(*single)) else {
        return false;
    };
    let processes = fs::read_dir("/proc").into_iter().flatten().flatten();
    processes
        .filter_map(|entry| fs::read_to_string(entry.path().join("comm")).ok())
        .any(|name| name.to_lowercase().starts_with(single))
}

/// Runs `command` through `via`'s tunnels, the first nearest to this computer. Returns its code.
pub fn run_app(via: &[String], command: &[String], quiet: bool) -> Result<i32> {
    let program = command.first().context("nothing to run")?;
    ensure!(
        sys::installed("ip") && sys::installed("setpriv"),
        "iproute2 and util-linux are needed"
    );
    if is_running_already(program) {
        println!(
            "{program} is running already. A new window may open in that one, outside the VPN: \
             close it first, or start it with a profile of its own."
        );
        ensure!(sys::confirm("Go on?")?, "not started");
    }
    let hops = named(via)?;
    // sudo clears most of the environment, so the app's comes in a file.
    let folder = sys::folder()?.join("run");
    sys::private_folder(&folder)?;
    let env = folder.join(format!("env-{}", std::process::id()));
    let vars: std::collections::BTreeMap<String, String> = std::env::vars_os()
        .filter_map(|(key, value)| Some((key.into_string().ok()?, value.into_string().ok()?)))
        .collect();
    sys::write_private(&env, &serde_json::to_string(&vars)?)?;
    let (uid, gid) = sys::user();
    let mut root = sys::as_root()?;
    root.args([
        "root-run",
        "--uid",
        &uid.to_string(),
        "--gid",
        &gid.to_string(),
    ])
    .arg("--env")
    .arg(&env);
    if quiet {
        root.arg("--quiet");
    }
    for hop in &hops {
        root.arg("--hop").arg(&hop.path);
    }
    // Ctrl+C is for the app: this waits for it, to leave nothing behind.
    let _signals = signals()?;
    let status = root
        .arg("--")
        .args(command)
        .status()
        .context("can't run sudo");
    let _ = fs::remove_file(&env);
    for hop in hops.iter().filter(|hop| hop.path.starts_with(&folder)) {
        let _ = fs::remove_file(&hop.path);
        let _ = fs::remove_file(hop.path.with_extension("login"));
    }
    Ok(code(status?))
}

fn code(status: std::process::ExitStatus) -> i32 {
    status
        .code()
        .unwrap_or_else(|| 128 + status.signal().unwrap_or(0))
}

/// Keeps this process going through Ctrl+C and the like, which the app gets too. Set once one
/// comes.
fn signals() -> Result<Arc<AtomicBool>> {
    let stop = Arc::new(AtomicBool::new(false));
    for signal in [
        signal_hook::consts::SIGINT,
        signal_hook::consts::SIGTERM,
        signal_hook::consts::SIGHUP,
        signal_hook::consts::SIGQUIT,
    ] {
        signal_hook::flag::register(signal, Arc::clone(&stop))?;
    }
    Ok(stop)
}

/// The namespaces of one run, and OpenVPN's processes in them. All go when it does.
#[derive(Default)]
struct Hops {
    names: Vec<String>,
    openvpn: Vec<Child>,
}

impl Drop for Hops {
    fn drop(&mut self) {
        for child in self.openvpn.iter_mut().rev() {
            let _ = child.kill();
            let _ = child.wait();
        }
        for ns in self.names.iter().rev() {
            clear(ns);
        }
    }
}

fn clear(ns: &str) {
    if let Err(why) = sys::run(&["ip", "netns", "delete", ns], None) {
        eprintln!("{why:#}");
    }
    let _ = fs::remove_dir_all(Path::new("/etc/netns").join(ns));
}

fn processes_in(ns: &str) -> usize {
    sys::run(&["ip", "netns", "pids", ns], None).map_or(0, |pids| pids.lines().count())
}

/// Clears away what a run that was killed left behind.
fn sweep() {
    let all = sys::run(&["ip", "netns", "list"], None).unwrap_or_default();
    for ns in all
        .lines()
        .filter_map(|line| line.split_whitespace().next())
    {
        let owner = ns
            .strip_prefix("vpn-")
            .and_then(|rest| rest.split_once('-'));
        let dead = owner.is_some_and(|(pid, at)| {
            let numbers = [pid, at].iter().all(|part| part.parse::<u32>().is_ok());
            numbers && !Path::new("/proc").join(pid).exists()
        });
        if dead && processes_in(ns) == 0 {
            clear(ns);
        }
    }
}

/// What `vpn run` hands to root.
pub struct AsRoot {
    pub uid: u32,
    pub gid: u32,
    pub env: PathBuf,
    pub hops: Vec<PathBuf>,
    pub quiet: bool,
    pub command: Vec<String>,
}

/// As root: brings the tunnels up one inside the other, runs the app in the last as the user, and
/// clears up once nothing runs there. Returns the app's code.
pub fn run_as_root(run: &AsRoot) -> Result<i32> {
    ensure!(sys::is_root(), "only `vpn run` runs this");
    let stop = signals()?;
    sweep();
    let mut hops = Hops::default();
    for (depth, path) in (0u32..).zip(&run.hops) {
        let tunnel = Tunnel::at(path.clone()).context("not a tunnel's file")?;
        let from = hops.names.last().cloned();
        let ns = format!("vpn-{}-{depth}", std::process::id());
        // Named before it's made, so that one made in part is cleared too.
        hops.names.push(ns.clone());
        let place = Place {
            ns: Some(ns),
            dev: DEV.into(),
            table: None,
            depth,
        };
        hops.openvpn
            .extend(bring_up(&tunnel, from.as_deref(), &place)?);
        ensure!(!stop.load(Ordering::Relaxed), "stopped");
    }
    let last = hops.names.last().context("no tunnel")?.clone();
    let own = std::env::current_exe()?;
    let mut app = sys::command("ip");
    app.args(["netns", "exec", &last]);
    if run.uid != 0 {
        let (uid, gid) = (run.uid.to_string(), run.gid.to_string());
        app.args([
            "setpriv",
            "--reuid",
            &uid,
            "--regid",
            &gid,
            "--init-groups",
            "--",
        ]);
    }
    app.arg(own).arg("enter").arg("--env").arg(&run.env);
    if run.quiet {
        app.arg("--quiet");
    }
    let status = app
        .arg("--")
        .args(&run.command)
        .status()
        .context("can't start it")?;
    let mut said = false;
    // Some programs go on in the background after the one started ends.
    while processes_in(&last) > 0 && !stop.load(Ordering::Relaxed) {
        if !said {
            println!("Still open: the VPN stays until it's closed, or Ctrl+C.");
            said = true;
        }
        thread::sleep(Duration::from_millis(500));
    }
    Ok(code(status))
}

/// As the user, inside the tunnels: becomes the app, with the environment it was asked from.
pub fn enter(env: &Path, quiet: bool, command: &[String]) -> Result<()> {
    let vars: std::collections::BTreeMap<String, String> =
        serde_json::from_str(&fs::read_to_string(env)?)?;
    fs::remove_file(env)?;
    if !quiet {
        match measure::look("") {
            Some(seen) => eprintln!("The internet sees this app at {}", seen.says()),
            None => eprintln!("The tunnel is up, but the internet doesn't answer through it yet"),
        }
    }
    let (program, args) = command.split_first().context("nothing to run")?;
    let mut app = Command::new(program);
    app.args(args).env_clear().envs(vars);
    Err(app.exec()).with_context(|| format!("can't run {program}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(steps: &[Vec<String>]) -> Vec<String> {
        steps.iter().map(|step| step.join(" ")).collect()
    }

    #[test]
    fn a_hop_goes_from_the_namespace_before_it_into_its_own() {
        let place = Place {
            ns: Some("b".into()),
            dev: "vpn0".into(),
            table: None,
            depth: 1,
        };
        let steps = steps(
            "made",
            Some("a"),
            &place,
            &[cidr("10.0.0.2").unwrap()],
            None,
        );
        assert_eq!(
            lines(&steps),
            [
                "ip -n a link set made netns b name vpn0",
                "ip -n b link set lo up",
                "ip -n b address add 10.0.0.2/32 dev vpn0",
                "ip -n b link set vpn0 mtu 1340 up",
                "ip -n b -4 route add default dev vpn0",
            ]
        );
    }

    #[test]
    fn a_sites_tunnel_refuses_what_it_cannot_carry() {
        let place = Place {
            ns: None,
            dev: "vpns0".into(),
            table: Some(7101),
            depth: 0,
        };
        let steps = steps(
            "made",
            None,
            &place,
            &[cidr("10.0.0.2").unwrap()],
            Some(1380),
        );
        assert_eq!(
            lines(&steps),
            [
                "ip link set made name vpns0",
                "ip address add 10.0.0.2/32 dev vpns0",
                "ip link set vpns0 mtu 1380 up",
                "ip -4 route add default dev vpns0 table 7101",
                "ip -4 route add unreachable default metric 4278198272 table 7101",
                "ip -6 route add unreachable default metric 4278198272 table 7101",
            ]
        );
    }
}

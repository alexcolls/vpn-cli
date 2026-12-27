//! The VPNs: providers with an official Linux program, VPN Gate, the user's own files, and the
//! connections NetworkManager keeps. How to tell what each is doing, and turn it on and off.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::thread;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use crate::files::{self, Kind, Tunnel};
use crate::{sys, vpngate};

/// A VPN with an official Linux program, and the commands that drive it, each run with `sh -c`.
#[derive(Debug)]
pub struct Vpn {
    /// What the user calls it.
    pub id: &'static str,
    pub name: &'static str,
    /// What its row says of it.
    pub about: &'static str,
    /// Whether its Linux program is.
    pub open_source: bool,
    /// Whether `to` takes a country's two-letter code.
    pub by_code: bool,
    pub paid: bool,
    /// Its program: it's installed once that's on the PATH.
    pub program: &'static str,
    /// Its official installer, run once the user says yes, or none where it's a download from
    /// `page`, which is where to sign up too.
    pub install: &'static str,
    pub page: &'static str,
    /// What turns it on, none where that needs a place, and off.
    pub on: &'static str,
    pub off: &'static str,
    /// What signs in, if there's anything to.
    pub sign_in: &'static str,
    /// What succeeds only while it's signed out; none where that can't be told.
    pub signed_out: &'static str,
    /// What lists its places, and what goes to the one typed, `$1`; none where it picks itself.
    pub places: &'static str,
    pub to: &'static str,
    /// What tells whether it's on, and how a line of what it says starts then.
    pub status: &'static str,
    pub on_line: &'static str,
}

/// The providers, the free ones first.
pub const VPNS: [Vpn; 10] = [
    Vpn {
        id: "proton",
        name: "Proton VPN",
        about: "open source; free with no data limit",
        open_source: true,
        by_code: true,
        paid: false,
        program: "protonvpn",
        install: "cd \"$(mktemp -d)\" && curl -fsSLO https://repo.protonvpn.com/debian/dists/stable/main/binary-all/protonvpn-stable-release_1.0.10_all.deb && sudo dpkg -i ./protonvpn-stable-release_1.0.10_all.deb && sudo apt-get update && sudo apt-get install -y proton-vpn-cli",
        page: "https://protonvpn.com/support/linux-cli",
        on: "protonvpn connect",
        off: "protonvpn disconnect",
        sign_in: "printf 'Proton username: ' && read -r user && protonvpn signin \"$user\"",
        signed_out: "protonvpn info 2>/dev/null | grep -q \"Account: 'None'\"",
        places: "protonvpn countries",
        to: "protonvpn connect --country \"$1\"",
        status: "protonvpn status",
        on_line: "Status: Connected",
    },
    Vpn {
        id: "windscribe",
        name: "Windscribe",
        about: "open source; free up to 10 GB a month",
        open_source: true,
        by_code: true,
        paid: false,
        program: "windscribe-cli",
        install: "url=$(curl -fsSL https://api.github.com/repos/Windscribe/Desktop-App/releases/latest | grep -o \"https://[^\\\"]*/windscribe-cli_[^\\\"]*_$(dpkg --print-architecture).deb\" | head -n 1) && cd \"$(mktemp -d)\" && curl -fsSLo windscribe-cli.deb \"$url\" && sudo apt-get install -y ./windscribe-cli.deb",
        page: "https://windscribe.com/download",
        on: "windscribe-cli connect",
        off: "windscribe-cli disconnect",
        sign_in: "windscribe-cli login",
        signed_out: "windscribe-cli status 2>/dev/null | grep -q 'Logged out'",
        places: "windscribe-cli locations",
        to: "windscribe-cli connect \"$1\"",
        status: "windscribe-cli status",
        on_line: "Connection: Connected",
    },
    Vpn {
        id: "adguard",
        name: "AdGuard VPN",
        about: "free up to 3 GB a month",
        open_source: false,
        by_code: true,
        paid: false,
        program: "adguardvpn-cli",
        install: "curl -fsSL https://raw.githubusercontent.com/AdguardTeam/AdGuardVPNCLI/master/scripts/release/install.sh | sh -s -- -v",
        page: "https://adguard-vpn.com/en/linux-cli/overview.html",
        on: "adguardvpn-cli connect",
        off: "adguardvpn-cli disconnect",
        sign_in: "adguardvpn-cli login",
        signed_out: "",
        places: "adguardvpn-cli list-locations",
        to: "adguardvpn-cli connect -l \"$1\"",
        status: "adguardvpn-cli status",
        on_line: "Connected to",
    },
    Vpn {
        id: "warp",
        name: "Cloudflare WARP",
        about: "free; no account, no choice of country",
        open_source: false,
        by_code: false,
        paid: false,
        program: "warp-cli",
        install: ". /etc/os-release; dist=${UBUNTU_CODENAME:-$VERSION_CODENAME}; [ \"$ID\" = kali ] && dist=trixie; curl -fsSL https://pkg.cloudflareclient.com/pubkey.gpg | sudo gpg --yes --dearmor -o /usr/share/keyrings/cloudflare-warp-archive-keyring.gpg && echo \"deb [signed-by=/usr/share/keyrings/cloudflare-warp-archive-keyring.gpg] https://pkg.cloudflareclient.com/ $dist main\" | sudo tee /etc/apt/sources.list.d/cloudflare-client.list >/dev/null && sudo apt-get update && sudo apt-get install -y cloudflare-warp",
        page: "https://pkg.cloudflareclient.com/",
        on: "warp-cli registration show >/dev/null 2>&1 || warp-cli registration new; warp-cli connect",
        off: "warp-cli disconnect",
        sign_in: "",
        signed_out: "",
        places: "",
        to: "",
        status: "warp-cli status",
        on_line: "Status update: Connected",
    },
    Vpn {
        id: "tailscale",
        name: "Tailscale",
        about: "open source; out through a machine of yours",
        open_source: true,
        by_code: false,
        paid: false,
        program: "tailscale",
        install: "curl -fsSL https://tailscale.com/install.sh | sh",
        page: "https://tailscale.com/download/linux",
        on: "",
        off: "tailscale set --exit-node= 2>/dev/null || sudo tailscale set --exit-node=",
        sign_in: "sudo tailscale up",
        // Stopped or signed out.
        signed_out: "! tailscale status >/dev/null 2>&1",
        places: "tailscale exit-node list",
        to: "tailscale set --exit-node=\"$1\" --exit-node-allow-lan-access 2>/dev/null || sudo tailscale set --exit-node=\"$1\" --exit-node-allow-lan-access",
        status: "tailscale status --json",
        on_line: "\"ExitNodeStatus\": {",
    },
    Vpn {
        id: "mullvad",
        name: "Mullvad",
        about: "open source; an account number, no email",
        open_source: true,
        by_code: true,
        paid: true,
        program: "mullvad",
        install: "sudo curl -fsSLo /usr/share/keyrings/mullvad-keyring.asc https://repository.mullvad.net/deb/mullvad-keyring.asc && echo \"deb [signed-by=/usr/share/keyrings/mullvad-keyring.asc arch=$(dpkg --print-architecture)] https://repository.mullvad.net/deb/stable stable main\" | sudo tee /etc/apt/sources.list.d/mullvad.list >/dev/null && sudo apt-get update && sudo apt-get install -y mullvad-vpn",
        page: "https://mullvad.net/download/vpn/linux",
        on: "mullvad connect",
        off: "mullvad disconnect",
        sign_in: "mullvad account login",
        // Connected while signed out, Mullvad blocks every connection until it's turned off.
        signed_out: "! mullvad account get 2>/dev/null | grep -q 'account:'",
        places: "mullvad relay list",
        to: "mullvad relay set location \"$(printf %s \"$1\" | tr A-Z a-z)\" && mullvad connect",
        status: "mullvad status",
        on_line: "Connected",
    },
    Vpn {
        id: "ivpn",
        name: "IVPN",
        about: "open source; an account ID, no email",
        open_source: true,
        by_code: true,
        paid: true,
        program: "ivpn",
        install: "curl -fsSL https://repo.ivpn.net/stable/debian/generic.gpg | gpg --dearmor | sudo tee /usr/share/keyrings/ivpn-archive-keyring.gpg >/dev/null && curl -fsSL https://repo.ivpn.net/stable/debian/generic.list | sudo tee /etc/apt/sources.list.d/ivpn.list >/dev/null && sudo apt-get update && sudo apt-get install -y ivpn",
        page: "https://www.ivpn.net/apps-linux/",
        on: "ivpn connect -fastest",
        off: "ivpn disconnect",
        sign_in: "printf 'IVPN account ID: ' && read -r id && ivpn login \"$id\"",
        signed_out: "",
        places: "ivpn servers",
        to: "ivpn connect -any -cc \"$1\"",
        status: "ivpn status",
        on_line: "VPN : CONNECTED",
    },
    Vpn {
        id: "nord",
        name: "NordVPN",
        about: "open source app",
        open_source: true,
        by_code: true,
        paid: true,
        program: "nordvpn",
        install: "f=$(mktemp) && curl -fsSLo \"$f\" https://downloads.nordcdn.com/apps/linux/install.sh && sh \"$f\" && sudo usermod -aG nordvpn \"$USER\" && echo 'Log out and in again, for your user to use NordVPN.'",
        page: "https://nordvpn.com/download/linux/",
        on: "nordvpn connect",
        off: "nordvpn disconnect",
        sign_in: "nordvpn login",
        signed_out: "",
        places: "nordvpn countries",
        to: "nordvpn connect \"$1\"",
        status: "nordvpn status",
        on_line: "Status: Connected",
    },
    Vpn {
        id: "express",
        name: "ExpressVPN",
        about: "signed in once in its own app",
        open_source: false,
        by_code: false,
        paid: true,
        program: "expressvpnctl",
        install: "",
        page: "https://www.expressvpn.com/vpn-download/vpn-linux",
        on: "expressvpnctl background enable >/dev/null 2>&1; expressvpnctl connect",
        off: "expressvpnctl disconnect",
        sign_in: "",
        signed_out: "",
        places: "expressvpnctl get regions",
        to: "expressvpnctl connect \"$1\"",
        status: "expressvpnctl get connectionstate",
        on_line: "Connected",
    },
    Vpn {
        id: "pia",
        name: "PIA",
        about: "Private Internet Access; open source app",
        open_source: true,
        by_code: false,
        paid: true,
        program: "piactl",
        install: "",
        page: "https://www.privateinternetaccess.com/download/linux-vpn",
        on: "piactl background enable && piactl connect",
        off: "piactl disconnect",
        sign_in: "",
        signed_out: "",
        places: "piactl get regions",
        to: "piactl set region \"$1\" && piactl connect",
        status: "piactl get connectionstate",
        on_line: "Connected",
    },
];

/// What VPN Gate goes by.
pub const GATE: &str = "vpngate";
/// How NetworkManager's connections of ours are named: this, then the tunnel's name.
const OURS: &str = "vpn-cli ";
/// How many seconds a VPN's program has to say how it is: Proton's takes seven at times.
const ANSWER: u32 = 20;
/// How long a VPN has to come on, and to go off.
const SETTLE: Duration = Duration::from_secs(10);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum State {
    NotInstalled,
    SignedOut,
    Off,
    On,
}

impl State {
    pub fn says(self) -> &'static str {
        match self {
            State::NotInstalled => "not installed",
            State::SignedOut => "signed out",
            State::Off => "off",
            State::On => "on",
        }
    }
}

/// A connection NetworkManager keeps.
#[derive(Clone, Debug, PartialEq)]
pub struct Saved {
    uuid: String,
    name: String,
    kind: Kind,
    on: bool,
    /// Whether it's in NetworkManager's files, and so the user's own: not one a VPN's app, or
    /// vpn-cli, makes as it connects, which lives under /run.
    kept: bool,
}

/// Something that can be turned on and off.
#[derive(Clone, Debug)]
pub enum Target {
    App(&'static Vpn),
    Gate,
    File(Tunnel),
    Saved(Saved),
}

/// Everything there is to turn on, in the order it's picked in when nothing's measured.
pub fn all() -> Result<Vec<Target>> {
    let mut all: Vec<Target> = VPNS.iter().map(Target::App).collect();
    all.extend(files::all()?.into_iter().map(Target::File));
    all.push(Target::Gate);
    all.extend(
        saved()
            .into_iter()
            .filter(|own| own.kept)
            .map(Target::Saved),
    );
    Ok(all)
}

/// Whether a VPN that isn't the user's own goes by `name`.
pub fn is_taken(name: &str) -> bool {
    let same = |taken: &str| taken.eq_ignore_ascii_case(name);
    same(GATE)
        || VPNS
            .iter()
            .any(|vpn| same(vpn.id) || same(vpn.name) || same(vpn.program))
}

/// The one that goes by `name`.
pub fn find(name: &str) -> Result<Target> {
    let found = all()?.into_iter().find(|target| {
        let program = match target {
            Target::App(vpn) => vpn.program,
            _ => "",
        };
        [target.id(), target.name(), program]
            .iter()
            .any(|own| own.eq_ignore_ascii_case(name))
    });
    found.with_context(|| format!("no VPN goes by {name:?}: see `vpn list`"))
}

/// Each one's state. A VPN's program can take seconds to answer, so they're asked side by side.
pub fn states(targets: &[Target]) -> Vec<State> {
    side_by_side(targets, Target::state)
        .into_iter()
        .map(|state| state.unwrap_or(State::Off))
        .collect()
}

/// Those that are on: quicker than their states, as it doesn't ask who's signed in.
pub fn on(targets: Vec<Target>) -> Vec<Target> {
    let on = side_by_side(&targets, Target::is_on);
    targets
        .into_iter()
        .zip(on)
        .filter(|(_, on)| *on == Some(true))
        .map(|(target, _)| target)
        .collect()
}

fn side_by_side<T: Send>(targets: &[Target], ask: fn(&Target) -> T) -> Vec<Option<T>> {
    thread::scope(|scope| {
        let asked: Vec<_> = targets
            .iter()
            .map(|target| scope.spawn(move || ask(target)))
            .collect();
        asked.into_iter().map(|answer| answer.join().ok()).collect()
    })
}

impl Target {
    pub fn id(&self) -> &str {
        match self {
            Target::App(vpn) => vpn.id,
            Target::Gate => GATE,
            Target::File(tunnel) => &tunnel.name,
            Target::Saved(own) => &own.name,
        }
    }

    pub fn name(&self) -> &str {
        match self {
            Target::App(vpn) => vpn.name,
            Target::Gate => "VPN Gate",
            Target::File(tunnel) => &tunnel.name,
            Target::Saved(own) => &own.name,
        }
    }

    pub fn cost(&self) -> &'static str {
        match self {
            Target::App(vpn) if vpn.paid => "paid",
            Target::App(_) | Target::Gate => "free",
            Target::File(_) | Target::Saved(_) => "yours",
        }
    }

    pub fn about(&self) -> String {
        match self {
            Target::App(vpn) => vpn.about.to_owned(),
            Target::Gate => "no account; logs your address and sites for 3+ months".into(),
            Target::File(tunnel) => format!("your {} file", tunnel.kind.name()),
            Target::Saved(own) => format!("{}, in NetworkManager", own.kind.name()),
        }
    }

    pub fn state(&self) -> State {
        let program = match self {
            Target::App(vpn) => vpn.program,
            Target::Gate => "openvpn",
            Target::File(_) | Target::Saved(_) => "nmcli",
        };
        if !sys::installed(program) {
            return State::NotInstalled;
        }
        let signed_out = match self {
            Target::App(vpn) => vpn.signed_out,
            _ => "",
        };
        let (on, out) = thread::scope(|scope| {
            let out = scope.spawn(|| !signed_out.is_empty() && succeeds(signed_out));
            (self.is_on(), out.join().unwrap_or(false))
        });
        match (on, out) {
            (true, _) => State::On,
            (false, true) => State::SignedOut,
            (false, false) => State::Off,
        }
    }

    pub fn is_on(&self) -> bool {
        match self {
            Target::App(vpn) => {
                sys::installed(vpn.program)
                    && says(&sys::said(ANSWER, vpn.status, &[]), vpn.on_line)
            }
            Target::Gate | Target::File(_) => {
                let name = self.connection();
                saved()
                    .iter()
                    .any(|own| own.on && !own.kept && own.name == name)
            }
            Target::Saved(own) => saved().iter().any(|now| now.on && now.uuid == own.uuid),
        }
    }

    /// What NetworkManager calls a tunnel of ours.
    fn connection(&self) -> String {
        format!("{OURS}{}", self.id())
    }

    /// Whether it can be asked for a country by its code.
    pub fn takes_country(&self) -> bool {
        match self {
            Target::App(vpn) => vpn.by_code,
            Target::Gate => true,
            Target::File(_) | Target::Saved(_) => false,
        }
    }

    /// Turns it on, at `place` if there's one, and waits until it is. With `asks`, its program
    /// has the terminal, for what it may ask; without, it gets a minute and no input.
    pub fn turn_on(&self, place: Option<&str>, asks: bool) -> Result<()> {
        match self {
            Target::App(vpn) => {
                let script = match place {
                    Some(_) if vpn.to.is_empty() => bail!("{} picks the place itself", vpn.name),
                    Some(_) => vpn.to,
                    None if vpn.on.is_empty() => bail!(
                        "{} needs a place: see `vpn list {}`, then use --country",
                        vpn.name,
                        vpn.id
                    ),
                    None => vpn.on,
                };
                let worked = drive(script, place, asks)?;
                // Some fail and still say they worked, so what counts is what its status says.
                let time = if worked {
                    SETTLE
                } else {
                    Duration::from_secs(2)
                };
                ensure!(self.becomes(true, time), "{} didn't connect", vpn.name);
                Ok(())
            }
            Target::Gate => {
                let servers = vpngate::servers(place)?;
                let path = sys::folder()?.join("vpngate.ovpn");
                let mut last = None;
                for server in servers.iter().take(vpngate::TRIES) {
                    let tunnel = vpngate::write(std::slice::from_ref(server), &path)?;
                    match connect_file(&tunnel, &self.connection()) {
                        Ok(()) => return Ok(()),
                        Err(why) => last = Some(why),
                    }
                }
                Err(last
                    .context("no server")?
                    .context("no VPN Gate server took us in"))
            }
            Target::File(_) | Target::Saved(_) if place.is_some() => {
                bail!("{} goes where its own settings say", self.name())
            }
            Target::File(tunnel) => connect_file(tunnel, &self.connection()),
            Target::Saved(own) => {
                let up = ["nmcli", "connection", "up", "uuid", &own.uuid];
                sys::run(&up, None).map(drop)
            }
        }
    }

    pub fn turn_off(&self) -> Result<()> {
        match self {
            Target::App(vpn) => {
                drive(vpn.off, None, sys::has_terminal())?;
            }
            Target::Gate | Target::File(_) => forget(&self.connection())?,
            Target::Saved(own) => {
                sys::run(&["nmcli", "connection", "down", "uuid", &own.uuid], None)?;
            }
        }
        ensure!(self.becomes(false, SETTLE), "{} is still on", self.name());
        Ok(())
    }

    /// Whether it gets to be `on`, or off, in `time`.
    fn becomes(&self, on: bool, time: Duration) -> bool {
        let start = Instant::now();
        loop {
            if self.is_on() == on {
                return true;
            }
            if start.elapsed() >= time {
                return false;
            }
            thread::sleep(Duration::from_millis(500));
        }
    }

    pub fn sign_in(&self) -> Result<()> {
        let Target::App(vpn) = self else {
            bail!("{} has nothing to sign in to", self.name())
        };
        ensure!(
            self.state() != State::NotInstalled,
            "install it first: vpn install {}",
            vpn.id
        );
        ensure!(
            !vpn.sign_in.is_empty(),
            "{} has no sign-in here: see {}",
            vpn.name,
            vpn.page
        );
        ensure!(
            sys::has_terminal(),
            "sign in from a terminal: vpn login {}",
            vpn.id
        );
        ensure!(
            drive(vpn.sign_in, None, true)?,
            "{} didn't sign you in",
            vpn.name
        );
        Ok(())
    }
}

/// Runs a VPN's own `script`, and says whether it said it worked.
fn drive(script: &str, place: Option<&str>, asks: bool) -> Result<bool> {
    let mut command = if asks {
        sys::command("sh")
    } else {
        let mut command = sys::command("timeout");
        command.args(["60", "sh"]).stdin(Stdio::null());
        command
    };
    // What the place holds is an argument, never run itself.
    command.args(["-c", script, "sh"]).args(place);
    Ok(command.status().context("can't run sh")?.success())
}

/// Shows and runs a provider's official installer, once the user says yes.
pub fn install(vpn: &Vpn) -> Result<()> {
    if vpn.install.is_empty() {
        println!(
            "{} installs from its own page, where you sign up too:\n{}",
            vpn.name, vpn.page
        );
        return Ok(());
    }
    if vpn.install.contains("apt-get") {
        ensure!(
            sys::installed("apt-get"),
            "this installer is for Debian and Ubuntu. For others: {}",
            vpn.page
        );
    }
    println!("{}'s official installer is:\n\n{}\n", vpn.name, vpn.install);
    ensure!(
        sys::confirm("Run it? It may ask for your password.")?,
        "not installed"
    );
    ensure!(
        drive(vpn.install, None, true)?,
        "{}'s installer failed",
        vpn.name
    );
    println!(
        "{} is installed. Sign up or in: vpn login {}",
        vpn.name, vpn.id
    );
    Ok(())
}

/// Turns on a tunnel's file through NetworkManager, as a connection that's gone once it's off.
/// NetworkManager runs no command a file names, and sets the DNS.
fn connect_file(tunnel: &Tunnel, name: &str) -> Result<()> {
    forget(name)?;
    let said = match tunnel.kind {
        // Its file's name is its interface's.
        Kind::WireGuard => import("wireguard", &tunnel.path)?,
        // It keeps the keys in files named after this one: a name of ours can't be another's.
        Kind::OpenVpn => {
            let folder = sys::folder()?.join("run");
            sys::private_folder(&folder)?;
            let copy = folder.join(format!("{}.ovpn", name.replace(' ', "-")));
            sys::write_private(&copy, &std::fs::read_to_string(&tunnel.path)?)?;
            let said = import("openvpn", &copy);
            std::fs::remove_file(&copy)?;
            said?
        }
    };
    let uuid = uuid(&said).context("NetworkManager didn't say what it made")?;
    let connect = || -> Result<()> {
        let mut set = vec![
            "nmcli",
            "connection",
            "modify",
            "--temporary",
            &uuid,
            "connection.id",
            name,
            "connection.autoconnect",
            "no",
        ];
        let login = tunnel.login().map(std::fs::read_to_string).transpose()?;
        let (user, password) = login
            .as_deref()
            .and_then(|text| text.split_once('\n'))
            .unzip();
        if let Some(user) = user {
            set.extend(["vpn.user-name", user, "+vpn.data", "password-flags=2"]);
        }
        sys::run(&set, None)?;
        // The password goes in through its input, where no other program can read it.
        let secret = password.map(|text| format!("vpn.secrets.password:{}\n", text.trim_end()));
        let mut up = vec!["nmcli", "-w", "20", "connection", "up", "uuid", &uuid];
        if secret.is_some() {
            up.extend(["passwd-file", "/dev/stdin"]);
        }
        sys::run(&up, secret.as_deref()).map(drop)
    };
    connect().inspect_err(|_| {
        // Best effort: the error to tell is why it didn't connect.
        let _ = sys::run(&["nmcli", "connection", "delete", "uuid", &uuid], None);
        remove_keys(name);
    })
}

fn import(kind: &str, file: &Path) -> Result<String> {
    let file = file.to_str().context("its path isn't text")?;
    let import = [
        "nmcli",
        "connection",
        "import",
        "--temporary",
        "type",
        kind,
        "file",
        file,
    ];
    sys::run(&import, None).context("NetworkManager can't use it")
}

/// Clears away the tunnels of ours that went off by themselves.
pub fn sweep() -> Result<()> {
    for own in saved()
        .iter()
        .filter(|own| !own.kept && !own.on && own.name.starts_with(OURS))
    {
        forget(&own.name)?;
    }
    Ok(())
}

/// Turns off and deletes NetworkManager's connections of ours that go by `name`.
fn forget(name: &str) -> Result<()> {
    for own in saved().iter().filter(|own| !own.kept && own.name == name) {
        sys::run(&["nmcli", "connection", "delete", "uuid", &own.uuid], None)?;
    }
    remove_keys(name);
    Ok(())
}

/// Removes the copies NetworkManager makes of a file's keys, and leaves behind.
fn remove_keys(name: &str) {
    let Some(home) = std::env::home_dir() else {
        return;
    };
    let data = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from);
    let data = data.unwrap_or_else(|| home.join(".local/share"));
    for folder in [
        data.join("networkmanagement/certificates/nm-openvpn"),
        home.join(".cert/nm-openvpn"),
    ] {
        for part in [
            "ca",
            "cert",
            "key",
            "extra-certs",
            "tls-auth",
            "tls-crypt",
            "tls-crypt-v2",
        ] {
            // Most aren't there: a file has some of these, and one of the folders.
            let _ =
                std::fs::remove_file(folder.join(format!("{}-{part}.pem", name.replace(' ', "-"))));
        }
    }
}

fn uuid(said: &str) -> Option<String> {
    let is_uuid =
        |word: &&str| word.len() == 36 && word.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-');
    said.split(['(', ')', ' ', '\n'])
        .find(is_uuid)
        .map(str::to_owned)
}

fn succeeds(script: &str) -> bool {
    let status = sys::command("timeout")
        .args([&ANSWER.to_string(), "sh", "-c", script])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status();
    status.is_ok_and(|status| status.success())
}

/// Whether a line of `said` starts with `line`, its spaces aside: "Disconnected" never reads as
/// "Connected", nor "VPN      : CONNECTED" as anything but "VPN : CONNECTED".
fn says(said: &str, line: &str) -> bool {
    (said.lines()).any(|said| {
        said.split_whitespace()
            .collect::<Vec<_>>()
            .join(" ")
            .starts_with(line)
    })
}

/// NetworkManager's WireGuard and OpenVPN connections.
fn saved() -> Vec<Saved> {
    parse(&sys::said(
        10,
        "nmcli -t -f UUID,TYPE,STATE,FILENAME,NAME connection show",
        &[],
    ))
}

fn parse(said: &str) -> Vec<Saved> {
    (said.lines())
        .filter_map(|line| {
            let [uuid, kind, state, file, name] = fields(line).try_into().ok()?;
            let kind = match kind.as_str() {
                "wireguard" => Kind::WireGuard,
                "vpn" => Kind::OpenVpn,
                _ => return None,
            };
            let kept = file.starts_with("/etc/");
            Some(Saved {
                uuid,
                name,
                kind,
                // One that's still connecting counts as active, but nothing goes through it yet.
                on: state == "activated",
                kept,
            })
        })
        .collect()
}

/// A line of `nmcli -t`'s fields, which escapes a `:` or `\` in one with a `\`.
fn fields(line: &str) -> Vec<String> {
    let (mut fields, mut field) = (Vec::new(), String::new());
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => field.extend(chars.next()),
            ':' => fields.push(std::mem::take(&mut field)),
            c => field.push(c),
        }
    }
    fields.push(field);
    fields
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_vpn_reads_as_on_only_from_what_it_says_when_on() {
        // Their own words, from their programs' sources and help.
        let said = [
            (
                "proton",
                "Status: Connected\nServer: CH#12",
                "Status: Disconnected",
            ),
            (
                "windscribe",
                "Login: Logged in\nConnection: Connected to Zurich",
                "Connection: Disconnected",
            ),
            (
                "adguard",
                "Connected to ZURICH in TUN mode, running on tun0",
                "VPN is disconnected",
            ),
            (
                "warp",
                "Status update: Connected\nNetwork: healthy",
                "Status update: Unable",
            ),
            (
                "tailscale",
                "{\n  \"ExitNodeStatus\": {\n    \"ID\": \"n1\",",
                "{\n  \"Self\": {",
            ),
            (
                "mullvad",
                "Connected\n    Relay: ch-zrh-wg-001",
                "Connecting\n    Relay: ch-zrh-wg-001",
            ),
            (
                "ivpn",
                "VPN                    : CONNECTED",
                "VPN                    : DISCONNECTED",
            ),
            (
                "nord",
                "Status: Connected\nHostname: ch1.nordvpn.com",
                "Status: Disconnected",
            ),
            ("express", "Connected", "Disconnected"),
            ("pia", "Connected", "Connecting"),
        ];
        for (vpn, (id, on, off)) in VPNS.iter().zip(said) {
            assert_eq!(vpn.id, id);
            assert!(says(on, vpn.on_line), "{id}: {on}");
            assert!(!says(off, vpn.on_line), "{id}: {off}");
            assert!(!says("Disconnected", vpn.on_line), "{id}");
        }
    }

    #[test]
    fn networkmanagers_connections_are_the_users_or_ours_by_where_they_live() {
        let said = "u1:wireguard:activated:/etc/NetworkManager/system-connections/h.nmconnection:home\n\
            u2:vpn::/etc/NetworkManager/system-connections/o.nmconnection:office\\: main\n\
            u3:802-3-ethernet:activated:/etc/NetworkManager/system-connections/w.nmconnection:Wired\n\
            u4:wireguard:activated:/run/NetworkManager/system-connections/p.nmconnection:vpn-cli ch\n\
            u5:vpn:activating:/run/NetworkManager/system-connections/g.nmconnection:vpn-cli vpngate\n";
        let own = |uuid: &str, name: &str, kind, on, kept| Saved {
            uuid: uuid.into(),
            name: name.into(),
            kind,
            on,
            kept,
        };
        assert_eq!(
            parse(said),
            [
                own("u1", "home", Kind::WireGuard, true, true),
                own("u2", "office: main", Kind::OpenVpn, false, true),
                own("u4", "vpn-cli ch", Kind::WireGuard, true, false),
                own("u5", "vpn-cli vpngate", Kind::OpenVpn, false, false),
            ]
        );
        assert_eq!(
            uuid("Connection 'x' (0a1b2c3d-0000-4000-8000-0123456789ab) successfully added.\n"),
            Some("0a1b2c3d-0000-4000-8000-0123456789ab".into())
        );
    }
}

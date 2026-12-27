//! One command for every VPN: free, paid and your own. It picks the one that works best from here,
//! moves to the next when it fails, and routes per app and per site. What it measures stays on this
//! computer.

mod files;
mod lock;
mod mcp;
mod measure;
mod providers;
mod sites;
mod sys;
mod tui;
mod tunnel;
mod vpngate;

use std::path::PathBuf;
use std::process::ExitCode;

use anyhow::{Result, bail, ensure};
use clap::{CommandFactory as _, Parser, Subcommand, ValueEnum};
use serde_json::json;

use crate::measure::Goal;
use crate::providers::{State, Target};

#[derive(Parser)]
#[command(version, about = "One command for every VPN: free, paid and your own")]
struct Cli {
    #[command(subcommand)]
    command: Option<Cmd>,
}

#[derive(Clone, Copy, PartialEq, ValueEnum)]
enum Switch {
    On,
    Off,
}

#[derive(Subcommand)]
enum Cmd {
    /// Show every VPN, its state and its score, or the places one goes to
    List {
        name: Option<String>,
        #[arg(long)]
        json: bool,
    },
    /// Show a VPN's official installer, and run it once you say yes
    Install { name: String },
    /// Sign in to a VPN, in its own program
    Login { name: String },
    /// Add a WireGuard .conf or OpenVPN .ovpn file of yours
    Add {
        file: PathBuf,
        /// What to call it, instead of the file's name
        #[arg(long)]
        name: Option<String>,
    },
    /// Remove a file you added
    Remove { name: String },
    /// Turn on the best VPN, or the one you name, for the whole computer
    #[command(visible_alias = "c")]
    Connect {
        name: Option<String>,
        /// A country's two-letter code or, with a name, a place as that VPN calls it
        #[arg(long)]
        country: Option<String>,
        /// What makes a VPN the best
        #[arg(long, value_enum, default_value_t)]
        goal: Goal,
    },
    /// Turn off the VPN that's on, or the one you name
    #[command(visible_alias = "d")]
    Disconnect { name: Option<String> },
    /// Show which VPN is on and where the internet sees you
    #[command(visible_alias = "s")]
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Keep a VPN on: the best, then the next best when it fails
    Auto {
        #[arg(long)]
        country: Option<String>,
        #[arg(long, value_enum, default_value_t)]
        goal: Goal,
        /// Go on after this terminal closes, until --stop
        #[arg(long, conflicts_with = "stop")]
        background: bool,
        #[arg(long)]
        stop: bool,
    },
    /// Turn on each VPN in turn and time it. Downloads 10 MB through each
    Bench {
        /// Only these
        names: Vec<String>,
        /// Don't ask first
        #[arg(long)]
        yes: bool,
    },
    /// Show what's been measured. It never leaves this computer
    Stats {
        /// Delete it all
        #[arg(long)]
        forget: bool,
        #[arg(long)]
        json: bool,
    },
    /// The kill switch: no internet but through a VPN
    Lock { state: Switch },
    /// Check whether anything gets out around the VPN. Fails if so
    Check {
        #[arg(long)]
        json: bool,
    },
    /// Run one app through a tunnel, or through several, one inside the other
    #[command(
        after_help = "Examples:\n  vpn run --via vpngate:JP curl https://example.com\n  vpn run --via home,vpngate bash"
    )]
    Run {
        /// The tunnels, the first nearest to you: files you added, vpngate or vpngate:JP
        #[arg(long, value_delimiter = ',', required = true)]
        via: Vec<String>,
        /// Don't look up where the app is seen from
        #[arg(short, long)]
        quiet: bool,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true, required = true)]
        command: Vec<String>,
    },
    /// Send some sites through a tunnel, and leave the rest as it is
    Site {
        #[command(subcommand)]
        command: SiteCmd,
    },
    /// Let an AI agent use vpn, over MCP. The agent's program starts this itself
    Mcp,
    #[command(hide = true)]
    RootLock { state: Switch },
    #[command(hide = true)]
    RootSites {
        state: Switch,
        spec: Option<PathBuf>,
    },
    #[command(hide = true)]
    RootRun {
        #[arg(long)]
        uid: u32,
        #[arg(long)]
        gid: u32,
        #[arg(long)]
        env: PathBuf,
        #[arg(long)]
        hop: Vec<PathBuf>,
        #[arg(long)]
        quiet: bool,
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// What OpenVPN runs once it's connected. It adds words of its own after these.
    #[command(hide = true)]
    RootHook {
        place: String,
        from: String,
        #[arg(trailing_var_arg = true, allow_hyphen_values = true)]
        rest: Vec<String>,
    },
    #[command(hide = true)]
    Enter {
        #[arg(long)]
        env: PathBuf,
        #[arg(long)]
        quiet: bool,
        #[arg(last = true)]
        command: Vec<String>,
    },
}

#[derive(Subcommand)]
enum SiteCmd {
    /// Add a rule for a domain and those under it, or for addresses such as 203.0.113.0/24
    Add {
        site: String,
        #[arg(long)]
        via: String,
    },
    /// Show the rules
    List {
        #[arg(long)]
        json: bool,
    },
    /// Remove a rule
    Rm { site: String },
    /// Put the rules in place, or put them in again after a change
    On,
    /// Take them away
    Off,
}

fn main() -> ExitCode {
    match run(Cli::parse()) {
        Ok(code) => code,
        Err(why) => {
            eprintln!("vpn: {why:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(cli: Cli) -> Result<ExitCode> {
    let Some(command) = cli.command else {
        if sys::has_terminal() {
            tui::run()?;
        } else {
            Cli::command().print_help()?;
        }
        return Ok(ExitCode::SUCCESS);
    };
    match command {
        Cmd::List {
            name: Some(name), ..
        } => places(&providers::find(&name)?)?,
        Cmd::List { name: None, json } => list(json)?,
        Cmd::Install { name } => match providers::find(&name)? {
            Target::App(vpn) => providers::install(vpn)?,
            Target::Gate => bail!("VPN Gate only needs openvpn: install your system's package"),
            other => bail!("{} is yours already", other.name()),
        },
        Cmd::Login { name } => providers::find(&name)?.sign_in()?,
        Cmd::Add { file, name } => {
            let (tunnel, dropped) = files::add(&file, name.as_deref())?;
            if !dropped.is_empty() {
                println!("Left out, as vpn doesn't use them or they run programs:");
                dropped.iter().for_each(|line| println!("  {line}"));
            }
            println!(
                "Added {0}. Whole computer: vpn connect {0}. One app: vpn run --via {0} APP",
                tunnel.name
            );
        }
        Cmd::Remove { name } => match providers::find(&name)? {
            Target::File(tunnel) => {
                let target = Target::File(tunnel.clone());
                if target.is_on() {
                    target.turn_off()?;
                }
                files::remove(&tunnel)?;
                println!("Removed {}", tunnel.name);
            }
            other => bail!("{} isn't a file you added", other.name()),
        },
        Cmd::Connect {
            name,
            country,
            goal,
        } => connect(name, country, goal)?,
        Cmd::Disconnect { name } => {
            if stop_auto() {
                println!("Stopped `vpn auto`");
            }
            match name {
                Some(name) => {
                    let target = providers::find(&name)?;
                    target.turn_off()?;
                    println!("{} is off", target.name());
                }
                None => {
                    if measure::turn_off_others(None)?.is_empty() {
                        println!("No VPN is on");
                    }
                }
            }
        }
        Cmd::Status { json } => status(json)?,
        Cmd::Auto { stop: true, .. } => {
            ensure!(stop_auto(), "`vpn auto` isn't running in the background");
            println!("Stopped. The VPN stays on: `vpn disconnect` turns it off");
        }
        Cmd::Auto {
            country,
            goal,
            background,
            ..
        } => {
            let country = country.as_deref().map(measure::place);
            ensure!(
                country.as_ref().is_none_or(|code| code.len() == 2),
                "use a country's two-letter code"
            );
            if background {
                in_background(country.as_deref(), goal)?;
            } else {
                measure::auto(country.as_deref(), goal)?;
            }
        }
        Cmd::Bench { names, yes } => {
            println!(
                "This turns each VPN on in turn, so your address changes and open connections \
                 drop, and downloads 10 MB through each, which counts towards free limits."
            );
            ensure!(
                yes || sys::confirm("Go on?")?,
                "nothing measured: --yes goes on without asking"
            );
            measure::bench(&names)?;
            stats(false)?;
        }
        Cmd::Stats { forget: true, .. } => {
            measure::forget()?;
            println!("Forgotten");
        }
        Cmd::Stats { json, .. } => stats(json)?,
        Cmd::Lock { state } => lock::set(state == Switch::On)?,
        Cmd::Check { json } => return check(json),
        Cmd::Run {
            via,
            quiet,
            command,
        } => {
            let code = tunnel::run_app(&via, &command, quiet)?;
            return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
        }
        Cmd::Site { command } => site(command)?,
        Cmd::Mcp => mcp::serve()?,
        Cmd::RootLock { state } => lock::set_as_root(state == Switch::On)?,
        Cmd::RootSites {
            state: Switch::On,
            spec: Some(spec),
        } => sites::on_as_root(&spec)?,
        Cmd::RootSites { .. } => sites::off_as_root()?,
        Cmd::RootRun {
            uid,
            gid,
            env,
            hop,
            quiet,
            command,
        } => {
            let code = tunnel::run_as_root(&tunnel::AsRoot {
                uid,
                gid,
                env,
                hops: hop,
                quiet,
                command,
            })?;
            return Ok(ExitCode::from(u8::try_from(code).unwrap_or(1)));
        }
        Cmd::RootHook { place, from, .. } => tunnel::hook(&place, &from)?,
        Cmd::Enter {
            env,
            quiet,
            command,
        } => tunnel::enter(&env, quiet, &command)?,
    }
    Ok(ExitCode::SUCCESS)
}

fn connect(name: Option<String>, country: Option<String>, goal: Goal) -> Result<()> {
    let (mut name, mut place) = (name, country.as_deref().map(measure::place));
    // `vpn connect US` went to the US before 3.0, and still does.
    if place.is_none()
        && let Some(code) = name.take_if(|name| name.len() == 2 && providers::find(name).is_err())
    {
        place = Some(measure::place(&code));
    }
    let Some(name) = name else {
        ensure!(
            place.as_ref().is_none_or(|place| place.len() == 2),
            "use a country's two-letter code, or name the VPN too"
        );
        return measure::connect_best(place.as_deref(), goal, None).map(drop);
    };
    let target = providers::find(&name)?;
    match target.state() {
        State::NotInstalled => bail!(
            "{} isn't installed: vpn install {}",
            target.name(),
            target.id()
        ),
        State::SignedOut => {
            println!("{} needs you signed in first", target.name());
            target.sign_in()?;
        }
        State::Off | State::On => {}
    }
    let seen = measure::connect(&target, place.as_deref(), sys::has_terminal(), false)?;
    println!(
        "{} is on: the internet sees you at {}",
        target.name(),
        seen.says()
    );
    for way in lock::ways().iter().filter(|way| !way.safe) {
        println!(
            "Careful: {} {}. `vpn lock on` stops that.",
            way.what, way.says
        );
    }
    Ok(())
}

fn places(target: &Target) -> Result<()> {
    match target {
        Target::App(vpn) if vpn.places.is_empty() => bail!("{} picks the place itself", vpn.name),
        Target::App(vpn) => print!("{}", sys::said(30, vpn.places, &[])),
        Target::Gate => {
            let mut countries: Vec<String> = vpngate::servers(None)?
                .into_iter()
                .map(|server| server.country)
                .collect();
            countries.sort();
            countries.dedup();
            println!("{}", countries.join("\n"));
        }
        other => bail!("{} goes where its own settings say", other.name()),
    }
    Ok(())
}

fn list(json: bool) -> Result<()> {
    let targets = providers::all()?;
    let states = providers::states(&targets);
    let measured = measure::all()?;
    let mut rows = Vec::new();
    for (target, state) in targets.iter().zip(states) {
        let sum = measure::summary(&measured, target.id(), None);
        if json {
            rows.push(json!({
                "id": target.id(), "name": target.name(), "state": state, "cost": target.cost(),
                "about": target.about(), "measured": sum,
            }));
            continue;
        }
        let score = if sum.tries > 0 {
            format!("{:.0}", sum.score * 100.0)
        } else {
            "-".into()
        };
        println!(
            "{:<15} {:<13} {:<5} {:>5}  {}",
            target.id(),
            state.says(),
            target.cost(),
            score,
            target.about()
        );
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&rows)?);
    }
    Ok(())
}

fn status(json: bool) -> Result<()> {
    let targets = providers::all()?;
    let (on, seen) = std::thread::scope(|scope| {
        let seen = scope.spawn(|| measure::look(""));
        (providers::on(targets), seen.join().unwrap_or(None))
    });
    let on: Vec<&str> = on.iter().map(Target::name).collect();
    if json {
        let status = json!({
            "on": on, "seen": seen, "kill_switch": lock::is_on(), "sites": sites::is_on(),
            "auto": is_auto(),
        });
        println!("{}", serde_json::to_string_pretty(&status)?);
        return Ok(());
    }
    println!(
        "VPN          {}",
        if on.is_empty() {
            "off".into()
        } else {
            on.join(" and ")
        }
    );
    println!(
        "Seen at      {}",
        seen.map_or_else(|| "no internet".into(), |seen| seen.says())
    );
    let switch = |on| if on { "on" } else { "off" };
    println!("Kill switch  {}", switch(lock::is_on()));
    println!("Site rules   {}", switch(sites::is_on()));
    if is_auto() {
        println!("Auto         running in the background");
    }
    Ok(())
}

fn stats(json: bool) -> Result<()> {
    let measured = measure::all()?;
    let sums = providers::all()?.into_iter().filter_map(|target| {
        let sum = measure::summary(&measured, target.id(), None);
        (sum.tries > 0).then(|| (target.id().to_owned(), sum))
    });
    let mut sums: Vec<_> = sums.collect();
    sums.sort_by(|a, b| b.1.score.total_cmp(&a.1.score));
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "vpns": sums, "tries": measured }))?
        );
        return Ok(());
    }
    if sums.is_empty() {
        println!("Nothing measured yet: `vpn bench`, or just use it");
        return Ok(());
    }
    println!(
        "{:<15} {:>5} {:>8} {:>9} {:>8} {:>7}",
        "VPN", "score", "worked", "connects", "latency", "Mbps"
    );
    let ms = |ms: Option<u64>| ms.map_or_else(|| "-".into(), |ms| format!("{ms} ms"));
    for (id, sum) in sums {
        println!(
            "{id:<15} {:>5.0} {:>8} {:>9} {:>8} {:>7}",
            sum.score * 100.0,
            format!("{}/{}", sum.worked, sum.tries),
            ms(sum.connect_ms),
            ms(sum.latency_ms),
            sum.mbps
                .map_or_else(|| "-".into(), |mbps| format!("{mbps:.0}")),
        );
    }
    println!("The last 30 days, kept only on this computer. `vpn stats --forget` deletes it.");
    Ok(())
}

fn check(json: bool) -> Result<ExitCode> {
    let ways = lock::ways();
    let safe = ways.iter().all(|way| way.safe);
    if json {
        println!(
            "{}",
            serde_json::to_string_pretty(&json!({ "safe": safe, "ways": ways }))?
        );
    } else {
        for way in &ways {
            println!(
                "{} {} {}",
                if way.safe { "✓" } else { "✗" },
                way.what,
                way.says
            );
        }
    }
    Ok(if safe {
        ExitCode::SUCCESS
    } else {
        ExitCode::FAILURE
    })
}

fn site(command: SiteCmd) -> Result<()> {
    match command {
        SiteCmd::Add { site, via } => {
            let site = sites::add(&site, &via)?;
            println!(
                "{} goes through {}, once you run `vpn site on`",
                site.site, site.via
            );
        }
        SiteCmd::List { json: true } => {
            println!(
                "{}",
                serde_json::to_string_pretty(
                    &json!({ "on": sites::is_on(), "sites": sites::all()? })
                )?
            );
        }
        SiteCmd::List { json: false } => {
            println!(
                "Site rules are {}",
                if sites::is_on() { "on" } else { "off" }
            );
            sites::all()?
                .iter()
                .for_each(|site| println!("{:<32} {}", site.site, site.via));
        }
        SiteCmd::Rm { site } => {
            sites::remove(&site)?;
            println!(
                "Removed{}",
                if sites::is_on() {
                    ": `vpn site on` applies it"
                } else {
                    ""
                }
            );
        }
        SiteCmd::On => sites::turn_on()?,
        SiteCmd::Off => sites::turn_off()?,
    }
    Ok(())
}

const AUTO: &str = "vpn-cli-auto.service";

fn is_auto() -> bool {
    sys::run(&["systemctl", "--user", "--quiet", "is-active", AUTO], None).is_ok()
}

fn stop_auto() -> bool {
    is_auto() && sys::run(&["systemctl", "--user", "stop", AUTO], None).is_ok()
}

fn in_background(country: Option<&str>, goal: Goal) -> Result<()> {
    stop_auto();
    let own = std::env::current_exe()?;
    let own = own.to_string_lossy();
    let (unit, path) = (
        format!("--unit={AUTO}"),
        format!("--setenv=PATH={}", sys::path()),
    );
    let goal = goal
        .to_possible_value()
        .map(|goal| goal.get_name().to_owned())
        .unwrap_or_default();
    let mut run = vec![
        "systemd-run",
        "--user",
        "--quiet",
        "--collect",
        &unit,
        &path,
        "--",
        &own,
        "auto",
        "--goal",
        &goal,
    ];
    if let Some(country) = country {
        run.extend(["--country", country]);
    }
    sys::run(&run, None)?;
    println!(
        "Keeping a VPN on in the background. See it with `journalctl --user -fu {AUTO}`, end it with `vpn auto --stop`"
    );
    Ok(())
}

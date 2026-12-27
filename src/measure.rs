//! How well each VPN has worked from here, and which one that makes best. It's all kept on this
//! computer: when, which VPN, which country, how fast. Never an address, a site or an app.

use std::fs;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt;
use std::path::PathBuf;
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use anyhow::{Context, Result, bail, ensure};
use serde::{Deserialize, Serialize};

use crate::providers::{self, State, Target};
use crate::{lock, sys};

/// Says where a request comes from, as the internet sees it.
const TRACE: &str = "https://www.cloudflare.com/cdn-cgi/trace";
const DOWNLOAD: &str = "https://speed.cloudflare.com/__down?bytes=10000000";
const KEPT: u64 = 30 * 24 * 3600;
/// Between checks of the VPN that's on, and how many in a row it may fail.
const EVERY: Duration = Duration::from_secs(30);
const FAILS: u32 = 2;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, clap::ValueEnum)]
pub enum Goal {
    /// The quickest and most reliable
    #[default]
    Speed,
    /// Only VPNs whose program is open source, and never VPN Gate's volunteers
    Privacy,
}

/// One try at a VPN.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Measurement {
    /// In seconds since 1970.
    at: u64,
    vpn: String,
    /// Where it went, or was asked to go when it failed.
    country: Option<String>,
    ok: bool,
    connect_ms: Option<u64>,
    latency_ms: Option<u64>,
    mbps: Option<f64>,
}

fn file() -> Result<PathBuf> {
    Ok(sys::folder()?.join("measurements.jsonl"))
}

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |time| time.as_secs())
}

/// The last 30 days' measurements, the oldest first.
pub fn all() -> Result<Vec<Measurement>> {
    let text = match fs::read_to_string(file()?) {
        Err(why) if why.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        text => text?,
    };
    let since = now().saturating_sub(KEPT);
    let all = text
        .lines()
        .filter_map(|line| serde_json::from_str::<Measurement>(line).ok());
    Ok(all.filter(|one| one.at >= since).collect())
}

/// Adds one, and forgets those older than 30 days once a day's worth of them has built up.
fn keep(one: &Measurement) -> Result<()> {
    let file = file()?;
    let kept = all()?;
    let lines = fs::read_to_string(&file)
        .unwrap_or_default()
        .lines()
        .count();
    if lines > kept.len() {
        let text: Result<Vec<String>, _> = kept.iter().map(serde_json::to_string).collect();
        sys::write_private(&file, &(text?.join("\n") + "\n"))?;
    }
    let mut file = fs::OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .open(file)?;
    writeln!(file, "{}", serde_json::to_string(one)?)?;
    Ok(())
}

pub fn forget() -> Result<()> {
    match fs::remove_file(file()?) {
        Err(why) if why.kind() != std::io::ErrorKind::NotFound => Err(why.into()),
        _ => Ok(()),
    }
}

/// What the measurements of one VPN come to.
#[derive(Debug, Default, PartialEq, Serialize)]
pub struct Summary {
    /// From 0 to 1: how often it works, times how quick it is. One never tried gets a middle
    /// score, above one that failed.
    pub score: f64,
    pub tries: usize,
    pub worked: usize,
    pub connect_ms: Option<u64>,
    pub latency_ms: Option<u64>,
    pub mbps: Option<f64>,
}

/// Sums up what `vpn` did, going to `country` or anywhere.
// ponytail: a fixed formula over 30 days. Weigh recent tries more if a VPN that changed lags.
pub fn summary(all: &[Measurement], vpn: &str, country: Option<&str>) -> Summary {
    let counts = |one: &&Measurement| {
        one.vpn == vpn
            && match country {
                Some(_) => one.country.as_deref() == country,
                // A country it couldn't go to says nothing of the rest.
                None => one.ok || one.country.is_none(),
            }
    };
    let own: Vec<&Measurement> = all.iter().filter(counts).collect();
    let worked = own.iter().filter(|one| one.ok).count();
    let connect_ms = middle(own.iter().filter_map(|one| one.connect_ms).collect());
    let latency_ms = middle(own.iter().filter_map(|one| one.latency_ms).collect());
    let mbps = {
        let mut speeds: Vec<f64> = own.iter().filter_map(|one| one.mbps).collect();
        speeds.sort_by(f64::total_cmp);
        speeds.get(speeds.len() / 2).copied()
    };
    let works = (worked as f64 + 1.0) / (own.len() as f64 + 2.0);
    // One that has only failed ranks below any that has worked, however slow.
    let unknown = if worked == 0 && !own.is_empty() {
        0.01
    } else {
        0.5
    };
    let near = latency_ms.map_or(unknown, |ms| 100.0 / (100.0 + ms as f64));
    let fast = mbps.map_or(unknown, |mbps| mbps / (mbps + 50.0));
    let score = works * (near + fast) / 2.0;
    Summary {
        score,
        tries: own.len(),
        worked,
        connect_ms,
        latency_ms,
        mbps,
    }
}

fn middle(mut values: Vec<u64>) -> Option<u64> {
    values.sort_unstable();
    values.get(values.len() / 2).copied()
}

/// Whether `target` may be picked for the user.
fn may_pick(target: &Target, state: State, country: Option<&str>, goal: Goal) -> bool {
    let ready = matches!(state, State::Off | State::On);
    let goes = country.is_none() || target.takes_country();
    let fits = match (target, goal) {
        // It goes out through a machine of the user's, which they have to name.
        (Target::App(vpn), _) if vpn.on.is_empty() => false,
        (Target::App(vpn), Goal::Privacy) => vpn.open_source,
        (Target::Gate, Goal::Privacy) => false,
        // NetworkManager's may be a way into work, not a way out.
        (Target::Saved(_), _) => false,
        (Target::App(_) | Target::Gate | Target::File(_), _) => true,
    };
    ready && goes && fits
}

/// Those of `targets` that may be picked, the best first.
fn ranked(
    targets: Vec<Target>,
    states: Vec<State>,
    country: Option<&str>,
    goal: Goal,
) -> Result<Vec<Target>> {
    let measured = all()?;
    let mut fit: Vec<(f64, Target)> = (targets.into_iter().zip(states))
        .filter(|(target, state)| may_pick(target, *state, country, goal))
        .map(|(target, _)| (summary(&measured, target.id(), country).score, target))
        .collect();
    // Stable: those that score the same keep the table's order, VPN Gate last.
    fit.sort_by(|a, b| b.0.total_cmp(&a.0));
    Ok(fit.into_iter().map(|(_, target)| target).collect())
}

/// Where the internet sees this computer.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Seen {
    pub ip: String,
    pub country: String,
    /// How long a round trip to Cloudflare takes.
    pub latency_ms: Option<u64>,
    /// Whether Cloudflare says it came through its own WARP.
    #[serde(skip)]
    warp: bool,
}

impl Seen {
    pub fn says(&self) -> String {
        format!("{}, {} {}", self.ip, self.country, flag(&self.country))
    }
}

/// Asks Cloudflare where this comes from, over IPv4 (`-4`), IPv6 (`-6`) or either.
pub fn look(family: &str) -> Option<Seen> {
    let script = format!(
        "curl -sS {family} --proto =https -m 8 -w 'dns=%{{time_namelookup}}\\ntcp=%{{time_connect}}\\n' {TRACE}"
    );
    seen(&sys::said(10, &script, &[]))
}

fn seen(said: &str) -> Option<Seen> {
    let value = |key: &str| said.lines().find_map(|line| line.strip_prefix(key));
    let time = |key| value(key)?.trim().parse::<f64>().ok();
    let ip: std::net::IpAddr = value("ip=")?.trim().parse().ok()?;
    let country = value("loc=")?.trim();
    let is_code = country.len() == 2 && country.bytes().all(|b| b.is_ascii_alphanumeric());
    is_code.then(|| Seen {
        ip: ip.to_string(),
        country: country.to_owned(),
        latency_ms: (time("tcp=").zip(time("dns=")))
            .map(|(tcp, dns)| ((tcp - dns) * 1000.0).clamp(0.0, 60_000.0).round() as u64),
        warp: value("warp=").is_some_and(|warp| warp.trim() != "off"),
    })
}

/// A country's flag, from its code.
fn flag(code: &str) -> String {
    let letter = |c: char| char::from_u32(0x1F1E6 + u32::from(c) - u32::from('A'));
    match code.chars().all(|c| c.is_ascii_uppercase()) && code != "XX" {
        true => code.chars().filter_map(letter).collect(),
        false => String::new(),
    }
}

/// A country as the user types it: a two-letter code, and UK for GB. Anything else is a place for
/// the VPN's own program to understand.
pub fn place(text: &str) -> String {
    let text = text.trim();
    match text.len() == 2 && text.bytes().all(|b| b.is_ascii_alphabetic()) {
        true if text.eq_ignore_ascii_case("uk") => "GB".into(),
        true => text.to_ascii_uppercase(),
        false => text.to_owned(),
    }
}

fn is_code(place: &str) -> bool {
    place.len() == 2
}

/// Turns off what's on but `but`, and gives what stays on: that one, and NetworkManager's own,
/// which are only named, as a way into work can stay on beside a VPN.
pub fn turn_off_others(but: Option<&Target>) -> Result<Vec<Target>> {
    let mut stay = Vec::new();
    for target in providers::on(providers::all()?) {
        if but.is_some_and(|but| but.id() == target.id()) {
            stay.push(target);
        } else if matches!(target, Target::Saved(_)) {
            println!(
                "{0} stays on: `vpn disconnect {0}` turns it off",
                target.name()
            );
            stay.push(target);
        } else {
            println!("Turning off {}", target.name());
            target.turn_off()?;
        }
    }
    providers::sweep()?;
    Ok(stay)
}

/// Turns `target` on in place of what's on, checks that the internet's reached through it, and
/// keeps how it went.
pub fn connect(target: &Target, place: Option<&str>, asks: bool, speed: bool) -> Result<Seen> {
    let was_on = turn_off_others(Some(target))?
        .iter()
        .any(|on| on.id() == target.id());
    attempt(target, place, asks, speed, was_on)
}

/// As [`connect`], with nothing else on.
fn attempt(
    target: &Target,
    place: Option<&str>,
    asks: bool,
    speed: bool,
    was_on: bool,
) -> Result<Seen> {
    // Already on, its address needn't change.
    let before = if was_on { None } else { look("") };
    println!("Connecting to {}…", target.name());
    let start = Instant::now();
    let connected = target.turn_on(place, asks);
    let connect_ms = u64::try_from(start.elapsed().as_millis()).ok();
    let went = connected.and_then(|()| arrived(target, place, before.as_ref()));
    let mut one = Measurement {
        at: now(),
        vpn: target.id().to_owned(),
        country: place.filter(|place| is_code(place)).map(str::to_owned),
        ok: went.is_ok(),
        connect_ms: None,
        latency_ms: None,
        mbps: None,
    };
    match went {
        Ok(seen) => {
            one.country = Some(seen.country.clone());
            (one.connect_ms, one.latency_ms) = (connect_ms, seen.latency_ms);
            if speed {
                one.mbps = download();
            }
            keep(&one)?;
            Ok(seen)
        }
        Err(why) => {
            // Half on, it could hold the internet back from whatever's next.
            if target.is_on() {
                target.turn_off().context(why.to_string())?;
            }
            providers::sweep()?;
            // With no internet at all, it isn't the VPN's fault.
            if look("").is_some() {
                keep(&one)?;
            }
            Err(why)
        }
    }
}

/// Where the internet sees this computer now that `target` is on: somewhere else than before, and
/// in the country asked for.
fn arrived(target: &Target, place: Option<&str>, before: Option<&Seen>) -> Result<Seen> {
    let moved = |seen: &Seen| seen.warp || before.is_none_or(|before| before.ip != seen.ip);
    let mut seen = None;
    for _ in 0..5 {
        seen = look("");
        if seen.as_ref().is_some_and(moved) {
            break;
        }
        thread::sleep(Duration::from_secs(1));
    }
    let seen = seen.with_context(|| format!("no internet through {}", target.name()))?;
    ensure!(
        moved(&seen),
        "{} is on, but the internet still sees you at {}",
        target.name(),
        seen.says()
    );
    if let Some(place) = place.filter(|place| is_code(place) && *place != seen.country) {
        bail!(
            "{} went to {} instead of {place}",
            target.name(),
            seen.country
        );
    }
    Ok(seen)
}

fn download() -> Option<f64> {
    let script =
        format!("curl -sS --proto =https -m 25 -o /dev/null -w '%{{speed_download}}' '{DOWNLOAD}'");
    let bytes: f64 = sys::said(30, &script, &[])
        .lines()
        .last()?
        .trim()
        .parse()
        .ok()?;
    (bytes > 0.0).then(|| (bytes * 8.0 / 1e6 * 10.0).round() / 10.0)
}

/// Turns on the best one that works, and says which it was.
pub fn connect_best(country: Option<&str>, goal: Goal, skip: Option<&str>) -> Result<Target> {
    let targets = providers::all()?;
    let states = providers::states(&targets);
    let was_on: Vec<String> = (targets.iter().zip(&states))
        .filter(|(_, state)| **state == State::On)
        .map(|(target, _)| target.id().to_owned())
        .collect();
    let mut ranked = ranked(targets, states, country, goal)?;
    // The one that just failed is the last resort.
    ranked.sort_by_key(|target| skip == Some(target.id()));
    ensure!(
        !ranked.is_empty(),
        "no VPN is ready{}: see `vpn list`, then `vpn install` or `vpn login`",
        country
            .map(|country| format!(" that goes to {country}"))
            .unwrap_or_default()
    );
    for (at, target) in ranked.into_iter().enumerate() {
        // Those tried before it are off again.
        let was_on = at == 0 && was_on.iter().any(|on| on == target.id());
        if at == 0 {
            turn_off_others(Some(&target))?;
        }
        match attempt(&target, country, false, false, was_on) {
            Ok(seen) => {
                println!(
                    "{} is on: the internet sees you at {}",
                    target.name(),
                    seen.says()
                );
                return Ok(target);
            }
            Err(why) => println!("{why:#}"),
        }
    }
    bail!("none of your VPNs connected")
}

/// Keeps a VPN on: the best, then the next best each time it fails.
pub fn auto(country: Option<&str>, goal: Goal) -> Result<()> {
    println!("Ctrl+C stops watching, and leaves the VPN on.");
    if !lock::is_on() {
        println!("Between two VPNs you'd be seen as you are: `vpn lock on` prevents that.");
    }
    let mut failed: Option<String> = None;
    loop {
        let on = match connect_best(country, goal, failed.as_deref()) {
            Ok(on) => on,
            Err(why) => {
                println!("{why:#}. Trying again in {} s.", EVERY.as_secs());
                thread::sleep(EVERY);
                continue;
            }
        };
        let mut fails = 0;
        while fails < FAILS {
            thread::sleep(EVERY);
            let works = on.is_on() && look("").is_some();
            fails = if works { 0 } else { fails + 1 };
        }
        println!("{} stopped working", on.name());
        failed = Some(on.id().to_owned());
    }
}

/// Turns on each VPN in turn, or those named, and times it.
pub fn bench(names: &[String]) -> Result<()> {
    let targets = providers::all()?;
    let states = providers::states(&targets);
    let was_on = targets
        .iter()
        .zip(&states)
        .find(|(_, state)| **state == State::On);
    let was_on = was_on.map(|(target, _)| target.clone());
    let named: Vec<Target> = names
        .iter()
        .map(|name| providers::find(name))
        .collect::<Result<_>>()?;
    let chosen: Vec<&Target> = if named.is_empty() {
        let fit = targets.iter().zip(&states);
        fit.filter(|(target, state)| may_pick(target, **state, None, Goal::Speed))
            .map(|(target, _)| target)
            .collect()
    } else {
        named.iter().collect()
    };
    ensure!(
        !chosen.is_empty(),
        "no VPN is ready to measure: see `vpn list`"
    );
    for target in &chosen {
        match connect(target, None, false, true) {
            Ok(seen) => println!("{}: {}", target.name(), seen.says()),
            Err(why) => println!("{}: {why:#}", target.name()),
        }
    }
    turn_off_others(was_on.as_ref())?;
    if let Some(target) = was_on.filter(|target| !target.is_on()) {
        println!("Turning {} back on", target.name());
        target.turn_on(None, false)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn one(vpn: &str, country: Option<&str>, latency_ms: Option<u64>) -> Measurement {
        Measurement {
            at: now(),
            vpn: vpn.into(),
            country: country.map(str::to_owned),
            ok: latency_ms.is_some(),
            connect_ms: latency_ms,
            latency_ms,
            mbps: None,
        }
    }

    #[test]
    fn a_quick_vpn_beats_a_slow_one_then_an_untried_one_then_one_that_fails() {
        let all = [
            one("quick", Some("CH"), Some(20)),
            one("quick", Some("CH"), Some(30)),
            one("slow", Some("JP"), Some(180)),
            one("slow", Some("JP"), Some(200)),
            one("broken", None, None),
            Measurement {
                mbps: Some(1.0),
                ..one("crawling", Some("JP"), Some(900))
            },
        ];
        let score = |vpn| summary(&all, vpn, None).score;
        assert!(score("quick") > score("slow"));
        assert!(score("slow") > score("untried"));
        assert!(score("untried") > score("crawling"));
        assert!(score("crawling") > score("broken"));
    }

    #[test]
    fn a_country_it_cannot_reach_counts_only_there() {
        let all = [
            one("proton", Some("NL"), Some(20)),
            one("proton", Some("JP"), None),
        ];
        assert_eq!(summary(&all, "proton", None).tries, 1);
        assert_eq!(summary(&all, "proton", Some("JP")).worked, 0);
        assert_eq!(summary(&all, "proton", Some("NL")).worked, 1);
    }

    #[test]
    fn privacy_leaves_out_closed_programs_and_volunteers() {
        let picks = |goal, country| -> Vec<&str> {
            let gate = Target::Gate;
            let mut all: Vec<Target> = providers::VPNS.iter().map(Target::App).collect();
            all.push(gate);
            let fit = |target: &&Target| may_pick(target, State::Off, country, goal);
            let ids: Vec<String> = all
                .iter()
                .filter(fit)
                .map(|target| target.id().to_owned())
                .collect();
            providers::VPNS
                .iter()
                .map(|vpn| vpn.id)
                .chain([providers::GATE])
                .filter(|id| ids.iter().any(|own| own == id))
                .collect()
        };
        assert_eq!(
            picks(Goal::Privacy, None),
            ["proton", "windscribe", "mullvad", "ivpn", "nord", "pia"]
        );
        assert!(picks(Goal::Speed, None).contains(&"vpngate"));
        assert!(!picks(Goal::Speed, None).contains(&"tailscale"));
        assert!(!picks(Goal::Speed, Some("CH")).contains(&"warp"));
        assert!(!may_pick(
            &Target::Gate,
            State::NotInstalled,
            None,
            Goal::Speed
        ));
    }

    #[test]
    fn where_it_is_seen_comes_from_cloudflares_trace() {
        let said = "fl=1\nip=203.0.113.7\nts=1\nloc=CH\ndns=0.010\ntcp=0.052\n";
        let seen = seen(said).unwrap();
        assert_eq!(
            (seen.ip.as_str(), seen.latency_ms),
            ("203.0.113.7", Some(42))
        );
        assert_eq!(seen.says(), "203.0.113.7, CH 🇨🇭");
        assert_eq!(super::seen("curl: (6) Could not resolve host"), None);
        assert_eq!(super::seen("ip=\x1b[2J\nloc=CH\n"), None);
        assert_eq!(
            [place("uk"), place("ch"), place("New York")],
            ["GB", "CH", "New York"]
        );
    }
}

//! What every part shares: running programs, asking, and files only the user can read.

use std::fs;
use std::io::{BufRead, IsTerminal, Write};
use std::os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use anyhow::{Context, Result, bail};

/// Where VPNs and system tools put their programs off a user's PATH.
const MORE_PATH: &str = "/usr/local/sbin:/usr/sbin:/sbin:/opt/adguardvpn_cli:/opt/piavpn/bin";

pub fn path() -> String {
    format!("{}:{MORE_PATH}", std::env::var("PATH").unwrap_or_default())
}

pub fn installed(program: &str) -> bool {
    std::env::split_paths(&path()).any(|dir| dir.join(program).is_file())
}

pub fn command(program: &str) -> Command {
    let mut command = Command::new(program);
    command.env("PATH", path());
    command
}

/// What `script` says, given `args` as `$1` and on, or what it had said after `secs` seconds.
pub fn said(secs: u32, script: &str, args: &[&str]) -> String {
    let out = command("timeout")
        .args([&secs.to_string(), "sh", "-c", script, "sh"])
        .args(args)
        .stdin(Stdio::null())
        .output();
    out.map_or_else(
        |_| String::new(),
        |out| {
            let mut said = String::from_utf8_lossy(&out.stdout).into_owned();
            said.push_str(&String::from_utf8_lossy(&out.stderr));
            said
        },
    )
}

/// Runs `args`, with `stdin` as its input. A failure carries what it said.
pub fn run(args: &[&str], stdin: Option<&str>) -> Result<String> {
    let (program, rest) = args.split_first().context("nothing to run")?;
    let mut child = command(program)
        .args(rest)
        .stdin(stdin.map_or_else(Stdio::null, |_| Stdio::piped()))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .with_context(|| format!("can't run {program}"))?;
    if let (Some(text), Some(mut pipe)) = (stdin, child.stdin.take()) {
        // One that ends without reading it all says why in its error.
        let _ = pipe.write_all(text.as_bytes());
    }
    let out = child.wait_with_output()?;
    if !out.status.success() {
        let why = String::from_utf8_lossy(&out.stderr);
        bail!("`{}` failed: {}", args.join(" "), why.trim());
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

pub fn is_root() -> bool {
    user().0 == 0
}

/// This process's user and group.
pub fn user() -> (u32, u32) {
    fs::metadata("/proc/self").map_or((u32::MAX, u32::MAX), |own| (own.uid(), own.gid()))
}

/// This program, run as root: through sudo, unless it's root already.
pub fn as_root() -> Result<Command> {
    let own = std::env::current_exe().context("can't tell where vpn is installed")?;
    if is_root() {
        return Ok(command(&own.to_string_lossy()));
    }
    let mut sudo = command("sudo");
    sudo.arg("--").arg(own);
    Ok(sudo)
}

/// vpn-cli's folder, which only the user can open: it holds private keys.
pub fn folder() -> Result<PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME")
        .map(PathBuf::from)
        .filter(|path| path.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".config")))
        .context("no home folder: HOME isn't set")?;
    let folder = config.join("vpn-cli");
    private_folder(&folder)?;
    Ok(folder)
}

pub fn private_folder(folder: &Path) -> Result<()> {
    fs::DirBuilder::new()
        .recursive(true)
        .mode(0o700)
        .create(folder)
        .and_then(|()| fs::set_permissions(folder, fs::Permissions::from_mode(0o700)))
        .with_context(|| format!("can't use {}", folder.display()))
}

/// Writes a file only the user can read, whole or not at all.
pub fn write_private(path: &Path, text: &str) -> Result<()> {
    let new = path.with_extension(format!("new{}", std::process::id()));
    let write = || -> std::io::Result<()> {
        let _ = fs::remove_file(&new);
        let mut file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&new)?;
        file.write_all(text.as_bytes())?;
        file.sync_all()?;
        fs::rename(&new, path)
    };
    write().with_context(|| format!("can't write {}", path.display()))
}

pub fn has_terminal() -> bool {
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

/// A line the user types, or none without a terminal to ask on.
pub fn ask(question: &str) -> Result<Option<String>> {
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    eprint!("{question} ");
    let mut line = String::new();
    std::io::stdin().lock().read_line(&mut line)?;
    Ok(Some(line.trim().to_owned()))
}

/// As [`ask`], without showing what's typed.
pub fn ask_secret(question: &str) -> Result<Option<String>> {
    let echo = |mode| Command::new("stty").arg(mode).status();
    let _ = echo("-echo");
    let line = ask(question);
    let _ = echo("echo");
    eprintln!();
    line
}

/// Whether the user says yes. No terminal to ask on is a no.
pub fn confirm(question: &str) -> Result<bool> {
    let answer = ask(&format!("{question} [y/N]"))?;
    Ok(answer.is_some_and(|answer| matches!(answer.as_str(), "y" | "Y" | "yes")))
}

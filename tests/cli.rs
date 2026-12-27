//! The real `vpn` against stand-ins for every program it drives: nothing here touches a real VPN,
//! NetworkManager or the network.

use std::fs;
use std::io::{BufRead as _, BufReader, Write as _};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};

use serde_json::json;

/// A VPN's program: `connect` and `disconnect` turn it on and off, unless `<name>.fails` is
/// there, and `status` says which it is. It says how it was called in `said`.
const VPN: &str = r#"#!/bin/sh
here=${0%/*} name=${0##*/}
{ printf '%s' "$name"; for arg; do printf ' [%s]' "$arg"; done; echo; } >> "$here/said"
case $1 in
  connect) [ -e "$here/$name.fails" ] || echo "$name" > "$here/on" ;;
  disconnect) rm -f "$here/on" ;;
  info) cat "$here/$name.info" 2>/dev/null ;;
  status)
    if [ "$(cat "$here/on" 2>/dev/null)" = "$name" ]; then
      echo "Status: Connected"; echo "Connection: Connected to Zurich"
    else echo "Status: Disconnected"; fi ;;
esac
exit 0
"#;
/// curl, as Cloudflare's trace answers it: from CH with a VPN on, and from ES without.
const CURL: &str = r#"#!/bin/sh
here=${0%/*}
case "$*" in *__down*) printf 12500000; exit ;; esac
if [ -e "$here/on" ]; then printf 'ip=198.51.100.7\nloc=CH\n'; else printf 'ip=192.0.2.10\nloc=ES\n'; fi
printf 'dns=0.010\ntcp=0.030\n'
"#;

struct Rig(PathBuf);

impl Drop for Rig {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

impl Rig {
    /// With stand-ins for `vpns`, and nothing else on the PATH that a real VPN could be found on.
    fn new(name: &str, vpns: &[&str]) -> Rig {
        let rig = Rig(std::env::temp_dir().join(format!("vpn-cli-{name}-{}", std::process::id())));
        let _ = fs::remove_dir_all(&rig.0);
        fs::create_dir_all(rig.bin()).unwrap();
        for tool in [
            "sh", "cat", "rm", "timeout", "grep", "tr", "printf", "setsid",
        ] {
            let real = ["/usr/bin", "/bin"].map(|dir| Path::new(dir).join(tool));
            let real = real.into_iter().find(|path| path.exists()).unwrap();
            std::os::unix::fs::symlink(real, rig.bin().join(tool)).unwrap();
        }
        for vpn in vpns {
            rig.program(vpn, VPN);
        }
        rig.program("curl", CURL);
        rig
    }

    fn bin(&self) -> PathBuf {
        self.0.join("bin")
    }

    fn program(&self, name: &str, script: &str) {
        let path = self.bin().join(name);
        fs::write(&path, script).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn command(&self, args: &[&str]) -> Command {
        let mut command = Command::new(env!("CARGO_BIN_EXE_vpn"));
        command
            .args(args)
            .env_clear()
            .env("PATH", self.bin())
            .env("HOME", &self.0)
            .stdin(Stdio::null());
        command
    }

    fn vpn(&self, args: &[&str]) -> Output {
        self.command(args).output().unwrap()
    }

    /// Sends `vpn mcp` each of `requests` once the one before is answered, and gives the answers.
    fn mcp(&self, requests: &[serde_json::Value]) -> Vec<serde_json::Value> {
        let mut command = self.command(&["mcp"]);
        let mut server = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        let mut to = server.stdin.take().unwrap();
        let mut from = BufReader::new(server.stdout.take().unwrap()).lines();
        let answers = requests.iter().map(|request| {
            writeln!(to, "{request}").unwrap();
            serde_json::from_str(&from.next().unwrap().unwrap()).unwrap()
        });
        let answers = answers.collect();
        drop(to);
        assert!(server.wait().unwrap().success());
        assert!(from.next().is_none(), "one answer for each request");
        answers
    }

    fn says(&self, args: &[&str]) -> String {
        let out = self.vpn(args);
        String::from_utf8_lossy(&out.stdout).into_owned() + &String::from_utf8_lossy(&out.stderr)
    }

    fn said(&self) -> String {
        fs::read_to_string(self.bin().join("said")).unwrap_or_default()
    }

    fn on(&self) -> String {
        fs::read_to_string(self.bin().join("on"))
            .unwrap_or_default()
            .trim()
            .to_owned()
    }

    fn json(&self, args: &[&str]) -> serde_json::Value {
        serde_json::from_slice(&self.vpn(args).stdout).unwrap()
    }
}

#[test]
fn connect_picks_one_that_is_ready_and_keeps_how_it_went() {
    let rig = Rig::new("connect", &["protonvpn", "windscribe-cli"]);
    let says = rig.says(&["connect"]);
    assert!(
        says.contains("Proton VPN is on: the internet sees you at 198.51.100.7, CH"),
        "{says}"
    );
    assert_eq!(rig.on(), "protonvpn");

    let status = rig.json(&["status", "--json"]);
    assert_eq!(status["on"][0], "Proton VPN");
    assert_eq!(status["seen"]["country"], "CH");

    let file = rig.0.join(".config/vpn-cli/measurements.jsonl");
    let kept = fs::read_to_string(&file).unwrap();
    assert!(
        kept.contains("\"vpn\":\"proton\"") && kept.contains("\"latency_ms\":20"),
        "{kept}"
    );
    assert!(
        !kept.contains("198.51.100.7") && !kept.contains("192.0.2.10"),
        "no address is kept"
    );
    assert_eq!(
        fs::metadata(&file).unwrap().permissions().mode() & 0o777,
        0o600
    );

    assert!(rig.says(&["disconnect"]).contains("No VPN is on"));
    assert_eq!(rig.on(), "");
    assert!(rig.vpn(&["stats", "--forget"]).status.success());
    assert!(!file.exists());
}

#[test]
fn when_the_best_fails_the_next_takes_over() {
    let rig = Rig::new("failover", &["protonvpn", "windscribe-cli"]);
    // It says it worked, as Proton's does, but it isn't on.
    fs::write(rig.bin().join("protonvpn.fails"), "").unwrap();
    let says = rig.says(&["connect"]);
    assert!(says.contains("Windscribe is on"), "{says}");
    assert_eq!(rig.on(), "windscribe-cli");
    let stats = rig.json(&["stats", "--json"]);
    let of = |id: &str| {
        let vpns = stats["vpns"].as_array().unwrap();
        vpns.iter().find(|vpn| vpn[0] == id).unwrap()[1].clone()
    };
    assert_eq!(
        (
            of("proton")["worked"].as_u64(),
            of("proton")["tries"].as_u64()
        ),
        (Some(0), Some(1))
    );
    assert!(of("windscribe")["score"].as_f64() > of("proton")["score"].as_f64());
}

#[test]
fn a_vpn_in_the_wrong_country_is_turned_off_again() {
    let rig = Rig::new("country", &["protonvpn"]);
    let out = rig.says(&["connect", "proton", "--country", "jp"]);
    assert!(out.contains("Proton VPN went to CH instead of JP"), "{out}");
    assert!(
        rig.said().contains("protonvpn [connect] [--country] [JP]"),
        "{}",
        rig.said()
    );
    assert_eq!(rig.on(), "");
    // As before 3.0: a country alone.
    assert!(rig.says(&["connect", "CH"]).contains("Proton VPN is on"));
}

#[test]
fn switching_turns_the_other_off_first() {
    let rig = Rig::new("switch", &["protonvpn", "windscribe-cli"]);
    rig.vpn(&["connect", "proton"]);
    let says = rig.says(&["connect", "windscribe"]);
    assert!(says.contains("Turning off Proton VPN"), "{says}");
    let said = rig.said();
    let off = said.find("protonvpn [disconnect]").unwrap();
    assert!(
        off < said.find("windscribe-cli [connect]").unwrap(),
        "{said}"
    );
}

#[test]
fn a_signed_out_or_missing_vpn_is_never_picked() {
    let rig = Rig::new("signed-out", &["protonvpn"]);
    fs::write(rig.bin().join("protonvpn.info"), "Account: 'None'\n").unwrap();
    // For privacy, as VPN Gate would do for speed where OpenVPN is installed.
    let says = rig.says(&["connect", "--goal", "privacy"]);
    assert!(says.contains("no VPN is ready"), "{says}");
    let list = rig.json(&["list", "--json"]);
    assert_eq!(
        (&list[0]["state"], &list[1]["state"]),
        (&"signed-out".into(), &"not-installed".into())
    );
    let says = rig.says(&["connect", "mullvad"]);
    assert!(says.contains("vpn install mullvad"), "{says}");
}

#[test]
fn what_is_typed_is_never_run() {
    let rig = Rig::new("typed", &["protonvpn"]);
    let place = format!("CH; touch {}", rig.0.join("pwned").display());
    rig.vpn(&["connect", "proton", "--country", &place]);
    assert!(
        rig.said().contains(&format!("[--country] [{place}]")),
        "{}",
        rig.said()
    );
    assert!(!rig.0.join("pwned").exists());
}

#[test]
fn a_file_is_added_clean_private_and_once() {
    let rig = Rig::new("add", &[]);
    let file = rig.0.join("My home.conf");
    let wireguard = "[Interface]\nPrivateKey = a2V5\nAddress = 10.0.0.2/32\nPostUp = touch /pwned\n\
        [Peer]\nPublicKey = cGVlcg==\nAllowedIPs = 0.0.0.0/0\nEndpoint = 192.0.2.1:51820\n";
    fs::write(&file, wireguard).unwrap();
    let file = file.to_str().unwrap();
    let says = rig.says(&["add", file]);
    assert!(
        says.contains("Added My-home") && says.contains("PostUp = touch /pwned"),
        "{says}"
    );
    let kept = rig.0.join(".config/vpn-cli/tunnels/My-home.conf");
    assert!(!fs::read_to_string(&kept).unwrap().contains("pwned"));
    assert_eq!(
        fs::metadata(&kept).unwrap().permissions().mode() & 0o777,
        0o600
    );
    assert!(
        rig.says(&["add", file])
            .contains("another VPN's name already")
    );
    assert!(
        rig.says(&["add", file, "--name", "proton"])
            .contains("another VPN's name already")
    );

    assert!(
        rig.vpn(&["site", "add", "example.com", "--via", "My-home"])
            .status
            .success()
    );
    assert!(
        rig.says(&["site", "add", "example.com", "--via", "proton"])
            .contains("whole computer")
    );
    assert!(rig.says(&["site", "list"]).contains("example.com"));
    assert!(rig.vpn(&["remove", "My-home"]).status.success());
    assert!(!kept.exists());
}

#[test]
fn an_agent_turns_a_vpn_on_and_off() {
    let rig = Rig::new("mcp", &["protonvpn", "windscribe-cli"]);
    // Like some VPNs' programs, this leaves one of its own running, with its output still open.
    rig.program(
        "protonvpn",
        &VPN.replace("exit 0", "[ \"$1\" = connect ] && /bin/sleep 20 &\nexit 0"),
    );
    let call = |name: &str, arguments: serde_json::Value| {
        json!({ "jsonrpc": "2.0", "id": name, "method": "tools/call",
            "params": { "name": name, "arguments": arguments } })
    };
    let start = std::time::Instant::now();
    let said = rig.mcp(&[
        json!({ "jsonrpc": "2.0", "id": 0, "method": "initialize", "params": {
            "protocolVersion": "2025-06-18", "capabilities": {}, "clientInfo": { "name": "t", "version": "1" } } }),
        call("vpn_kill_switch", json!({ "state": "on" })),
        call("vpn_connect", json!({ "name": "windscribe", "country": " --exec" })),
        call("vpn_connect", json!({ "nome": "proton" })),
        call("vpn_connect", json!({ "name": "proton", "country": "CH" })),
        call("vpn_status", json!({})),
        call("vpn_disconnect", json!({})),
        call("vpn_run", json!({})),
    ]);
    assert!(start.elapsed().as_secs() < 20, "it waited for the program");
    assert_eq!(said[0]["result"]["protocolVersion"], "2025-06-18");
    let text = |at: usize| said[at]["result"]["content"][0]["text"].as_str().unwrap();
    let failed: Vec<_> = (1..7).map(|at| &said[at]["result"]["isError"]).collect();
    assert_eq!(failed, [true, true, true, false, false, false], "{said:#?}");
    assert!(text(1).contains("no VPN is on"), "{}", text(1));
    assert!(text(4).contains("Proton VPN is on"), "{}", text(4));
    let status: serde_json::Value = serde_json::from_str(text(5)).unwrap();
    assert_eq!(status["on"][0], "Proton VPN");
    assert_eq!(rig.on(), "");
    assert_eq!(said[7]["error"]["code"], -32602);
    assert!(!rig.said().contains("exec"), "{}", rig.said());
}

#[test]
fn an_agent_can_speak_the_revision_without_a_handshake() {
    let rig = Rig::new("mcp-newest", &[]);
    let ask = |method: &str, version: &str| {
        json!({ "jsonrpc": "2.0", "id": 1, "method": method, "params": { "_meta": {
            "io.modelcontextprotocol/protocolVersion": version,
            "io.modelcontextprotocol/clientCapabilities": {} } } })
    };
    let said = rig.mcp(&[
        ask("server/discover", "2026-07-28"),
        ask("tools/list", "2026-07-28"),
        ask("tools/list", "1900-01-01"),
        ask("ping", "2026-07-28"),
        json!("not a request"),
    ]);
    assert_eq!(said[0]["result"]["supportedVersions"][0], "2026-07-28");
    for result in [&said[0]["result"], &said[1]["result"]] {
        assert_eq!(result["resultType"], "complete");
        assert!(result["ttlMs"].is_u64() && result["cacheScope"].is_string());
    }
    let tools = said[1]["result"]["tools"].as_array().unwrap();
    assert!(
        tools
            .iter()
            .all(|tool| tool["inputSchema"]["type"] == "object")
    );
    let codes: Vec<_> = said[2..]
        .iter()
        .map(|said| &said["error"]["code"])
        .collect();
    assert_eq!(codes, [-32022, -32601, -32600]);
}

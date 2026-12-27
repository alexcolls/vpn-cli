//! `vpn mcp`: an MCP server on standard input and output, for AI agents. Each tool runs `vpn` itself,
//! as the terminal UI does, so an agent can do nothing the command line can't, and nothing that a
//! VPN's program prints gets into the protocol.

use std::fs;
use std::io::{BufRead as _, Read as _, Write as _};
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Mutex;
use std::thread;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Map, Value, json};

use crate::{lock, providers, sys};

/// The protocol's revision that has no handshake: each request says which revision it speaks.
const NEWEST: &str = "2026-07-28";
/// Those that open with `initialize`, the newest first.
const OLDER: [&str; 4] = ["2025-11-25", "2025-06-18", "2025-03-26", "2024-11-05"];

const NOT_A_REQUEST: i32 = -32600;
const NO_METHOD: i32 = -32601;
const BAD_PARAMS: i32 = -32602;
const NOT_JSON: i32 = -32700;
const NO_VERSION: i32 = -32022;

/// What an agent is told of the whole, before any tool.
const ABOUT: &str = "Controls the VPNs of the user's computer: provider apps, VPN Gate's free servers, \
and the user's own WireGuard and OpenVPN files. Turning one on or off changes the address of the whole \
computer and drops open connections, so do it when the user asks for it, not on your own initiative. \
Start with vpn_status and vpn_list. VPN Gate (`vpngate`) is run by volunteers and logs the user's \
address and the sites they visit: never offer it for privacy. \
Installing, signing in and adding a file need the user: ask them to run `vpn install NAME`, \
`vpn login NAME` or `vpn add FILE` in a terminal. To send a single program through a tunnel, the \
command is `vpn run --via NAME COMMAND`, in a terminal too.";

struct Tool {
    name: &'static str,
    title: &'static str,
    about: &'static str,
    /// The `vpn` command it is, before what it `takes`.
    runs: &'static [&'static str],
    takes: &'static [Arg],
    /// Whether it changes nothing.
    looks: bool,
}

struct Arg {
    name: &'static str,
    about: &'static str,
    /// Whether it goes after `--name`, or by itself.
    option: bool,
    must: bool,
    /// All it can be, or empty where it's any text.
    one_of: &'static [&'static str],
}

const COUNTRY: Arg = Arg {
    name: "country",
    about: "A country's two-letter code, such as JP. With a VPN's name, also a place as vpn_places gives it.",
    option: true,
    must: false,
    one_of: &[],
};
const GOAL: Arg = Arg {
    name: "goal",
    about: "How to pick when no VPN is named. speed, the default: the quickest and most reliable. \
        privacy: only VPNs whose app is open source, and never VPN Gate.",
    option: true,
    must: false,
    one_of: &["speed", "privacy"],
};
const STATE: Arg = Arg {
    name: "state",
    about: "on or off.",
    option: false,
    must: true,
    one_of: &["on", "off"],
};

const TOOLS: [Tool; 12] = [
    Tool {
        name: "vpn_status",
        title: "VPN status",
        about: "Which VPN is on, the public IP address and country the internet sees, and whether the \
            kill switch, the site rules and the automatic failover are on. JSON.",
        runs: &["status", "--json"],
        takes: &[],
        looks: true,
    },
    Tool {
        name: "vpn_list",
        title: "List VPNs",
        about: "Every VPN with its id, its state (on, off, signed-out or not-installed), its cost and \
            how well it has worked from here: a score from 0 to 1, latency and speed. JSON. Other \
            tools take the id as a VPN's name.",
        runs: &["list", "--json"],
        takes: &[],
        looks: true,
    },
    Tool {
        name: "vpn_places",
        title: "List a VPN's places",
        about: "The countries or places one VPN can go to, in its own words. Fails for a VPN that \
            picks the place itself.",
        runs: &["list"],
        takes: &[Arg {
            name: "name",
            about: "The VPN's id, from vpn_list.",
            option: false,
            must: true,
            one_of: &[],
        }],
        looks: true,
    },
    Tool {
        name: "vpn_check",
        title: "Check for leaks",
        about: "Whether anything gets out around the VPN, over IPv4, IPv6 or DNS. JSON: `safe` is \
            false when something leaks, and `ways` says what.",
        runs: &["check", "--json"],
        takes: &[],
        looks: true,
    },
    Tool {
        name: "vpn_connect",
        title: "Turn a VPN on",
        about: "Turns on a VPN for the whole computer, in place of the one that's on, and checks that \
            the internet is reached through it. Without a name it picks the best one that's ready, \
            and tries the next when it fails. Can take a few minutes.",
        runs: &["connect"],
        takes: &[
            Arg {
                name: "name",
                about: "The VPN's id, from vpn_list. Leave it out for the best one.",
                option: false,
                must: false,
                one_of: &[],
            },
            COUNTRY,
            GOAL,
        ],
        looks: false,
    },
    Tool {
        name: "vpn_disconnect",
        title: "Turn the VPN off",
        about: "Turns off the VPN that's on, or the one named, and the automatic failover. From then \
            on the internet sees the user's own address.",
        runs: &["disconnect"],
        takes: &[Arg {
            name: "name",
            about: "The VPN's id, from vpn_list. Leave it out for whichever is on.",
            option: false,
            must: false,
            one_of: &[],
        }],
        looks: false,
    },
    Tool {
        name: "vpn_auto_start",
        title: "Keep a VPN on",
        about: "Keeps a VPN on in the background: the best one, then the next best each time it \
            fails. It returns at once, before the VPN is on: see vpn_status.",
        runs: &["auto", "--background"],
        takes: &[
            Arg {
                about: "Only VPNs that go to this country: its two-letter code, such as JP.",
                ..COUNTRY
            },
            GOAL,
        ],
        looks: false,
    },
    Tool {
        name: "vpn_auto_stop",
        title: "Stop keeping a VPN on",
        about: "Ends vpn_auto_start's failover, and leaves the VPN on.",
        runs: &["auto", "--stop"],
        takes: &[],
        looks: false,
    },
    Tool {
        name: "vpn_kill_switch",
        title: "Kill switch",
        about: "On, the user's programs have no internet except through a VPN, until it's turned off \
            or the computer restarts. Needs a VPN that's on already. It protects the user: turn it \
            off only when they ask. Asks the user for their password.",
        runs: &["lock"],
        takes: &[STATE],
        looks: false,
    },
    Tool {
        name: "vpn_site_list",
        title: "List site rules",
        about: "The rules that send single sites through a tunnel, and whether they're on. JSON.",
        runs: &["site", "list", "--json"],
        takes: &[],
        looks: true,
    },
    Tool {
        name: "vpn_site_edit",
        title: "Add or remove a site rule",
        about: "Adds a rule that sends a site through a tunnel, or removes it. It takes effect at the \
            next vpn_site_rules on.",
        runs: &["site"],
        takes: &[
            Arg {
                name: "action",
                about: "add, which needs via too, or rm to remove.",
                option: false,
                must: true,
                one_of: &["add", "rm"],
            },
            Arg {
                name: "site",
                about: "A domain, which stands for those under it too, or addresses such as \
                    203.0.113.0/24.",
                option: false,
                must: true,
                one_of: &[],
            },
            Arg {
                name: "via",
                about: "For add: the id of a WireGuard or OpenVPN file of the user's, or vpngate, or \
                    vpngate:JP for a country. Provider apps can't do this.",
                option: true,
                must: false,
                one_of: &[],
            },
        ],
        looks: false,
    },
    Tool {
        name: "vpn_site_rules",
        title: "Turn site rules on or off",
        about: "Puts the site rules in place, again after a change, or takes them all away. A site \
            whose tunnel is down gets no connection. Asks the user for their password.",
        runs: &["site"],
        takes: &[STATE],
        looks: false,
    },
];

/// Answers the agent until it closes the input.
pub fn serve() -> Result<()> {
    // Asked once: after an update this process's own file is gone, but the new one is at its path.
    let own = std::env::current_exe().context("can't tell where vpn is installed")?;
    if sys::has_terminal() {
        eprintln!(
            "This is for an agent's program to start, such as: claude mcp add vpn -- vpn mcp"
        );
    }
    for line in std::io::stdin().lock().split(b'\n') {
        let line = line?;
        if line.trim_ascii().is_empty() {
            continue;
        }
        let Ok(message) = serde_json::from_slice::<Value>(&line) else {
            send(&json!({ "jsonrpc": "2.0", "id": null, "error": error(NOT_JSON, "not JSON") }));
            continue;
        };
        if message["method"] == "tools/call" {
            // Beside the rest, as one can take minutes. One that's cut short could leave a VPN half
            // on, so it's never cancelled, and `vpn` ends what it's at even if this process goes.
            let own: PathBuf = own.clone();
            thread::spawn(move || reply(&own, &message).iter().for_each(send));
        } else {
            reply(&own, &message).iter().for_each(send);
        }
    }
    Ok(())
}

fn send(message: &Value) {
    let mut out = std::io::stdout().lock();
    // An agent that's gone reads no answer, and closes the input too.
    let _ = writeln!(out, "{message}").and_then(|()| out.flush());
}

fn error(code: i32, says: &str) -> Value {
    json!({ "code": code, "message": says })
}

/// What to say to a message, if it wants an answer.
fn reply(own: &Path, message: &Value) -> Option<Value> {
    let id = message.get("id");
    let answer = match message["method"].as_str() {
        Some(_) if id.is_none() => return None,
        Some(method) => answer(own, method, &message["params"]),
        None => Err(error(NOT_A_REQUEST, "not a request")),
    };
    Some(match answer {
        Ok(result) => json!({ "jsonrpc": "2.0", "id": id, "result": result }),
        Err(error) => json!({ "jsonrpc": "2.0", "id": id, "error": error }),
    })
}

fn answer(own: &Path, method: &str, params: &Value) -> Result<Value, Value> {
    let info = json!({
        "name": "vpn-cli", "title": "vpn-cli", "version": env!("CARGO_PKG_VERSION"),
        "websiteUrl": env!("CARGO_PKG_REPOSITORY"),
    });
    let versions: Vec<&str> = [NEWEST].into_iter().chain(OLDER).collect();
    let meta = &params["_meta"];
    let version = &meta["io.modelcontextprotocol/protocolVersion"];
    let is_newest = !version.is_null();
    if is_newest && version != NEWEST {
        let mut error = error(NO_VERSION, "Unsupported protocol version");
        error["data"] = json!({ "supported": versions, "requested": version });
        return Err(error);
    }
    if is_newest && !meta["io.modelcontextprotocol/clientCapabilities"].is_object() {
        return Err(error(BAD_PARAMS, "_meta has no clientCapabilities"));
    }
    let mut result = match method {
        "initialize" if !is_newest => {
            let asked = OLDER.iter().find(|own| params["protocolVersion"] == **own);
            json!({
                "protocolVersion": asked.unwrap_or(&OLDER[0]), "capabilities": { "tools": {} },
                "serverInfo": info, "instructions": ABOUT,
            })
        }
        "ping" if !is_newest => json!({}),
        "server/discover" if is_newest => json!({
            "supportedVersions": versions, "capabilities": { "tools": {} }, "instructions": ABOUT,
        }),
        "server/discover" => return Err(error(BAD_PARAMS, "_meta has no protocolVersion")),
        "tools/list" => json!({ "tools": TOOLS.iter().map(Tool::describe).collect::<Vec<_>>() }),
        "tools/call" => call(own, params)?,
        _ => return Err(error(NO_METHOD, &format!("Method not found: {method}"))),
    };
    if is_newest {
        result["resultType"] = "complete".into();
        result["_meta"] = json!({ "io.modelcontextprotocol/serverInfo": info });
        if method != "tools/call" {
            // The same for everyone, until another version of vpn is started.
            result["ttlMs"] = 3_600_000.into();
            result["cacheScope"] = "public".into();
        }
    }
    Ok(result)
}

fn call(own: &Path, params: &Value) -> Result<Value, Value> {
    let name = params["name"].as_str().unwrap_or_default();
    let tool = TOOLS.iter().find(|tool| tool.name == name);
    let tool = tool.ok_or_else(|| error(BAD_PARAMS, &format!("Unknown tool: {name}")))?;
    // What goes wrong from here on is for the agent to read, and do something about.
    let did = tool
        .command(&params["arguments"])
        .and_then(|command| tool.run(own, &command));
    let (says, failed) = match did {
        Ok(says) => (says, false),
        Err(why) => (format!("{why:#}"), true),
    };
    Ok(json!({ "content": [{ "type": "text", "text": says }], "isError": failed }))
}

impl Tool {
    fn describe(&self) -> Value {
        let takes = self.takes.iter().map(|arg| {
            let mut schema = json!({ "type": "string", "description": arg.about });
            if !arg.one_of.is_empty() {
                schema["enum"] = json!(arg.one_of);
            }
            (arg.name.to_owned(), schema)
        });
        let must = self.takes.iter().filter(|arg| arg.must);
        json!({
            "name": self.name, "title": self.title, "description": self.about,
            "inputSchema": {
                "type": "object", "properties": takes.collect::<Map<_, _>>(),
                "required": must.map(|arg| arg.name).collect::<Vec<_>>(),
                "additionalProperties": false,
            },
            "annotations": { "readOnlyHint": self.looks },
        })
    }

    /// The `vpn` command that a call's arguments make.
    fn command(&self, given: &Value) -> Result<Vec<String>> {
        let none = Map::new();
        let given = match given {
            Value::Null => &none,
            given => given
                .as_object()
                .context("the arguments aren't an object")?,
        };
        let is_known = |name: &String| self.takes.iter().any(|arg| arg.name == name);
        if let Some(other) = given.keys().find(|name| !is_known(name)) {
            bail!("{} takes no {other:?}", self.name);
        }
        let mut command: Vec<String> = self.runs.iter().map(|&word| word.to_owned()).collect();
        for arg in self.takes {
            let Some(value) = given.get(arg.name).filter(|value| !value.is_null()) else {
                ensure!(!arg.must, "{} needs {:?}", self.name, arg.name);
                continue;
            };
            let text = value.as_str().map(str::trim).unwrap_or_default();
            // It becomes a word of a command, `vpn`'s and then a VPN's own, and never an option.
            ensure!(
                !text.is_empty() && !text.starts_with('-') && !text.contains(char::is_control),
                "{:?} can't be {value}",
                arg.name
            );
            ensure!(
                arg.one_of.is_empty() || arg.one_of.contains(&text),
                "{:?} is one of: {}",
                arg.name,
                arg.one_of.join(", ")
            );
            if arg.option {
                command.push(format!("--{}", arg.name));
            }
            command.push(text.to_owned());
        }
        Ok(command)
    }

    fn run(&self, own: &Path, command: &[String]) -> Result<String> {
        // Changes take turns: two VPNs turned on at once would each turn the other off.
        static TURN: Mutex<()> = Mutex::new(());
        let _turn = (!self.looks).then(|| TURN.lock());

        // Without internet an agent whose model is elsewhere stops, and can't undo what it did.
        if self.name == "vpn_disconnect" && lock::is_on() {
            bail!(
                "not done: the kill switch is on, so without a VPN there'd be no internet, for you \
                 either. Ask the user whether to turn the kill switch off first."
            );
        }
        if self.name == "vpn_kill_switch"
            && command.ends_with(&["on".to_owned()])
            && providers::on(providers::all()?).is_empty()
        {
            bail!(
                "not done: no VPN is on, so the kill switch would leave no internet, for you either. \
                 Turn one on first, with vpn_connect."
            );
        }

        // A file rather than a pipe, which a VPN's program that stays in the background would hold
        // open, and this would wait for its end.
        let folder = sys::folder()?.join("run");
        sys::private_folder(&folder)?;
        let path = folder.join(format!(
            "mcp-{}-{:?}",
            std::process::id(),
            thread::current().id()
        ));
        let out = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)?;
        let mut said = fs::File::open(&path)?;
        fs::remove_file(&path)?;

        // In a session of its own it has no terminal, where sudo would ask over the agent's screen.
        // It uses SUDO_ASKPASS then, if that's set, or fails.
        let mut vpn = sys::command("setsid");
        vpn.arg(own)
            .args(command)
            .stdin(Stdio::null())
            .stdout(out.try_clone()?)
            .stderr(out);
        // Many agents' programs hand on only a few variables, and systemd's for the user needs this.
        let runtime = format!("/run/user/{}", sys::user().0);
        if std::env::var_os("XDG_RUNTIME_DIR").is_none() && Path::new(&runtime).is_dir() {
            vpn.env("XDG_RUNTIME_DIR", runtime);
        }
        let status = vpn.status().context("can't run setsid, of util-linux")?;

        let mut text = Vec::new();
        said.read_to_end(&mut text)?;
        let text = String::from_utf8_lossy(&text).trim().to_owned();
        // A leak is what `vpn check` found, not a failure to look.
        if status.success() || (self.name == "vpn_check" && text.starts_with('{')) {
            return Ok(text);
        }
        if text.contains("sudo:") {
            bail!(
                "{text}\n\nThis needs the user's password. Ask them to run `vpn {}` in a terminal, or \
                 to set SUDO_ASKPASS for this server, as vpn-cli's README says.",
                command.join(" ")
            );
        }
        bail!("{text}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser as _;

    /// Every tool, with each of its arguments, is a command that `vpn` knows.
    #[test]
    fn every_tool_is_a_command() {
        for tool in &TOOLS {
            let given = tool.takes.iter().map(|arg| {
                let text = arg.one_of.first().unwrap_or(&"JP");
                (arg.name.to_owned(), Value::from(*text))
            });
            let command = tool.command(&Value::Object(given.collect())).unwrap();
            let words = ["vpn"]
                .into_iter()
                .chain(command.iter().map(String::as_str));
            if let Err(why) = crate::Cli::try_parse_from(words) {
                panic!("{}: {why}", tool.name);
            }
        }
    }
}

# vpn-cli

**One command for every VPN you have: free, paid and your own.**

[![CI](https://github.com/alexcolls/vpn-cli/actions/workflows/ci.yml/badge.svg)](https://github.com/alexcolls/vpn-cli/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/alexcolls/vpn-cli)](https://github.com/alexcolls/vpn-cli/releases/latest)
[![Licence: MIT](https://img.shields.io/badge/licence-MIT-blue)](LICENSE)

`vpn` drives the VPN programs you already have, [VPN Gate](https://www.vpngate.net/)'s free servers,
and your own WireGuard and OpenVPN files. It turns on the one that works best from where you are,
moves to the next when it fails, and can send a single app or a single site its own way.

```console
$ vpn connect
Connecting to Proton VPN…
Proton VPN is on: the internet sees you at 203.0.113.7, NL 🇳🇱

$ vpn run --via home,vpngate:JP curl https://example.com   # one app, through two tunnels

$ vpn site add example.org --via work && vpn site on       # one site, through another
```

- **Picks the best.** It scores each VPN by how often it connects, its latency and its speed.
- **Fails over.** `vpn auto` watches the VPN and moves on when it stops working.
- **Routes by app and by site**, and through several tunnels, one inside the other.
- **Fails closed.** When its tunnel drops, an app or site you routed loses its connection. It never
  falls back to your own.
- **Kill switch and leak check** for IPv4, IPv6 and DNS.
- **Telemetry that stays home.** Measurements are kept on your computer and never sent.
- **Ready for AI agents**, through a built-in [MCP server](#ai-agents).

vpn-cli is free and has no accounts, servers or ads. It isn't affiliated with any VPN listed here.

## Install

You need Linux with NetworkManager.

```sh
curl -fsSL https://raw.githubusercontent.com/alexcolls/vpn-cli/main/install.sh | sh
```

This puts one file in `~/.local/bin/vpn`, after checking it against its published checksum. Or
download it yourself from the [releases](https://github.com/alexcolls/vpn-cli/releases), for x86-64
and ARM64. You can check that GitHub built it from this repository:

```sh
gh attestation verify vpn-cli-x86_64-linux.tar.gz --repo alexcolls/vpn-cli
```

**From source**, with Rust 1.90 or newer:

```sh
cargo install --locked --git https://github.com/alexcolls/vpn-cli
```

**What it uses.** Provider apps need nothing more. For everything else, on Debian, Ubuntu or Kali:

```sh
sudo apt install network-manager-openvpn openvpn wireguard-tools nftables dnsmasq-base
```

| Package | Needed for |
|---|---|
| `network-manager-openvpn`, `openvpn` | VPN Gate and `.ovpn` files |
| `wireguard-tools` | `vpn run` and site rules with WireGuard files |
| `nftables` | The kill switch and site rules |
| `dnsmasq-base` 2.87 or newer | Site rules for domains |

To uninstall, run `vpn lock off`, `vpn site off` and `vpn disconnect`, then delete `~/.local/bin/vpn`
and `~/.config/vpn-cli`.

## Start

```sh
vpn                        # the terminal UI: every VPN, and a key for each thing to do
vpn list                   # every VPN, its state and its score
vpn install proton         # show a VPN's official installer, and run it once you say yes
vpn login proton           # sign in, in its own program
vpn connect                # turn on the best one
vpn connect --country JP   # the best one that goes to Japan
vpn status
vpn disconnect
```

With no account at all, `vpn connect vpngate` works once the packages above are there. Read
[what it logs](#the-vpns) first.

## The VPNs

| Name | Cost | Open source app | Pick a country | Privacy policy |
|---|---|---|---|---|
| `proton` Proton VPN | Free, no data limit | yes | paid plans | [policy](https://protonvpn.com/privacy-policy) |
| `windscribe` Windscribe | Free up to 10 GB a month | yes | yes | [policy](https://windscribe.com/privacy) |
| `adguard` AdGuard VPN | Free up to 3 GB a month | no | yes | [policy](https://adguard-vpn.com/en/privacy.html) |
| `warp` Cloudflare WARP | Free, no account | no | no | [policy](https://www.cloudflare.com/application/privacypolicy/) |
| `tailscale` Tailscale | Free, through a machine of yours | yes | your machines | [policy](https://tailscale.com/privacy-policy) |
| `mullvad` Mullvad | Paid | yes | yes | [policy](https://mullvad.net/en/help/privacy-policy) |
| `ivpn` IVPN | Paid | yes | yes | [policy](https://www.ivpn.net/privacy/) |
| `nord` NordVPN | Paid | yes | yes | [policy](https://my.nordaccount.com/legal/privacy-policy/) |
| `express` ExpressVPN | Paid | no | yes | [policy](https://www.expressvpn.com/privacy-policy) |
| `pia` Private Internet Access | Paid | yes | yes | [policy](https://www.privateinternetaccess.com/privacy-policy) |
| `vpngate` VPN Gate | Free, no account | uses OpenVPN | yes | [policy](https://www.vpngate.net/en/about_abuse.aspx) |
| Your `.conf` and `.ovpn` files | Yours | uses WireGuard or OpenVPN | no | |

VPNs already saved in NetworkManager are listed too. vpn-cli never picks them by itself, as one may
be your way into work.

> [!WARNING]
> **VPN Gate isn't private.** It's an academic project whose servers are run by volunteers. It
> [says](https://www.vpngate.net/en/about_abuse.aspx) it records your real IP address and the sites
> you connect to, keeps that for three months or more, and discloses it to police and courts entitled
> to it. Use it to get around a block, not to hide. `--goal privacy` never picks it; plain
> `vpn connect` can.

`vpn install` covers Debian and its relatives for most VPNs. Elsewhere, install the VPN's own Linux
program and vpn-cli finds it.

## Routing

There are two kinds of VPN, and they can't do the same things:

| | Provider apps | Tunnels: your files, VPN Gate |
|---|---|---|
| Whole computer, best pick, failover | yes | yes |
| One app, one site | no | yes |
| Several, one inside the other | only as the first | anywhere |

Many providers, Proton among them, let you download a WireGuard file from your account. Add it with
`vpn add` and it's a tunnel.

### The best one, and the next when it fails

```sh
vpn connect                    # the quickest and most reliable
vpn connect --goal privacy     # only VPNs whose app is open source, and never VPN Gate
vpn auto                       # connect, watch, and move on when it fails
vpn auto --background          # the same, after this terminal closes; --stop ends it
vpn bench                      # turn each one on and time it
vpn stats                      # what's been measured
```

A VPN's score is how often it connects, times how quick it is. One you haven't tried gets a middle
score, so it gets its turn. `vpn auto` checks every 30 seconds and moves on after two failures.
Between two VPNs you'd be seen as you are, unless the [kill switch](#kill-switch-and-leak-check) is
on.

`vpn bench` downloads 10 MB through each VPN, which counts towards free limits.

### One app

```sh
vpn add ~/Downloads/home.conf        # your own WireGuard or OpenVPN file
vpn run --via home firefox
vpn run --via vpngate:JP curl https://example.com
vpn run --via home,vpngate bash      # through home, then VPN Gate
```

The app gets a network of its own whose only way out is the tunnel, with the tunnel's DNS. The rest
of the computer isn't affected. With several tunnels, the first sees you but not where you're going,
and the last sees where you're going but not you.

Close a browser before you run it this way: one that's already open would take the new window outside
the VPN. vpn-cli warns you when it sees that.

### One site

```sh
vpn site add example.org --via home        # it and everything under it
vpn site add 203.0.113.0/24 --via work     # or addresses
vpn site on
vpn site list
vpn site off
```

## Kill switch and leak check

```sh
vpn lock on      # no internet except through a VPN
vpn check        # does anything get out around the VPN? IPv4, IPv6 and DNS
vpn lock off
```

The kill switch covers your programs and containers. It still allows your local network, but not DNS
on it, which would tell the names you look up. `vpn check` exits with 1 when something leaks, so
scripts can use it.

## AI agents

`vpn mcp` is an [MCP](https://modelcontextprotocol.io) server, so Claude, Cursor or any other agent
that speaks MCP can use your VPNs: "put me in Japan", "am I leaking?". In Claude Code:

```sh
claude mcp add --scope user vpn -- vpn mcp
```

Elsewhere, add it to the agent's settings, with the whole path to `vpn`:

```json
{
  "mcpServers": {
    "vpn": { "command": "/home/you/.local/bin/vpn", "args": ["mcp"] }
  }
}
```

| Tool | What it does |
|---|---|
| `vpn_status`, `vpn_list`, `vpn_places`, `vpn_check`, `vpn_site_list` | Look, and change nothing. They're marked read-only, so your agent can allow them without asking |
| `vpn_connect`, `vpn_disconnect` | Turn a VPN on or off |
| `vpn_auto_start`, `vpn_auto_stop` | Keep a VPN on in the background |
| `vpn_kill_switch` | The kill switch |
| `vpn_site_edit`, `vpn_site_rules` | Rules for single sites |

- **What's left to you.** An agent can't install a VPN, sign in, add or remove your files, or run a
  program with `vpn run`.
- **It won't cut itself off.** It can't turn the kill switch on without a VPN, or the VPN off while
  the kill switch is on.
- **Your password.** The kill switch and site rules need root, and the server never sees your
  password. To be asked for it in a window, install `ssh-askpass` and give the server the variables
  `SUDO_ASKPASS=/usr/bin/ssh-askpass` and `DISPLAY`. Otherwise the agent tells you what to run in a
  terminal. Don't let `sudo` run `vpn` without a password: any program of yours could then become root.
- **What the agent sees**, your IP address and your VPNs' names among it, goes to whoever runs its
  model.

## Privacy

**What vpn-cli keeps**, in `~/.config/vpn-cli`, readable only by you:

| File | Holds |
|---|---|
| `measurements.jsonl` | For each try: the time, the VPN, the country, whether it worked, and how quick it was. For 30 days. Never an IP address, a site or an app |
| `tunnels/` | The files you added, with their keys and logins |
| `config.json` | Your site rules |
| `vpngate.csv` | VPN Gate's server list, for an hour |

`vpn stats --forget` deletes the measurements.

**What it contacts**, and only when a command needs it:

| Address | When | What for |
|---|---|---|
| `www.cloudflare.com/cdn-cgi/trace` | `status`, `connect`, `auto`, `bench`, `check`, `run`, the UI | Where the internet sees you, and the latency |
| `speed.cloudflare.com` | `bench` | The speed |
| `www.vpngate.net` | When VPN Gate is used | Its server list |
| VPN Gate's servers | The same | Up to 24 are timed, and up to 6 asked to let you in, to find a quick one |

Like any site you visit, they see the address you come from. `vpn run --quiet` skips the first. The
VPNs' own programs and installers contact their makers.

## Limits

- **Linux only.** Version 3 dropped macOS: the routing is built on NetworkManager, nftables and
  network namespaces.
- **The kill switch doesn't hold back programs that run as root**, because the VPNs' own services do.
- **The kill switch and site rules end at a restart.** Turn them on again after one.
- **Site rules for domains** need NetworkManager to manage `/etc/resolv.conf`. Where it doesn't, as on
  a default Ubuntu, only addresses work. They also miss apps that use encrypted DNS of their own, as
  browsers can.
- **Several tunnels at once** only works for apps started with `vpn run`, not the whole computer.
- **A VPN hides your address, not who you are.** Accounts, cookies and fingerprints still tell. If
  your safety depends on anonymity, use [Tor](https://www.torproject.org/).

## Commands

| Command | What it does |
|---|---|
| `vpn` | Open the terminal UI |
| `vpn list [NAME]` | Every VPN with its state and score, or the places one goes to |
| `vpn install NAME`, `vpn login NAME` | Install a VPN's program, or sign in to it |
| `vpn add FILE [--name NAME]`, `vpn remove NAME` | Add or remove a WireGuard or OpenVPN file |
| `vpn connect [NAME] [--country CH] [--goal speed\|privacy]` | Turn a VPN on. Short: `vpn c` |
| `vpn disconnect [NAME]` | Turn it off. Short: `vpn d` |
| `vpn status` | What's on, and where the internet sees you. Short: `vpn s` |
| `vpn auto [--country CH] [--goal …] [--background\|--stop]` | Keep a VPN on |
| `vpn bench [NAME…] [--yes]`, `vpn stats [--forget]` | Measure the VPNs, or see the measurements |
| `vpn lock on\|off`, `vpn check` | The kill switch, and the leak check |
| `vpn run --via A[,B] [--quiet] COMMAND…` | Run one app through one or more tunnels |
| `vpn site add\|list\|rm\|on\|off` | Rules for single sites |
| `vpn mcp` | Let an AI agent use vpn: its program starts this |

`list`, `status`, `stats`, `check` and `site list` take `--json`. `vpn help COMMAND` says more.

## Contributing

Bug reports, new VPNs and fixes are welcome: see [CONTRIBUTING.md](CONTRIBUTING.md). Report anything
that leaks or runs as root when it shouldn't [privately](SECURITY.md).

## Licence

[MIT](LICENSE). The names of the VPNs belong to their owners.

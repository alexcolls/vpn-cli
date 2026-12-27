# Contributing

Thank you for helping. Bug reports, VPNs to add and fixes are all welcome.

For anything larger than a fix, open an issue first, so nobody's work goes to waste. Report leaks and
security problems [privately](SECURITY.md), not in an issue.

## Set up

You need Linux and Rust 1.90 or newer.

```sh
git clone https://github.com/alexcolls/vpn-cli && cd vpn-cli
cargo run -- list
```

## Check your change

```sh
cargo fmt --check
cargo clippy --all-targets -- -D warnings
cargo test                                    # with stand-ins for the VPNs' programs
cargo build && sudo tests/netns.sh            # real tunnels, site rules and the kill switch
```

None of these touch your own connection. `tests/netns.sh` builds a small internet in network
namespaces, with real WireGuard and OpenVPN servers, and needs `wireguard-tools`, `openvpn`,
`nftables`, `dnsmasq-base`, `python3` and `openssl`. Without `sudo` it runs all but the kill switch's
tests.

## Where things are

| File | Holds |
|---|---|
| `src/main.rs` | The commands |
| `src/providers.rs` | The table of VPNs, and turning each on and off |
| `src/vpngate.rs` | VPN Gate's servers |
| `src/files.rs` | Reading and cleaning WireGuard and OpenVPN files |
| `src/measure.rs` | Measurements, the score, the best pick and failover |
| `src/tunnel.rs` | `vpn run`: a network namespace for each tunnel |
| `src/sites.rs` | Per-site rules |
| `src/lock.rs` | The kill switch and the leak check |
| `src/tui.rs` | The terminal UI |
| `src/mcp.rs` | The MCP server, and the table of its tools |
| `src/sys.rs` | Running programs, becoming root and private files |

## Add a VPN

A VPN with an official Linux program is one entry in `VPNS`, in `src/providers.rs`: its commands, and
how to tell that it's on. Try every command with the real program, signed in and signed out, and say
in the pull request which version you used. vpn-cli never trusts a program's exit code to tell
whether it connected, so `status` and `on_line` matter most. Installers must be the VPN's own.

## Rules that keep it safe

- **Fail closed.** If a tunnel can't come up or drops, what was meant for it gets no connection.
- **Clean what root reads.** WireGuard and OpenVPN files can run commands. Each is rebuilt from an
  allowlist: add to it only what can't run a program, read another file or redirect traffic.
- **Keep it on the computer.** No telemetry leaves it, and measurements never hold an address, a site
  or an app. A change that contacts somewhere new has to say so in the README.
- **No `unsafe`**, and no new dependency for what a few lines can do.

## Commits and pull requests

Commit messages follow [Conventional Commits](https://www.conventionalcommits.org/), such as
`fix(sites): keep rules after a reconnect`. Keep a pull request to one change, and add what users will
notice to the changelog.

Your contribution is released under the [MIT licence](LICENSE). Everyone taking part follows the
[code of conduct](CODE_OF_CONDUCT.md).

## Releasing

Maintainers set the version in `Cargo.toml`, give the changelog its section, merge, and push a tag such
as `v3.0.1`. The release workflow checks that all three agree, builds both binaries and publishes them,
then publishes the crate to crates.io.

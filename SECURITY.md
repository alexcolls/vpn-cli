# Security

## Report a problem

Please report it privately, through
[GitHub's form](https://github.com/alexcolls/vpn-cli/security/advisories/new), and not in an issue.
Say which version, which distribution, and how to make it happen. Take out your own IP address and
keys.

You'll get an answer as soon as a maintainer sees it. vpn-cli is maintained in spare time, so there's no
promised delay. You'll be credited with the fix unless you'd rather not be.

Fixes go into the latest release only.

## What counts

- Traffic, DNS included, that gets out around a tunnel, a site rule or the kill switch when
  [the README](README.md#limits) doesn't say it can
- A WireGuard or OpenVPN file, a VPN Gate server or anything else from outside that runs a command,
  reads a file or gains root
- Keys, passwords or measurements that another user can read, or that leave the computer
- A release or an installer that isn't what it says it is

Problems in a VPN's own program or service go to its maker.

## How it's built

- **Root.** `vpn` runs as you. For `run`, `site` and `lock` it runs itself again with `sudo`, which
  asks for your password, and an app started with `vpn run` runs as you again. VPNs' own installers
  use `sudo` as they see fit, once you've seen them and said yes.
- **Files from outside.** WireGuard and OpenVPN files are rebuilt from an allowlist of settings before
  they're used. Lines that run commands, such as `PostUp`, `up` and `plugin`, never get through.
- **VPN Gate.** The server list comes over HTTPS, and a server has to show VPN Gate's
  certificate. Its operator can still see where you connect to, and VPN Gate
  [keeps logs](README.md#the-vpns).
- **Secrets.** `~/.config/vpn-cli` is readable only by you. Your files' passwords go to
  OpenVPN and NetworkManager through files or pipes, never on a command line, where other programs
  could read them. Providers' own programs ask for theirs, except IVPN's, which takes its account ID on
  the command line.
- **Releases.** GitHub builds them from the tagged commit, with checksums and a
  [provenance attestation](README.md#install).

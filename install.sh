#!/bin/sh
# Installs the latest release of vpn-cli to ~/.local/bin/vpn. Needs no root.
#   curl -fsSL https://raw.githubusercontent.com/alexcolls/vpn-cli/main/install.sh | sh
set -eu

fail() {
  echo "install: $*" >&2
  exit 1
}

# In a function, so that a download cut short runs nothing.
main() {
  [ "$(uname -s)" = Linux ] || fail "vpn-cli is for Linux"
  case $(uname -m) in
    x86_64 | amd64) arch=x86_64 ;;
    aarch64 | arm64) arch=aarch64 ;;
    *) fail "no build for $(uname -m): see 'From source' in the README" ;;
  esac
  file=vpn-cli-$arch-linux.tar.gz
  from=https://github.com/alexcolls/vpn-cli/releases/latest/download
  to=$HOME/.local/bin

  tmp=$(mktemp -d)
  trap 'rm -rf "$tmp"' EXIT
  for name in "$file" SHA256SUMS; do
    curl -fsSL --proto '=https' -o "$tmp/$name" "$from/$name" || fail "can't download $from/$name"
  done
  (cd "$tmp" && grep " $file\$" SHA256SUMS | sha256sum -c - >/dev/null) || fail "$file doesn't match its checksum"
  tar -xzf "$tmp/$file" -C "$tmp" vpn

  mkdir -p "$to"
  # Moved over the old one, which up to 2.0 was a link into a copy of the repository.
  chmod 755 "$tmp/vpn"
  mv -f "$tmp/vpn" "$to/vpn"
  echo "Installed $("$to/vpn" --version) in $to/vpn"

  case :$PATH: in
    *:"$to":*) ;;
    *) echo "$to isn't on your PATH: add it in your shell's settings" ;;
  esac
  missing=
  for need in nmcli:network-manager ip:iproute2 nft:nftables wg:wireguard-tools openvpn:openvpn; do
    PATH=$PATH:/usr/sbin:/sbin command -v "${need%%:*}" >/dev/null || missing="$missing ${need#*:}"
  done
  [ -z "$missing" ] || echo "Some of what it does needs these too (Debian's names):$missing"
}

main

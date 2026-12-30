#!/bin/sh
# Installs web_search and web_fetch from GitHub Releases, checked against SHA256SUMS.
set -eu

REPO=elmyx-labs/elmee-web-tools
BIN_DIR=${ELMEE_WEB_TOOLS_INSTALL_DIR:-$HOME/.local/bin}
VERSION=${ELMEE_WEB_TOOLS_INSTALL_VERSION:-latest}

usage() {
	cat <<EOF
Usage: install.sh

Installs web_search and web_fetch into \$ELMEE_WEB_TOOLS_INSTALL_DIR (default ~/.local/bin).
\$ELMEE_WEB_TOOLS_INSTALL_VERSION picks a release tag such as v0.1.0 (default: latest).
EOF
}

fail() {
	echo "install.sh: $*" >&2
	exit 1
}

for arg in "$@"; do
	case $arg in
	-h | --help) usage && exit 0 ;;
	*) usage >&2 && exit 2 ;;
	esac
done

case $(uname -s) in
Linux) os=unknown-linux-musl ;;
Darwin) os=apple-darwin ;;
*) fail "no prebuilt binaries for $(uname -s); elmee-web-tools runs on Unix (macOS and Linux)" ;;
esac
case $(uname -m) in
x86_64 | amd64) arch=x86_64 ;;
arm64 | aarch64) arch=aarch64 ;;
*) fail "no prebuilt binaries for $(uname -m); see https://github.com/$REPO#install" ;;
esac
target=$arch-$os
asset=elmee-web-tools-$target.tar.gz
if [ "$VERSION" = latest ]; then
	base=https://github.com/$REPO/releases/latest/download
else
	base=https://github.com/$REPO/releases/download/$VERSION
fi

fetch() {
	if command -v curl >/dev/null 2>&1; then
		curl -fsSL -o "$2" "$1"
	else
		wget -qO "$2" "$1"
	fi
}

sha256() {
	if command -v sha256sum >/dev/null 2>&1; then sha256sum "$1"; else shasum -a 256 "$1"; fi | cut -d' ' -f1
}

tmp=$(mktemp -d)
cleanup() { rm -rf "$tmp"; }
trap cleanup EXIT

if ! fetch "$base/$asset" "$tmp/$asset" || ! fetch "$base/SHA256SUMS" "$tmp/SHA256SUMS"; then
	cat >&2 <<EOF
install.sh: no prebuilt elmee-web-tools for $target at $base (no network, or no such release).
Build from source instead (Rust 1.89 or newer, https://rustup.rs):
  cargo install --locked --git https://github.com/$REPO elmee-web-tools
EOF
	exit 1
fi
expected=$(awk -v asset="$asset" '$2 == asset { print $1 }' "$tmp/SHA256SUMS")
[ -n "$expected" ] && [ "$expected" = "$(sha256 "$tmp/$asset")" ] || fail "checksum mismatch for $asset"

tar -xzf "$tmp/$asset" -C "$tmp"
mkdir -p "$BIN_DIR"

installed=""
for bin in web_search web_fetch; do
	[ -f "$tmp/$bin" ] || fail "missing $bin binary in $asset"
	candidate=$(mktemp "$BIN_DIR/.$bin.XXXXXX")
	cp "$tmp/$bin" "$candidate"
	chmod 755 "$candidate"
	ver=$("$candidate" --version) || { rm -f "$candidate"; fail "could not run $bin from $asset"; }
	mv -f "$candidate" "$BIN_DIR/$bin"
	installed="${installed:+$installed, }$ver"
done

echo "Installed $installed to $BIN_DIR"
case :$PATH: in
*:"$BIN_DIR":*) ;;
*) echo "Add $BIN_DIR to your PATH: export PATH=\"$BIN_DIR:\$PATH\"" ;;
esac

#!/bin/sh
# Turns the release archives in DIST into one npm package per platform under OUT,
# each holding both web_search and web_fetch binaries.
set -eu
dist=$1 out=$2
version=$(sed -n 's/^version = "\(.*\)"/\1/p' Cargo.toml | head -n 1)

package() { # target, npm os, npm cpu
	name=elmee-web-tools-$2-$3
	mkdir -p "$out/$name"
	tar -xzf "$dist/elmee-web-tools-$1.tar.gz" -C "$out/$name" web_search web_fetch
	chmod 755 "$out/$name/web_search" "$out/$name/web_fetch"
	cp LICENSE "$out/$name/"
	cat >"$out/$name/package.json" <<JSON
{
  "name": "@elmyx-labs/$name",
  "version": "$version",
  "description": "Prebuilt web_search and web_fetch binaries for $2 $3; install @elmyx-labs/elmee-web-tools instead.",
  "license": "Apache-2.0",
  "repository": "github:elmyx-labs/elmee-web-tools",
  "os": ["$2"],
  "cpu": ["$3"],
  "publishConfig": { "access": "public" }
}
JSON
}

package aarch64-apple-darwin darwin arm64
package x86_64-apple-darwin darwin x64
package aarch64-unknown-linux-musl linux arm64
package x86_64-unknown-linux-musl linux x64

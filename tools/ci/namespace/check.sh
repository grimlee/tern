#!/usr/bin/env bash
# Namespace may still serve its stock image while optimizing a custom build.
# Inspect the installed toolchain without triggering rustup's auto-install.
set -euo pipefail

missing() {
	echo "::error::Namespace runner image is missing $1. Check that the profile's tools/ci/namespace/Dockerfile build is READY." >&2
	exit 1
}

for tool in just bun llvm-config ninja; do
	command -v "$tool" >/dev/null || missing "$tool"
done
[[ -x $(llvm-config --bindir)/ld64.lld ]] || missing ld64.lld
[[ -d /opt/macos-sdk/MacOSX15.5.sdk ]] || missing MacOSX15.5.sdk
channel=$(sed -n 's/^channel = "\(.*\)"/\1/p' rust-toolchain.toml)
rustc=$(rustup which --toolchain "$channel" rustc) || missing "$channel"
"$rustc" --version

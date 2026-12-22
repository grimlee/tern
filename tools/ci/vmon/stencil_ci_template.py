# /// script
# requires-python = ">=3.10"
# dependencies = ["e2b>=2.20.3,<3"]
# ///
"""Build the `stencil-ci` vmon template: the sandbox Tern's Linux CI jobs boot.

Workflows select it with `runs-on: vmon-xlarge/from=stencil-ci` (see the CI
section of the platform repository's apps/build/README.md). It derives from
vmon's public `ci` runner template (Ubuntu 24.04, systemd, Docker, `user` with
passwordless sudo, GitHub actions/runner at /home/user/actions-runner, rustup
with stable, uv, bun, node, go, clang/lld, cmake; `VMON_CI=1` in the runner's
`.env`) and bakes in what .github/workflows/tern.yml's jobs would otherwise
fetch every run:

- apt: the cross toolchains' packages (clang/lld/llvm and the 20 series for
  the Windows legs, cmake, zlib/bzip2 headers, hfsprogs, zip/unzip) and
  OpenJDK 17 for the Android SDK's tools (`JAVA_HOME` in the runner's `.env`),
  and mold, which ci.yml's `linux` job links with;
- wasm-pack and binaryen at the pins of tern.yml's `web` job;
- the macOS SDK package-tern.sh pins, unpacked in /opt/macos-sdk
  (`TERN_MACOS_SDK` in the runner's `.env`);
- cargo-xwin's MSVC CRT + Windows SDK sysroot (~/.cache/cargo-xwin), fetched
  by the cargo-xwin release package-tern.sh pins, before the source layer so
  vmon's step cache keeps it until that pin moves;
- the Docker images the scripts run: almalinux:8 (linux-x86_64's container,
  linux-arm64's sysroot), alpine:3.22 (musl sysroots), amake/innosetup
  (package-tern-setup.sh's pin);
- a git checkout of the pinned commit at actions/checkout's path
  (/home/user/actions-runner/_work/tern/tern, `origin` = the GitHub
  URL; the workflows check out with `clean: false`, so the job fetches into it
  and rewrites only the files its commit changed), with
  - the build's assets (lib/**, app/**, tools/oracle/native/**) fetched in place
    from cdn.stencil.so (tools/assets),
  - the rust-toolchain.toml toolchain plus every vmon-built Tern target,
  - target/cross holding package-tern.sh's pinned tools (cargo-xwin,
    rcodesign) and the Android SDK, NDK included, as it installs them,
  - the Cargo registry warmed, and a pre-built `target/`: the `web` job's
    wasm, every vmon leg of tern.yml's `build` matrix packaged by
    package-tern.sh as that job runs it (`ci` profile; the glibc
    linux-x86_64 in its almalinux container's target/almalinux, beside the
    serial legs), `cargo check --workspace`, the tern-sdk tests and ci.yml's
    Linux gate (`just clippy`, `just test`'s test build).

The build needs no GitHub credentials: the script packs the pinned commit's
objects from the local clone (`git pack-objects`) and
uploads them; the sandbox rebuilds the very commit as a shallow clone, so a
job's fetch only transfers what is newer.

Rebuild after bumping rust-toolchain.toml, Cargo.lock or a pin in tern.yml,
package-tern.sh or package-tern-setup.sh, or when the pre-built `target/` has
drifted far from main (it only goes stale: jobs rebuild the difference, slower
but correct). Build from a commit that is on GitHub (main) and whose assets
are on cdn.stencil.so:

    E2B_API_URL=<vmon API URL> E2B_API_KEY=<`github-ci` team API key> \\
        uv run tools/ci/vmon/stencil_ci_template.py [--ref main|<sha>] [--tag NAME] [--full] [--plan]

A build is incremental or full. An incremental build (the default) forks the
build `default` names instead of `ci`: it moves that template's checkout from
the parent's commit to the new one (shipping the commit and the objects of
its tree the parent's lacks; `checkout` rewrites only the changed files, so
cargo rebuilds only what they touch), fetches changed assets and new crates,
and reruns every pre-build. A full build (`--full`) bakes everything from
`ci`. Each build records its commit and chain in a tag,
`chain-<sha12>-<n>-<root>-<recipe>`: n incremental builds since the full one,
built at <root> (UTC), whose base layers (apt packages, pinned downloads,
toolchain, targets) hash to <recipe>; a `default` without one but with
`stencil-<sha12>` counts as a full build. The script builds full instead when
`default` is missing or names no commit, when the toolchain or a base layer
changed since it, when over a quarter of Cargo.lock's external packages
changed, and, to flatten the chain (each incremental build keeps the stale
target/ files of the ones before, and the `ci` template moves on), when its
full build is MAX_CHAIN_DAYS old. vmon itself re-roots a build whose overlay
outgrows its base, as long as the builds keep the parent's disk size (the
script never sets one). `--plan` prints the chosen mode, the parent and the
commit range, and builds nothing.

The build runs at 16 vCPU / 32768 MB, the `vmon-xlarge` size, so
`vmon-xlarge/from=stencil-ci` jobs fork its snapshot (other sizes cold-boot
its disk). It is tagged `default` and `stencil-<sha12>`; roll back with
`vmon-xlarge/from=stencil-ci:stencil-<sha12>` or by pointing `default` at an
older build (`POST /templates/tags`). `--tag NAME` tags it NAME alone, leaving
`default` where it is, for a branch to try with
`vmon-xlarge/from=stencil-ci:NAME`; the script refuses it while stencil-ci
has no `default` tag, as a reference without a tag then resolves the newest
ready build.

vmon cancels a build after an hour, less than the pre-builds take, so they
run in stages: each a `stencil-ci-stage` build from the last (`<tag>-<n>`),
whose pre-build step starts the next pending one only within
`--stage-minutes` of its start; a last build from the final stage adds the
runner's `.env` and takes the stencil-ci name and tags. Every stage forks a
full template, so `target/` carries over. An incremental build's first stage
forks the parent and moves its checkout before its pre-build step.
"""

from __future__ import annotations

import argparse
import hashlib
import os
import re
import subprocess
import sys
import tempfile
import time
import uuid
from dataclasses import dataclass
from datetime import datetime, timedelta, timezone
from pathlib import Path

REPO_URL = "https://github.com/stencil-hq/tern"
NAME = "stencil-ci"
# The intermediate builds of the staged pre-build (see the module docstring).
STAGE_NAME = "stencil-ci-stage"
# The flatten policy (see the module docstring): a build from a parent whose
# chain's full build is MAX_CHAIN_DAYS old is full; so is one whose Cargo.lock
# changed more than LOCK_CHURN of its external packages, as that rebuilds most
# of target/.
MAX_CHAIN_DAYS = 7
LOCK_CHURN = 0.25
# chain-<sha12>-<incremental builds since the full one>-<full build's UTC
# time>-<recipe>, on every build (see the module docstring).
CHAIN_TAG = re.compile(r"chain-([0-9a-f]{12})-(\d+)-(\d{8}\.\d{4})-([0-9a-f]{8})")
ROOT_FORMAT = "%Y%m%d.%H%M"
# A full build's rollback tag, all a `default` built before chain tags has.
SHA_TAG = re.compile(r"stencil-([0-9a-f]{12})")
CPU_COUNT = 16
MEMORY_MB = 32768
ROOT = Path(__file__).resolve().parents[3]

# actions/checkout's workspace for this repository; Cargo fingerprints are
# path-sensitive, so the pre-built target/ only helps here.
WORKSPACE = "/home/user/actions-runner/_work/tern/tern"
MACOS_SDK_DIR = "/opt/macos-sdk"
JAVA_HOME = "/usr/lib/jvm/java-17-openjdk-amd64"
# The assets ci.yml's and tern.yml's build jobs fetch.
ASSET_PREFIXES = "lib app tools/oracle/native"

# Every Tern target the vmon jobs build (tern.yml's matrix minus the glibc
# linux-x86_64, which installs its toolchain in its container).
RUST_TARGETS = [
    "aarch64-apple-darwin",
    "x86_64-apple-darwin",
    "x86_64-pc-windows-msvc",
    "aarch64-pc-windows-msvc",
    "x86_64-unknown-linux-musl",
    "aarch64-unknown-linux-musl",
    "aarch64-unknown-linux-gnu",
    "aarch64-linux-android",
    "x86_64-linux-android",
    "wasm32-unknown-unknown",
]

APT_PACKAGES = [
    "clang",
    "lld",
    "llvm",
    "zip",
    "unzip",
    "cmake",
    "zlib1g-dev",
    "libbz2-dev",
    "hfsprogs",
    "clang-20",
    "lld-20",
    "llvm-20",
    "openjdk-17-jdk-headless",
    "mold",
]

# The pre-builds, in order. Each runs once per template, the build user's
# marker file in PREBUILT recording its seconds. `linux-x86_64` (glibc) runs
# in the background beside the others: its almalinux container keeps its own
# target/almalinux, while the rest share target/ and so its lock.
PREBUILT = "/home/user/.cache/stencil-prebuilt"
SERIAL_PREBUILDS = [
    "web",
    "windows-x86_64",
    "windows-arm64",
    "macos-arm64",
    "macos-x86_64",
    "linux-musl-x86_64",
    "linux-musl-arm64",
    "linux-arm64",
    "android-arm64",
    "android-x86_64",
    "check",
    "tern-sdk-tests",
    "clippy",
    "tests",
]
GLIBC_PREBUILD = "linux-x86_64"
PREBUILDS = [*SERIAL_PREBUILDS, GLIBC_PREBUILD]
PREBUILD_NAMES = " ".join(PREBUILDS)
# Printed by the status step (never in a command's text, so the logged
# command does not match): `stencil-prebuilt: <name> <seconds>` per finished
# pre-build, then `stencil-pending: <names>`.
PREBUILT_LINE = re.compile(r"stencil-prebuilt: (\S+) (\d+)")
PENDING_LINE = re.compile(r"stencil-pending:(.*)")

# Retries a flaky download (the Microsoft CDN cuts bodies short now and then).
RETRY = 'retry() { for i in 1 2 3 4; do "$@" && return 0; sleep $((i * 15)); done; return 1; }'

# As tern.yml's build job and package-tern.sh run cargo.
ENV = (
    "export RUSTUP_HOME=/home/user/.rustup CARGO_HOME=/home/user/.cargo "
    "PATH=/home/user/.cargo/bin:$PATH CI=true"
)


def git(*args: str, binary: bool = False):
    out = subprocess.run(["git", "-C", str(ROOT), *args], check=True, capture_output=True).stdout
    return out if binary else out.decode()


class PinError(Exception):
    """A pin the script reads is missing from a commit's scripts or workflow."""


def pin(pattern: str, text: str, what: str) -> re.Match:
    found = re.search(pattern, text, re.S)
    if not found:
        raise PinError(f"{what} not found")
    return found


class Pins:
    """The download pins of the pinned commit's scripts and workflow."""

    def __init__(self, sha: str):
        package = git("show", f"{sha}:tools/build/package-tern.sh")
        setup = git("show", f"{sha}:tools/build/package-tern-setup.sh")
        workflow = git("show", f"{sha}:.github/workflows/tern.yml")
        found = pin(
            r'sdk_version=(\S+)\n.*?fetch "(https://[^"]*macosx-sdks[^"]*)" \\\n\s*"[^"]*" ([0-9a-f]{64})',
            package,
            "the macOS SDK pin",
        )
        self.macos_sdk = found[1]
        self.macos_sdk_url = found[2].replace("$sdk_version", found[1])
        self.macos_sdk_sha = found[3]
        # tool NAME URL SHA_X86_64 SHA_AARCH64 [STRIP]
        self.tools = re.findall(
            r"\$\(tool (\S+) \\\n\s*(\S+) \\\n\s*([0-9a-f]{64}) \\\n\s*[0-9a-f]{64}(?: (\d+))?\)",
            package,
        )
        names = {name.split("-")[0] for name, *_ in self.tools}
        if not {"cargo", "rcodesign"} <= names:
            raise PinError(f"package-tern.sh's tool pins changed shape: {names}")
        self.xwin = next(t for t in self.tools if t[0].startswith("cargo-xwin-"))
        self.ndk = pin(r"\bndk=(\S+)", package, "the NDK pin")[1]
        packages = pin(r"sdk_packages=\((.*?)\)\n", package, "the Android SDK packages")[1]
        self.sdk_packages = [p.replace("$ndk", self.ndk) for p in re.findall(r"""['"]([^'"]+)['"]""", packages)]
        found = pin(
            r"Linux-x86_64\)\n\s*cmdline=(\S+)\n\s*sum=([0-9a-f]{64})", package, "the Android command-line tools pin"
        )
        self.cmdline, self.cmdline_sha = found[1], found[2]
        self.innosetup = pin(r"(amake/innosetup:\S+@sha256:[0-9a-f]{64})", setup, "the Inno Setup image pin")[1]
        found = pin(
            r"version=(v[\d.]+)\n.*?archive=wasm-pack-\$version-x86_64-unknown-linux-musl\n.*?echo \"([0-9a-f]{64})",
            workflow,
            "the wasm-pack pin",
        )
        self.wasm_pack, self.wasm_pack_sha = found[1], found[2]
        found = pin(r"version=(version_\d+)\n.*?echo \"([0-9a-f]{64})  \$RUNNER_TEMP/binaryen", workflow, "the binaryen pin")
        self.binaryen, self.binaryen_sha = found[1], found[2]
        self.wasm_pack_cmd = pin(r"run: (wasm-pack build app/tern-web [^\n]+)", workflow, "the web build command")[1]


def install_tools(p: Pins) -> str:
    """Root: wasm-pack, binaryen and the macOS SDK."""
    wasm_pack = f"wasm-pack-{p.wasm_pack}-x86_64-unknown-linux-musl"
    return f"""set -eux
{RETRY}
tmp="$(mktemp -d)"
retry curl -fsSL -o "$tmp/wasm-pack.tar.gz" "https://github.com/rustwasm/wasm-pack/releases/download/{p.wasm_pack}/{wasm_pack}.tar.gz"
echo "{p.wasm_pack_sha}  $tmp/wasm-pack.tar.gz" | sha256sum -c -
tar -xzf "$tmp/wasm-pack.tar.gz" -C /opt
ln -sf /opt/{wasm_pack}/wasm-pack /usr/local/bin/wasm-pack
retry curl -fsSL -o "$tmp/binaryen.tar.gz" "https://github.com/WebAssembly/binaryen/releases/download/{p.binaryen}/binaryen-{p.binaryen}-x86_64-linux.tar.gz"
echo "{p.binaryen_sha}  $tmp/binaryen.tar.gz" | sha256sum -c -
tar -xzf "$tmp/binaryen.tar.gz" -C /opt
for bin in /opt/binaryen-{p.binaryen}/bin/*; do ln -sf "$bin" /usr/local/bin/; done
retry curl -fsSL -o "$tmp/sdk.tar.xz" "{p.macos_sdk_url}"
echo "{p.macos_sdk_sha}  $tmp/sdk.tar.xz" | sha256sum -c -
mkdir -p {MACOS_SDK_DIR}
tar -xJf "$tmp/sdk.tar.xz" -C {MACOS_SDK_DIR}
test -d {MACOS_SDK_DIR}/MacOSX{p.macos_sdk}.sdk
rm -rf "$tmp"
wasm-pack --version
wasm-opt --version
"""


def pull_images(p: Pins) -> str:
    return f"""set -eux
{RETRY}
# Build steps run without an init system: an engine of the step's own, its
# stale pid and socket files (from the `ci` build's snapshot) cleared first.
rm -f /run/docker.pid /run/docker.sock /run/containerd/containerd.sock
dockerd >/tmp/dockerd.log 2>&1 &
engine=$!
for i in $(seq 60); do docker info >/dev/null 2>&1 && break; sleep 1; done
docker info >/dev/null
retry docker pull almalinux:8
retry docker pull alpine:3.22
retry docker pull --platform linux/amd64 {p.innosetup}
docker image ls
kill "$engine"
wait "$engine" || true
"""


def xwin_download(p: Pins) -> str:
    """User: cargo-xwin's sysroot (MSVC CRT + Windows SDK for x86_64 and
    aarch64, ~/.cache/cargo-xwin), splatted by the pinned cargo-xwin itself so
    `cargo xwin build` finds it complete. Only the pin is in the command, so
    vmon's step cache keeps this layer until package-tern.sh moves it."""
    name, url, sha, strip = p.xwin
    return f"""set -eux
{RETRY}
export PATH=/home/user/.cargo/bin:$PATH
tmp="$(mktemp -d)"
retry curl -fsSL -o "$tmp/cargo-xwin.tar.gz" "{url.replace("ARCH", "x86_64")}"
echo "{sha}  $tmp/cargo-xwin.tar.gz" | sha256sum -c -
tar -xzf "$tmp/cargo-xwin.tar.gz" -C "$tmp" --strip-components={strip or 0}
cd "$tmp"
cargo new -q --vcs none probe
cd probe
for target in x86_64-pc-windows-msvc aarch64-pc-windows-msvc; do
    retry "$tmp/cargo-xwin" xwin env --target "$target" >/dev/null
done
cd /
rm -rf "$tmp"
du -sh "$HOME/.cache/cargo-xwin"
"""


def unpack(sha: str) -> str:
    """User: the pinned commit as a shallow clone, its build's assets in
    place and the index refreshed, so actions/checkout leaves unchanged files
    (and their mtimes) alone. `.git/shallow` names the commit itself, as
    `clone --depth=1` does: naming its parents instead makes git look for
    their objects, and actions/checkout's fetch and `checkout -B` over a moved
    branch fail with "Could not read <parent>"."""
    return f"""set -eux
rm -rf {WORKSPACE}
mkdir -p {WORKSPACE}
cd {WORKSPACE}
git init -q
git remote add origin {REPO_URL}
git index-pack --stdin < /tmp/stencil-src/src.pack
echo {sha} > .git/shallow
git update-ref refs/remotes/origin/main {sha}
git checkout -q --detach {sha}
test "$(git rev-parse HEAD)" = {sha}
# Ignored files, which the jobs' `clean: false` checkouts keep and their
# fetch step finds in place.
python3 tools/assets/assets.py fetch {ASSET_PREFIXES}
# Racily clean entries (index written the second the files were) and the
# fork's new inodes and ctimes would make actions/checkout's
# `checkout --force` rewrite files, bumping the mtimes the pre-built
# target/ depends on.
git config core.checkStat minimal
git config core.trustctime false
sleep 1
git update-index -q --refresh
git diff-files --quiet
test -z "$(git status --porcelain --untracked-files=no)"
sudo rm -rf /tmp/stencil-src
"""


def update(base: str, sha: str) -> str:
    """User: an incremental build's checkout moved from the parent's commit
    to the new one, left as unpack leaves a fresh one (`.git/shallow` naming
    the commit itself); `checkout` rewrites only the files that differ, so the
    pre-built target/ keeps the rest. Then the new commit's changed assets and
    crates, and no pre-build marked done."""
    return f"""set -eux
{ENV}
cd {WORKSPACE}
test "$(git rev-parse HEAD)" = {base}
git index-pack --stdin < /tmp/stencil-src/src.pack
echo {sha} > .git/shallow
git update-ref refs/remotes/origin/main {sha}
git update-index -q --refresh
git checkout -q --detach {sha}
test "$(git rev-parse HEAD)" = {sha}
python3 tools/assets/assets.py fetch {ASSET_PREFIXES}
cargo fetch --locked
sleep 1
git update-index -q --refresh
git diff-files --quiet
test -z "$(git status --porcelain --untracked-files=no)"
rm -rf {PREBUILT}
sudo rm -rf /tmp/stencil-src
"""


def install_rust() -> str:
    targets = " ".join(RUST_TARGETS)
    return f"""set -eux
{ENV}
cd {WORKSPACE}
rustup toolchain install
channel="$(sed -n 's/^channel *= *"\\(.*\\)"/\\1/p' rust-toolchain.toml)"
rustup target add --toolchain "$channel" {targets}
rustup show active-toolchain
cargo fetch --locked
"""


def cross_tools(p: Pins) -> str:
    """User: target/cross as package-tern.sh's `tool` and Android branch leave
    it (same directories, same `.installed` marker)."""
    lines = []
    for name, url, sha, strip in p.tools:
        lines.append(
            f"""retry curl -fsSL -o "$tmp/{name}.tar.gz" "{url.replace("ARCH", "x86_64")}"
echo "{sha}  $tmp/{name}.tar.gz" | sha256sum -c -
rm -rf target/cross/{name} && mkdir -p target/cross/{name}
tar -xzf "$tmp/{name}.tar.gz" -C target/cross/{name} --strip-components={strip or 0}"""
        )
    tools = "\n".join(lines)
    packages = " ".join(f"'{pkg}'" for pkg in p.sdk_packages)
    return f"""set -eux
{RETRY}
cd {WORKSPACE}
tmp="$(mktemp -d)"
mkdir -p target/cross
{tools}
sdk=$PWD/target/cross/android-sdk
retry curl -fsSL -o "$tmp/cmdline-tools.zip" "https://dl.google.com/android/repository/{p.cmdline}"
echo "{p.cmdline_sha}  $tmp/cmdline-tools.zip" | sha256sum -c -
unzip -q "$tmp/cmdline-tools.zip" -d "$tmp"
rm -rf "$sdk/cmdline-tools" && mkdir -p "$sdk/cmdline-tools"
mv "$tmp/cmdline-tools" "$sdk/cmdline-tools/latest"
export JAVA_HOME={JAVA_HOME}
retry "$sdk/cmdline-tools/latest/bin/sdkmanager" --sdk_root="$sdk" --install {packages} </dev/null
echo {packages} > "$sdk/.installed"
test -d "$sdk/ndk/{p.ndk}"
rm -rf "$tmp"
du -sh target/cross/*
"""


def prebuild(p: Pins, sha: str, stage_minutes: int) -> str:
    """User: the pending pre-builds, what the jobs build as they build it:
    the `web` job's wasm, tern.yml's `build` legs (package-tern.sh without
    signing secrets, so macOS bundles are ad-hoc signed and not notarized and
    the APK is debug-signed; Windows legs with LLVM 20 first on PATH; the
    runner `.env`'s TERN_MACOS_SDK and JAVA_HOME), `cargo check --workspace`,
    the tern-sdk tests and ci.yml's `linux` job (`just clippy`, then the
    workspace test targets `just test` passes to nextest, with mold through
    COMPILER_PATH).
    After the first, a pre-build starts only within `stage_minutes` of the
    step's start; the glibc leg's background build is waited for."""
    return f"""set -eux
{ENV}
cd {WORKSPACE}
export GITHUB_SHA={sha}
# Build steps run without a locale; javac (tools/android/build.sh) then reads
# sources as US-ASCII and rejects their UTF-8.
export LANG=C.UTF-8 LC_ALL=C.UTF-8
export TERN_MACOS_SDK={MACOS_SDK_DIR}/MacOSX{p.macos_sdk}.sdk JAVA_HOME={JAVA_HOME}
state={PREBUILT}
mkdir -p "$state"
budget=$(({stage_minutes} * 60))
ran=0

# Docker for the glibc leg's almalinux container and the musl legs' alpine
# one; build steps run without an init system, so an engine of the step's
# own, stopped at the end as pull_images stops its.
sudo rm -f /run/docker.pid /run/docker.sock /run/containerd/containerd.sock
sudo sh -c 'dockerd >/tmp/dockerd.log 2>&1 & echo $! >/tmp/dockerd.pid'
for i in $(seq 60); do sudo docker info >/dev/null 2>&1 && break; sleep 1; done
sudo docker info >/dev/null
docker info >/dev/null 2>&1 || sudo chmod a+rw /run/docker.sock

# NAME COMMAND...: once per template, timed, while the stage's budget lasts.
run() {{
	local name=$1 start=$SECONDS
	shift
	if [[ -e $state/$name ]] || ((ran && SECONDS >= budget)); then
		return 0
	fi
	"$@"
	echo $((SECONDS - start)) >"$state/$name"
	echo "prebuilt $name in $((SECONDS - start))s"
	df -h /
	ran=1
}}
web() {{
	{p.wasm_pack_cmd}
}}
# TARGET [VAR=VALUE...]: tern.yml's `Build and package` step, its outputs
# (root's, from the glibc container) deleted.
package() {{
	local target=$1
	shift
	# Only while the pinned commit's package-tern.sh still requires it.
	if grep -q TERN_WEB_PKG tools/build/package-tern.sh; then
		export TERN_WEB_PKG=$PWD/target/tern-web/pkg
	fi
	env "$@" tools/build/package-tern.sh "$target" 0.0.0-template "/tmp/stencil-dist/$target"
	sudo rm -rf "/tmp/stencil-dist/$target"
}}
llvm20=PATH=/usr/lib/llvm-20/bin:$PATH

run web web
glibc=
if [[ ! -e $state/{GLIBC_PREBUILD} ]]; then
	glibc_start=$SECONDS
	package {GLIBC_PREBUILD} >/tmp/glibc.log 2>&1 &
	glibc=$!
fi
run windows-x86_64 package windows-x86_64 "$llvm20"
run windows-arm64 package windows-arm64 "$llvm20"
run macos-arm64 package macos-arm64
run macos-x86_64 package macos-x86_64
run linux-musl-x86_64 package linux-musl-x86_64
run linux-musl-arm64 package linux-musl-arm64
run linux-arm64 package linux-arm64
run android-arm64 package android-arm64
run android-x86_64 package android-x86_64
run check cargo check --workspace --locked
run tern-sdk-tests cargo test -p tern-sdk --locked --no-run
# Match ci.yml: the checkout pins incremental on even under CI, and Cargo
# cannot reuse those units for the non-incremental Linux gate.
export CARGO_INCREMENTAL=0 COMPILER_PATH=/usr/libexec/mold
run clippy cargo clippy --workspace --all-targets --locked
run tests cargo test --workspace --tests --locked --no-run
if [[ -n $glibc ]]; then
	if ! wait "$glibc"; then
		tail -n 300 /tmp/glibc.log
		exit 1
	fi
	tail -n 20 /tmp/glibc.log
	echo $((SECONDS - glibc_start)) >"$state/{GLIBC_PREBUILD}"
	echo "prebuilt {GLIBC_PREBUILD} in $((SECONDS - glibc_start))s (beside the others)"
fi

sudo kill "$(cat /tmp/dockerd.pid)"
timeout 120 sh -c 'while sudo kill -0 "$(cat /tmp/dockerd.pid)" 2>/dev/null; do sleep 1; done'
sudo rm -f /tmp/dockerd.pid
test -z "$(git status --porcelain --untracked-files=no)"
"""


def status(nonce: str) -> str:
    """User: the pre-builds done and pending, and the disk they take. The
    nonce keeps the step out of the step cache, so a stage whose pre-build
    step is a cache hit still reports."""
    return f"""# {nonce}
set -eu
cd {WORKSPACE}
pending=
for name in {PREBUILD_NAMES}; do
	if [[ -e {PREBUILT}/$name ]]; then
		printf 'stencil-%s: %s %s\\n' prebuilt "$name" "$(cat {PREBUILT}/$name)"
	else
		pending="$pending $name"
	fi
done
printf 'stencil-%s:%s\\n' pending "$pending"
sudo du -sh target/* "$HOME/.cargo/registry" "$HOME/.rustup" "$HOME/.cache/cargo-xwin" 2>/dev/null || true
df -h /
"""


def runner_env(p: Pins) -> str:
    """User: the runner's `.env` entries, replacing a parent build's."""
    return f"""set -eux
env=/home/user/actions-runner/.env
sed -i -e '/^TERN_MACOS_SDK=/d' -e '/^JAVA_HOME=/d' -e '$a\\' "$env"
printf '%s\\n' TERN_MACOS_SDK={MACOS_SDK_DIR}/MacOSX{p.macos_sdk}.sdk JAVA_HOME={JAVA_HOME} >> "$env"
"""


def recipe(p: Pins, sha: str) -> str:
    """The hash of a full build's base layers for the commit: the steps
    before the checkout and the toolchain ones (the commit itself left out)."""
    layers = [
        " ".join(APT_PACKAGES),
        install_tools(p),
        pull_images(p),
        xwin_download(p),
        install_rust(),
        cross_tools(p),
        git("show", f"{sha}:rust-toolchain.toml"),
    ]
    return hashlib.sha256("\n".join(layers).encode()).hexdigest()[:8]


def src_objects(sha: str, base: str | None) -> list[bytes]:
    """`rev-list --objects` lines of the commit and its tree, less those of
    the tree of `base` (the parent build's commit) when given."""
    objects = git("rev-list", "--objects", "--no-walk", sha, binary=True).splitlines()
    if base is None:
        return objects
    have = git("rev-list", "--objects", "--no-walk", base, binary=True).splitlines()
    have = {line.split(b" ", 1)[0] for line in have}
    return [line for line in objects if line.split(b" ", 1)[0] not in have]


def pack(objects: list[bytes], ctx: Path) -> None:
    """The objects (one pack) in the build's file context."""
    objects = b"".join(line + b"\n" for line in objects)
    with open(ctx / "src.pack", "wb") as out:
        subprocess.run(
            ["git", "-C", str(ROOT), "pack-objects", "-q", "--stdout"], input=objects, stdout=out, check=True
        )
    print(f"src.pack: {(ctx / 'src.pack').stat().st_size / 2**20:.0f} MiB", flush=True)


# Same as `ci`: snapshot with dockerd up, so forks start ready.
START_CMD = ("sudo systemctl start docker.service", "sudo docker info >/dev/null 2>&1")


def make_stage(p: Pins, sha: str, ctx: Path, parent: str | None, base: Parent | None, stage_minutes: int):
    """A pre-build stage: the first from `ci` with the toolchains and the
    checkout (full) or from the `base` build with its checkout moved
    (incremental), the others from the stage before."""
    from e2b import Template

    if parent is None and base is not None:
        template = (
            Template(file_context_path=str(ctx))
            .from_template(f"{NAME}:{base.tag}")
            .copy(["src.pack"], "/tmp/stencil-src/", user="user")
            .run_cmd(update(base.sha, sha), user="user")
        )
    elif parent is None:
        template = (
            Template(file_context_path=str(ctx))
            .from_template("ci")
            .apt_install(APT_PACKAGES)
            .run_cmd(install_tools(p), user="root")
            .run_cmd(pull_images(p), user="root")
            .run_cmd(xwin_download(p), user="user")
            .copy(["src.pack"], "/tmp/stencil-src/", user="user")
            .run_cmd(unpack(sha), user="user")
            .run_cmd(install_rust(), user="user")
            .run_cmd(cross_tools(p), user="user")
        )
    else:
        template = Template().from_template(parent)
    return (
        template.run_cmd(prebuild(p, sha, stage_minutes), user="user")
        .run_cmd(status(uuid.uuid4().hex), user="user")
        .set_start_cmd(*START_CMD)
    )


def make_final(p: Pins, parent: str):
    from e2b import Template

    return Template().from_template(parent).run_cmd(runner_env(p), user="user").set_start_cmd(*START_CMD)


def build(template, name: str, tags: list[str], skip_cache: bool, on_line=None):
    """Template.build at the template's size, echoing the build log."""
    from e2b import Template

    def log(entry) -> None:
        print(entry, flush=True)
        if on_line:
            on_line(entry.message)

    return Template.build(
        template,
        name,
        tags=tags,
        cpu_count=CPU_COUNT,
        memory_mb=MEMORY_MB,
        skip_cache=skip_cache,
        on_build_logs=log,
    )


def template_tags() -> list:
    """stencil-ci's tags (none for a missing template)."""
    from e2b import Template
    from e2b.exceptions import TemplateException

    try:
        return Template.get_tags(NAME)
    except TemplateException as e:
        if "404" in str(e):
            return []
        raise


@dataclass
class Parent:
    """The `default` build an incremental build forks, as its tags describe it."""

    tag: str  # a tag naming the build alone, for `from_template`
    build_id: str
    sha: str
    depth: int  # incremental builds since the chain's full one
    root: datetime  # when the chain's full build ran
    recipe: str | None  # its base layers' hash; None for a build before chain tags


@dataclass
class Plan:
    parent: Parent | None  # None: a full build
    reason: str
    depth: int
    root: datetime
    recipe: str

    def chain_tag(self, sha: str) -> str:
        return f"chain-{sha[:12]}-{self.depth}-{self.root.strftime(ROOT_FORMAT)}-{self.recipe}"


def resolve(short: str) -> str:
    try:
        return git("rev-parse", "--verify", "--quiet", f"{short}^{{commit}}").strip()
    except subprocess.CalledProcessError:
        sys.exit(
            f"stencil_ci_template.py: `default`'s commit {short} is not in the local clone: "
            "fetch it (git fetch origin) or build with --full"
        )


def find_parent(tags: list) -> Parent | str:
    """The build `default` names, or why there is none to build from."""
    default = next((t for t in tags if t.tag == "default"), None)
    if default is None:
        return f"{NAME} has no `default` build"
    own = [t for t in tags if t.build_id == default.build_id]
    for t in own:
        if found := CHAIN_TAG.fullmatch(t.tag):
            root = datetime.strptime(found[3], ROOT_FORMAT).replace(tzinfo=timezone.utc)
            return Parent(t.tag, t.build_id, resolve(found[1]), int(found[2]), root, found[4])
    for t in own:
        if found := SHA_TAG.fullmatch(t.tag):
            root = t.created_at if t.created_at.tzinfo else t.created_at.replace(tzinfo=timezone.utc)
            return Parent(t.tag, t.build_id, resolve(found[1]), 0, root, None)
    return f"`default` (build {default.build_id}) has no chain-… or stencil-<sha12> tag naming its commit"


def external_packages(sha: str) -> set[tuple[str, str]]:
    """Cargo.lock's (name, version) of every package with a source (not a
    workspace member, whose version a release bumps)."""
    lock = git("show", f"{sha}:Cargo.lock")
    found = set()
    for entry in lock.split("[[package]]")[1:]:
        name = re.search(r'^name = "([^"]+)"', entry, re.M)
        version = re.search(r'^version = "([^"]+)"', entry, re.M)
        if name and version and re.search(r"^source = ", entry, re.M):
            found.add((name[1], version[1]))
    return found


def choose(full: bool, p: Pins, sha: str, tags: list) -> Plan:
    """Incremental from `default`, or full and why (see the module docstring)."""
    now = datetime.now(timezone.utc)
    own = recipe(p, sha)

    def flat(reason: str) -> Plan:
        return Plan(None, reason, 0, now, own)

    if full:
        return flat("--full")
    parent = find_parent(tags)
    if isinstance(parent, str):
        return flat(parent)
    if parent.sha == sha:
        print(f"{NAME}:default ({parent.tag}) already holds {sha}; --full rebuilds it", flush=True)
        sys.exit(0)
    age = now - parent.root
    if age >= timedelta(days=MAX_CHAIN_DAYS):
        return flat(f"flattening: the chain's full build is {age.days} days old (limit {MAX_CHAIN_DAYS})")
    if git("show", f"{parent.sha}:rust-toolchain.toml") != git("show", f"{sha}:rust-toolchain.toml"):
        return flat("rust-toolchain.toml changed since `default`")
    theirs = parent.recipe
    if theirs is None:
        try:
            theirs = recipe(Pins(parent.sha), parent.sha)
        except PinError as e:
            return flat(f"`default`'s commit lacks a pin: {e}")
    if theirs != own:
        return flat(
            "a base layer changed since `default` (a pin in package-tern.sh, package-tern-setup.sh "
            "or tern.yml, or this script's packages, targets or tools)"
        )
    old, new = external_packages(parent.sha), external_packages(sha)
    churn = len(new - old) / max(len(new), 1)
    if churn > LOCK_CHURN:
        return flat(f"{churn:.0%} of Cargo.lock's external packages changed since `default` (limit {LOCK_CHURN:.0%})")
    reason = f"from `default` ({churn:.0%} of Cargo.lock's external packages changed)"
    return Plan(parent, reason, parent.depth + 1, parent.root, own)


def describe(plan: Plan, sha: str, objects: list[bytes], stages: str, tags: list[str]) -> None:
    print(f"commit: {sha}", flush=True)
    if plan.parent is None:
        print(f"mode: full, from `ci`: {plan.reason}", flush=True)
    else:
        base = plan.parent
        print(
            f"mode: incremental build {plan.depth} on the full build of {plan.root:%Y-%m-%d %H:%M} UTC, {plan.reason}",
            flush=True,
        )
        print(f"parent: {NAME}:{base.tag} (build {base.build_id}), commit {base.sha}", flush=True)
        commits = git("rev-list", "--count", f"{base.sha}..{sha}").strip()
        files = len(git("diff", "--name-only", base.sha, sha).splitlines())
        diverged = subprocess.run(["git", "-C", str(ROOT), "merge-base", "--is-ancestor", base.sha, sha]).returncode
        print(
            f"range: {base.sha[:12]}..{sha[:12]}: {commits} commits, {files} files changed, "
            f"{len(objects)} objects shipped" + (" (not a descendant of the parent's commit)" if diverged else ""),
            flush=True,
        )
    print(f"stages: {stages}; then {NAME} tagged {', '.join(tags)}", flush=True)


def main() -> int:
    parser = argparse.ArgumentParser(
        description=__doc__.splitlines()[0],
        formatter_class=argparse.RawDescriptionHelpFormatter,
        epilog=f"""modes:
  incremental (default)  fork the build `default` names, move its checkout to
                         --ref and rerun the pre-builds (cargo rebuilds what
                         changed); built full instead when `default` is
                         missing or names no commit, the toolchain or a base
                         layer (apt packages, pinned downloads, Rust targets)
                         changed, over {LOCK_CHURN:.0%} of Cargo.lock's external
                         packages changed, or to flatten the chain: its full
                         build is {MAX_CHAIN_DAYS} days old
  full (--full)          bake everything from vmon's `ci` template
  --plan                 print the mode, the parent build and commit and the
                         commit range, and build nothing""",
    )
    parser.add_argument("--ref", default="main", help="local branch, tag, or commit to warm from (default: main)")
    parser.add_argument("--full", action="store_true", help="build from `ci` even when `default` could be the parent")
    parser.add_argument(
        "--plan", "--dry-run", action="store_true", help="print the chosen mode, parent and range; build nothing"
    )
    parser.add_argument("--skip-cache", action="store_true", help="rebuild every layer")
    parser.add_argument(
        "--tag",
        metavar="NAME",
        help="tag the build NAME (and its chain-… tag) only, leaving `default` and the stencil-<sha12> tag "
        f"alone; jobs pick it with `runs-on: vmon-xlarge/from={NAME}:NAME`",
    )
    parser.add_argument(
        "--stage-minutes",
        type=int,
        default=20,
        metavar="N",
        help="start no further pre-build after N minutes of a stage's pre-build step (default: 20; "
        "vmon cancels a build after 60)",
    )
    parser.add_argument(
        "--resume-stage",
        type=int,
        default=0,
        metavar="N",
        help="continue a staged build of the same --ref, --tag and mode from its ready stage N",
    )
    args = parser.parse_args()
    if args.tag is not None and (args.tag == "default" or not re.fullmatch(r"[a-z0-9_.-]+", args.tag)):
        sys.exit(f"stencil_ci_template.py: --tag {args.tag!r}: a tag matches [a-z0-9_.-]+ and is not `default`")

    for var in ("E2B_API_URL", "E2B_API_KEY"):
        if not os.environ.get(var):
            sys.exit(f"stencil_ci_template.py: set {var} (vmon API URL / API key of the `github-ci` team)")

    sha = git("rev-parse", "--verify", f"{args.ref}^{{commit}}").strip()
    try:
        p = Pins(sha)
    except PinError as e:
        sys.exit(f"stencil_ci_template.py: {sha}: {e}")
    existing = template_tags()
    plan = choose(args.full, p, sha, existing)
    if args.tag is None:
        stage_tag = f"stencil-{sha[:12]}"
        tags = ["default", stage_tag, plan.chain_tag(sha)]
    else:
        # A reference without a tag resolves `default`, else the newest ready
        # build: this one, had stencil-ci no `default`.
        if not any(t.tag == "default" for t in existing):
            sys.exit(
                f"stencil_ci_template.py: {NAME} has no `default` tag, so a --tag build would become what "
                f"`from={NAME}` resolves; build it without --tag first or point `default` at a build"
            )
        stage_tag = args.tag
        tags = [args.tag, plan.chain_tag(sha)]
    # Full and incremental stages of one commit apart, for --resume-stage.
    stage_prefix = f"{stage_tag}-" if plan.parent is None else f"{stage_tag}-i"
    objects = src_objects(sha, plan.parent.sha if plan.parent else None)
    describe(plan, sha, objects, f"{STAGE_NAME}:{stage_prefix}{args.resume_stage + 1}…", tags)
    if args.plan:
        return 0

    prebuilt: dict[str, int] = {}
    pending: list[list[str]] = []

    def on_line(message: str) -> None:
        if found := PREBUILT_LINE.search(message):
            prebuilt[found[1]] = int(found[2])
        elif found := PENDING_LINE.search(message):
            pending.append(found[1].split())

    started = time.monotonic()
    parent = f"{STAGE_NAME}:{stage_prefix}{args.resume_stage}" if args.resume_stage else None
    origin = "ci" if plan.parent is None else f"{NAME}:{plan.parent.tag}"
    with tempfile.TemporaryDirectory(prefix="stencil-ci-") as tmp:
        ctx = Path(tmp)
        if parent is None:
            pack(objects, ctx)
        for stage in range(args.resume_stage + 1, len(PREBUILDS) + 1):
            name = f"{STAGE_NAME}:{stage_prefix}{stage}"
            before = len(prebuilt)
            pending.clear()
            print(f"building {name} from {sha} ({parent or origin})", flush=True)
            build(make_stage(p, sha, ctx, parent, plan.parent, args.stage_minutes), name, [], args.skip_cache, on_line)
            if not pending:
                sys.exit(f"stencil_ci_template.py: {name} reported no pending pre-builds")
            parent = name
            if not pending[-1]:
                break
            if len(prebuilt) == before:
                sys.exit(f"stencil_ci_template.py: {name} pre-built nothing; pending: {' '.join(pending[-1])}")
        else:
            sys.exit(f"stencil_ci_template.py: pre-builds still pending: {' '.join(pending[-1])}")
    print(f"building {NAME} from {parent} (tags: {', '.join(tags)})", flush=True)
    info = build(make_final(p, parent), NAME, tags, args.skip_cache)
    print("pre-builds (seconds; the glibc leg's beside the others):", flush=True)
    for name in PREBUILDS:
        print(f"  {name}: {prebuilt.get(name, '?')}", flush=True)
    print(
        f"{NAME} ready in {time.monotonic() - started:.0f}s: template {info.template_id}, "
        f"build {info.build_id}, tags {', '.join(tags)}; "
        f"runs-on: vmon-xlarge/from={NAME}" + (f":{args.tag}" if args.tag else ""),
        flush=True,
    )
    return 0


if __name__ == "__main__":
    sys.exit(main())

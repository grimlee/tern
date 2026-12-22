#!/usr/bin/env bash
# Builds Tern for one build.stencil.so target on a Linux host and packages it.
#
#   tools/build/package-tern.sh TARGET VERSION OUT_DIR
#
#   tools/build/package-tern.sh macos-arm64 0.1.0 dist
#
# TARGET is one of macos-arm64, macos-x86_64, linux-x86_64, linux-arm64,
# linux-musl-x86_64, linux-musl-arm64, windows-x86_64, windows-arm64,
# android-arm64, android-x86_64. The host is Linux of either arch for macOS,
# Windows, linux-arm64 and musl targets, which are cross-compiled, x86_64
# Linux for linux-x86_64, and x86_64 Linux or macOS for Android:
#   macOS    clang and LLVM's ld64.lld link against the macOS SDK (pinned
#            below); a host build of Tern packages the executable, and the
#            menu bar icon's (tern-tray) as its helper app Tern Tray.app
#            (`tern bundle --exe --helper`), rcodesign signs and notarizes, and
#            libdmg-hfsplus's hfsplus and dmg (built from the pinned commit)
#            with hfsprogs' mkfs.hfsplus write the disk image
#   Windows  cargo-xwin, which fetches the MSVC CRT and Windows SDK and
#            compiles with clang-cl, links with lld-link and compiles the
#            icon resource with llvm-rc; the MSVC STL it fetches, which
#            Luau (mlua-sys) compiles against, needs Clang 19 or newer
#   glibc    against AlmaLinux 8's, so the binary needs no glibc newer than
#            its 2.28 (RHEL, Oracle and Rocky Linux 8, Debian 10 and later).
#            x86_64: off AlmaLinux the script reruns itself in an almalinux:8
#            container (Docker required), with its Cargo target under
#            target/almalinux. arm64: cross-compiled as musl is, against
#            AlmaLinux's packages, which dnf installs
#   musl     clang and LLVM's lld against Alpine's musl, libstdc++ and libgcc
#            for the target's arch, linked dynamically so Wayland, xkbcommon
#            and Vulkan can be dlopened; apk installs the packages (checked
#            against Alpine's signing keys) once under target/cross, in an
#            alpine container (Docker required)
#   Android  tools/android/build.sh with the NDK's clang, against the
#            Android SDK packages (pinned below) that the pinned command-line
#            tools' sdkmanager installs; a JDK 17 or newer runs them
# Pinned downloads (SDK, cargo-xwin, rcodesign, ConPTY, Android command-line
# tools) are SHA-256 checked; the tools are kept under target/cross. The host
# provides curl, git, zip, unzip, clang, lld and llvm (ld64.lld, lld-link,
# llvm-ar, llvm-rc on PATH or in llvm-config's bindir; Android needs none of
# the LLVM tools), cmake for desktop targets (wasmtime-c-api-impl's build
# script; the glibc container installs its own), and for macOS targets zlib
# and bzip2 headers and mkfs.hfsplus (Ubuntu: clang lld llvm cmake zlib1g-dev
# libbz2-dev hfsprogs zip unzip); linux-x86_64 uses its container's objcopy,
# the other Linux legs llvm-objcopy.
# Every package carries LICENSE and THIRD-PARTY-NOTICES.txt; the script fails
# before building when either is missing. They sit in Tern.app's
# Contents/Resources (so the signature seals them), beside the executable in
# the tern/ folder of the Linux and Windows packages, and in the APK's
# assets/ (tools/android/build.sh).
# It writes into OUT_DIR, printing each file's path on a line of its own:
#   macOS    Tern-VERSION-TARGET.zip: Tern.app, signed (below), zipped, what
#            installed Terns update from; Tern-VERSION-TARGET.dmg: the disk
#            image people install from (Tern.app beside an Applications link
#            to drag it onto); Tern-VERSION-TARGET-symbols.zip: tern.dSYM
#            and tern-tray.dSYM
#   Linux    Tern-VERSION-TARGET.tar.gz: tern/tern and the notices,
#            tarred. Browser blocks need a web engine the binary loads at
#            run time when installed
#            (optional; it starts without): WPE WebKit 2.0, 2.54 or later
#            on its own (Arch wpewebkit), older with WPEBackend-fdo
#            (Debian/Ubuntu libwpewebkit-2.0-1 libwpebackend-fdo-1.0-1,
#            Fedora wpewebkit wpebackend-fdo), else WebKitGTK 4.1
#            (libwebkit2gtk-4.1-0, webkit2gtk-4.1, Nix webkitgtk_4_1);
#            Tern-VERSION-TARGET-symbols.tar.gz: tern/tern.debug
#   Windows  Tern-VERSION-TARGET.zip: tern/tern.exe (GUI subsystem: no
#            console window), tern/tern.com (tern-console, the
#            console launcher a typed `tern` runs), tern/conpty.dll and
#            tern/OpenConsole.exe (the pinned NuGet ConPTY, below) and the
#            notices, zipped (its installer is package-tern-setup.sh's). For
#            release signing, TERN_WINDOWS_PAYLOAD_DIR names a new directory
#            in which to leave those files instead of writing the ZIP;
#            Tern-VERSION-TARGET-symbols.zip: tern/tern.pdb and
#            tern/tern_console.pdb (tern.com's)
#   Android  Tern-VERSION-TARGET.apk: what people install (Android Tern never
#            updates itself, so there is no archive);
#            Tern-VERSION-TARGET-symbols.tar.gz: ABI/libtern.so (arm64-v8a
#            or x86_64)
#            unstripped, which ndk-stack and llvm-symbolizer read
# The fonts are compiled into the executable (stencil-kit), so the build needs
# stencil-theme-geist's and stencil-fonts-symbols's fonts/ and the packages carry none.
#
# Application symbol tables and debug info stay out of the packages;
# runtime imports/exports and diagnostic strings may still name code.
# macOS also suppresses all dyld exports at link time and checks the export
# tries before signing: stripping the ordinary symbol table does not erase
# them.
# The line tables the ci profile builds (Cargo.toml) go to the -symbols
# archive, which CI keeps on build.stencil.so for admins
# (the platform repo's apps/build/README.md): on macOS rustc runs dsymutil (LLVM's) before it
# strips, on Linux objcopy moves them to tern.debug, which the stripped
# binary names in its .gnu_debuglink, on Windows lld-link writes the .pdb the
# executable names. Unpacked over the package's tern/ folder (Linux,
# Windows), debuggers and Rust backtraces find them; LLDB finds a dSYM by its
# UUID anywhere Spotlight looks. A panic's log entry (stencil-trace's log;
# crash.log on Windows) names the executable's image base BASE and each
# frame's address ADDR, a return address, so resolve ADDR-1 with LLVM's
# symbolizer, which demangles Rust names and expands inlined frames:
#   llvm-symbolizer --obj=FILE --adjust-vma=$((BASE - LINKED)) ADDR-1…
# FILE and LINKED, the address the image was linked at, are on macOS
# tern.dSYM/Contents/Resources/DWARF/tern (tern-tray.dSYM's tern-tray for
# Tern Tray) and 0x100000000 (0 from 0.9.17 to 0.9.23, whose tern.dSYM is
# libtern.dylib's, the image a report names), on Linux
# tern/tern.debug and 0, on Windows tern/tern.exe (its .pdb beside it;
# tern.com likewise) and 0x140000000.
#
# Windows' own ConPTY (conhost) re-renders a program's output and drops the
# APC strings Tern's surface protocol travels in; the ConPTY Windows Terminal
# ships passes them through. It comes from NuGet (Microsoft.Windows.Console.ConPTY):
# conpty.dll beside tern.exe, which panes load in preference to the system's
# (lib/term/src/pty/conpty.rs), and OpenConsole.exe beside the dll, which
# the dll starts.
#
# The binary carries VERSION as $TERN_VERSION: the release Preferences, the
# update toast and TERM_PROGRAM_VERSION name (app/tern/src/lib.rs).
#
# The binary carries the commit it was built from ($TERN_BUILD_COMMIT, else
# $GITHUB_SHA in CI): Tern updates itself to the newest build.stencil.so
# build of another commit (app/tern/src/update.rs). Unset outside CI, the
# package never updates itself.
#
# The web client (app/tern-web) is neither packaged nor built in: CI
# publishes it beside the packages on build.stencil.so, and a shipped
# `tern web serve` takes its JS glue and the wasm's digest from the build's
# signed manifest there (app/tern/src/daemon/web.rs), so packaging never
# waits for the web client's build.
#
# macOS signing: with $MACOS_SIGN_P12 (a Developer ID Application identity
# exported as PKCS #12, its password in $MACOS_SIGN_P12_PASSWORD) the bundle
# is signed with the hardened runtime and a secure timestamp, and with
# $APPLE_API_KEY_PATH, $APPLE_API_KEY_ID and $APPLE_API_ISSUER_ID (an App
# Store Connect API key) notarized and stapled; the disk image is signed,
# notarized and stapled likewise. Without an identity the bundle is ad-hoc
# signed: it runs, but Gatekeeper and the keychain know it by its hash
# alone, so each build is a stranger to the last.
#
# Android signing: with $TERN_ANDROID_KEYSTORE and its password in
# $TERN_ANDROID_KEYSTORE_PASSWORD (Tern's release key, tools/android/build.sh)
# the APK is signed with it. Without, it is signed with this host's debug key,
# and Android refuses it as an update to an install signed with any other.
set -euo pipefail

if (($# != 3)); then
	echo "usage: $0 TARGET VERSION OUT_DIR" >&2
	exit 2
fi
target=$1
version=$2
root=$(cd "$(dirname "$0")/../.." && pwd)
mkdir -p "$3"
out=$(cd "$3" && pwd)

if [[ $(uname -s) != Linux && $target != android-* ]]; then
	echo "$0: builds $target on Linux hosts only" >&2
	exit 2
fi
case $target in
android-arm64) triple=aarch64-linux-android abi=arm64-v8a ;;
android-x86_64) triple=x86_64-linux-android abi=x86_64 ;;
macos-arm64) triple=aarch64-apple-darwin ;;
macos-x86_64) triple=x86_64-apple-darwin ;;
linux-x86_64) triple=x86_64-unknown-linux-gnu ;;
linux-arm64) triple=aarch64-unknown-linux-gnu ;;
linux-musl-x86_64) triple=x86_64-unknown-linux-musl ;;
linux-musl-arm64) triple=aarch64-unknown-linux-musl ;;
windows-x86_64) triple=x86_64-pc-windows-msvc ;;
windows-arm64) triple=aarch64-pc-windows-msvc ;;
*)
	echo "$0: unknown target $target" >&2
	exit 2
	;;
esac
name=Tern-$version-$target
notices=(LICENSE THIRD-PARTY-NOTICES.txt)
for file in "${notices[@]}"; do
	if [[ ! -f $root/$file ]]; then
		echo "$0: $root/$file is missing: every package carries it" >&2
		exit 1
	fi
done
export TERN_BUILD_COMMIT=${TERN_BUILD_COMMIT:-${GITHUB_SHA:-}}
export TERN_VERSION=$version
# No incremental state: CI restores its target directory from a cache rather
# than editing in place, so incremental would only add to the cache.
# .cargo/config.toml turns it on for every profile; the variable outranks it.
export CARGO_INCREMENTAL=0

# Reruns this script in a container of image $1 (the host's arch), after
# the shell command $3 installs the build tools, with its Cargo target
# directory under target/$2, and prints the package's path. Cargo's home
# (registry, git checkouts) sits beside the target directory so one cache
# of target/$2 keeps both.
in_container() {
	docker run --rm -v "$root:/src" -v "$out:/out" -w /src -e CARGO_TARGET_DIR="/src/target/$2" \
		-e CARGO_HOME="/src/target/$2/cargo" -e TERN_BUILD_COMMIT -e CI \
		"$1" sh -euc "$3"'
			curl -sSf https://sh.rustup.rs | sh -s -- -y -q --profile minimal --default-toolchain none
			. "$CARGO_HOME/env"
			rustup toolchain install
			tools/build/package-tern.sh "$@" >/dev/null' sh "$target" "$version" /out >&2
	echo "$out/$name.tar.gz"
	echo "$out/$name-symbols.tar.gz"
	exit
}

case $target in
linux-x86_64)
	if [[ ! -e /etc/almalinux-release ]]; then
		# cmake: tree-sitter's wasm feature builds wasmtime-c-api-impl, whose
		# build script runs it.
		in_container almalinux:8 almalinux 'dnf install -qy gcc gcc-c++ cmake git tar gzip >/dev/null'
	fi
	;;
esac

cd "$root"
target_dir=${CARGO_TARGET_DIR:-target}
tools=$root/target/cross
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
command -v llvm-config >/dev/null && PATH=$PATH:$(llvm-config --bindir)
host_arch=$(uname -m)

# Downloads $1 to $2 and checks that its SHA-256 is $3.
fetch() {
	local sum
	curl -fsSL --retry 3 -o "$2" "$1"
	sum=$(sha256sum "$2" | cut -d ' ' -f 1)
	if [[ $sum != "$3" ]]; then
		echo "$0: $1 has SHA-256 $sum, not $3" >&2
		exit 1
	fi
}

# Unpacks the musl build of a pinned tool for the host's arch into $tools/$1
# (named and versioned) once: $2 the release URL with ARCH for the arch,
# $3 and $4 the archive's SHA-256 on x86_64 and aarch64 hosts, $5 the
# leading directories to strip (default 0). Prints the tool's directory.
tool() {
	local dir=$tools/$1 sum
	if [[ ! -d $dir ]]; then
		case $host_arch in
		x86_64) sum=$3 ;;
		aarch64) sum=$4 ;;
		*)
			echo "$0: no $1 for $host_arch hosts" >&2
			exit 1
			;;
		esac
		fetch "${2//ARCH/$host_arch}" "$stage/$1.tar.gz" "$sum"
		mkdir -p "$dir.part"
		tar -xzf "$stage/$1.tar.gz" -C "$dir.part" --strip-components="${5:-0}"
		mv "$dir.part" "$dir"
	fi
	echo "$dir"
}

case $target in
android-*)
	# The SDK packages tools/android/build.sh takes, installed once under
	# target/cross by sdkmanager, which checks each against Google's
	# repository; the NDK is named, not the newest of $ANDROID_HOME/ndk.
	sdk=$tools/android-sdk
	ndk=27.1.12297006
	sdk_packages=('platforms;android-36' 'build-tools;35.0.0' "ndk;$ndk")
	if [[ ! -f $sdk/.installed || $(<"$sdk/.installed") != "${sdk_packages[*]}" ]]; then
		case $(uname -s)-$host_arch in
		Linux-x86_64)
			cmdline=commandlinetools-linux-16111833_latest.zip
			sum=0877a1d048fe4a24efe2eff536ca4223f7adeb58648bb81909d33c446918cfa8
			;;
		Darwin-arm64)
			cmdline=commandlinetools-mac_arm64-16111833_latest.zip
			sum=58da8f215781cc0208743e88b65ae259780c55e7eb40e50373d377cf369232d6
			;;
		*)
			echo "$0: no Android NDK for $(uname -s) $host_arch hosts" >&2
			exit 1
			;;
		esac
		fetch "https://dl.google.com/android/repository/$cmdline" "$stage/cmdline-tools.zip" "$sum"
		unzip -q "$stage/cmdline-tools.zip" -d "$stage"
		rm -rf "$sdk/cmdline-tools"
		mkdir -p "$sdk/cmdline-tools"
		mv "$stage/cmdline-tools" "$sdk/cmdline-tools/latest"
		"$sdk/cmdline-tools/latest/bin/sdkmanager" --sdk_root="$sdk" --install "${sdk_packages[@]}" \
			</dev/null >&2
		echo "${sdk_packages[*]}" >"$sdk/.installed"
	fi
	export ANDROID_HOME=$sdk ANDROID_NDK_HOME=$sdk/ndk/$ndk
	unset ANDROID_SDK_ROOT
	bash tools/android/test-input.sh "$sdk/platforms/android-36/android.jar" >&2
	bash tools/android/test-push.sh >&2
	# Without Luau's native code generator: it calls compiler-rt's
	# __clear_cache, which rustc's link leaves out, so the library would
	# fail to load.
	tools/android/build.sh --profile ci --target "$triple" -- --no-default-features --features devtools --locked >&2
	artifact=$out/$name.apk
	symbols=$out/$name-symbols.tar.gz
	cp target/android/Tern.apk "$artifact"
	mkdir -p "$stage/symbols/$abi"
	cp "target/$triple/ci/libtern.so" "$stage/symbols/$abi/libtern.so"
	tar -C "$stage/symbols" -czf "$symbols" "$abi"
	echo "$artifact"
	echo "$symbols"
	exit
	;;
esac

rustup target add "$triple" >&2
# What cargo builds: the `tern` executable, and the target's others below.
products=(-p tern --bin tern)
case $target in
macos-*)
	products+=(-p tern-tray --bin tern-tray)
	# Xcode 16.4's SDK, what the macOS runners linked against before.
	# A runner image may carry it unpacked as $TERN_MACOS_SDK (the vmon
	# `stencil-ci` template, tools/ci/vmon/stencil_ci_template.py), taken
	# only when it is this version.
	sdk_version=15.5
	sdk=$stage/MacOSX$sdk_version.sdk
	if [[ ${TERN_MACOS_SDK:-} == */MacOSX$sdk_version.sdk && -d $TERN_MACOS_SDK ]]; then
		sdk=$TERN_MACOS_SDK
	else
		fetch "https://github.com/joseluisq/macosx-sdks/releases/download/$sdk_version/MacOSX$sdk_version.sdk.tar.xz" \
			"$stage/sdk.tar.xz" c15cf0f3f17d714d1aa5a642da8e118db53d79429eb015771ba816aa7c6c1cbd
		tar -xJf "$stage/sdk.tar.xz" -C "$stage"
		rm "$stage/sdk.tar.xz"
	fi
	# Clang drives LLVM's ld64.lld: the target names the platform and the
	# linker version makes clang pass the `-platform_version` ld64.lld
	# requires. The C compiler (ring) and the linker find the SDK through
	# SDKROOT. RUSTFLAGS replaces .cargo/config.toml's macOS linker flags.
	# rustc writes each executable's line tables to its dSYM with dsymutil
	# (LLVM's), then strips it. Suppress dyld exports at link time too:
	# stripping the symbol table leaves the export trie intact. Only for
	# Tern's executables (TERN_NO_EXPORTS, app/tern/build.rs): in
	# RUSTFLAGS it reached every link, and ld64.lld refuses it beside the
	# export list rustc gives a dependency's cdylib (sevenz-rust2 builds one).
	env=${triple//-/_}
	declare -x "CARGO_TARGET_${env^^}_LINKER=clang" "CC_$env=clang" "CXX_$env=clang++" "AR_$env=llvm-ar"
	linker=(--target="$triple" -mlinker-version=907 --ld-path="$(command -v ld64.lld)")
	cross=(env SDKROOT="$sdk" RUSTFLAGS="${linker[*]/#/-Clink-arg=}"
		TERN_NO_EXPORTS=1 CARGO_PROFILE_CI_SPLIT_DEBUGINFO=packed CARGO_PROFILE_CI_STRIP=symbols)
	build=(cargo build)
	;;
windows-*)
	products+=(-p tern-console --bin tern-console)
	xwin=$(tool cargo-xwin-0.23.1 \
		https://github.com/rust-cross/cargo-xwin/releases/download/v0.23.1/cargo-xwin-v0.23.1.ARCH-unknown-linux-musl.tar.gz \
		c492c6dfb7e5ac0eee586b796e0fc950ba13077e7f0bbb046f445d71790d5360 \
		dc0a0fb28fdd90405f69e7365bce91d2504ea7491eb4d79d5655ffa106358925)
	# ring compiles for aarch64 Windows with `clang` by name (clang-cl cannot
	# assemble its .S files), handing it cargo-xwin's clang-cl flags. This
	# `clang`, first on PATH, turns their MSVC include directories
	# (`/imsvc DIR`) into GNU ones searched as late (`-idirafter DIR`) and
	# drops the DWARF ring asks for, which lld-link would keep in the
	# executable. cargo-xwin links its clang-cl to it too (so it stays where
	# the link points between runs): run by that name it is clang-cl.
	mkdir -p "$tools/clang"
	cat >"$tools/clang/clang" <<-EOF
		#!/usr/bin/env bash
		clang=$(command -v clang)
		[[ \${0##*/} == clang-cl ]] && exec -a clang-cl "\$clang" "\$@"
		args=()
		while ((\$#)); do
		 	case \$1 in
		 	/imsvc) args+=(-idirafter "\$2") && shift ;;
		 	*) args+=("\$1") ;;
		 	esac
		 	shift
		done
		exec "\$clang" "\${args[@]}" -g0
	EOF
	chmod +x "$tools/clang/clang"
	cross=(env PATH="$tools/clang:$xwin:$PATH")
	build=(cargo xwin build)
	;;
linux-arm64 | linux-musl-*)
	# The sysroot: AlmaLinux's or Alpine's headers and libraries (libc,
	# libstdc++ for Luau, libgcc and GCC's crt files) for the target's arch,
	# which the package manager in a container of the host's arch installs,
	# running none of the packages' scripts; only what clang reads is kept.
	arch=${triple%%-*}
	rustflags=-Cforce-frame-pointers=yes
	case $target in
	linux-arm64)
		image=almalinux:8
		# The links of `filesystem`, whose script would make them.
		# shellcheck disable=SC2016
		install='
			mkdir -p /sysroot/usr/lib /sysroot/usr/lib64 "$2/usr/lib"
			ln -s usr/lib /sysroot/lib
			ln -s usr/lib64 /sysroot/lib64
			dnf install -qy --forcearch "$1" --installroot /sysroot --releasever 8 \
				--setopt=reposdir=/etc/yum.repos.d --setopt=install_weak_deps=False \
				--setopt=tsflags=noscripts gcc-c++
			cp -a /sysroot/lib /sysroot/lib64 "$2/"
			cp -a /sysroot/usr/include /sysroot/usr/lib64 "$2/usr/"
			cp -a /sysroot/usr/lib/gcc /sysroot/usr/lib/ld-linux-* "$2/usr/lib/"'
		;;
	*)
		image=alpine:3.22
		# shellcheck disable=SC2016
		install='
			apk add -q --root /sysroot --initdb --arch "$1" --keys-dir "/usr/share/apk/keys/$1" \
				--repositories-file /etc/apk/repositories --no-scripts --no-cache \
				gcc libstdc++-dev linux-headers musl-dev
			mkdir -p "$2/usr"
			cp -a /sysroot/lib "$2/"
			cp -a /sysroot/usr/include /sysroot/usr/lib "$2/usr/"'
		# rustc then links musl dynamically, as Alpine's own toolchain would.
		rustflags="-Ctarget-feature=-crt-static $rustflags"
		;;
	esac
	sysroot=$tools/${image/:/-}-$arch
	if [[ ! -d $sysroot ]]; then
		mkdir -p "$tools"
		docker run --rm -v "$tools:/cross" "$image" sh -euc 'rm -rf "$2"'"$install"'
			chown -R "$3" "$2"' sh "$arch" "/cross/${sysroot##*/}.part" "$(id -u):$(id -g)" >&2
		mv "$sysroot.part" "$sysroot"
	fi
	# Clang compiles (cc-rs) and links (rustc) against the sysroot, through
	# its GCC for the C++ headers, crt files and libgcc. RUSTFLAGS replaces
	# .cargo/config.toml's, so it keeps Linux's frame pointers too (profiles'
	# stack samples walk them).
	clang=(--target="$triple" --sysroot="$sysroot" --gcc-install-dir="$(echo "$sysroot"/usr/lib/gcc/*/*)")
	env=${triple//-/_}
	declare -x "CARGO_TARGET_${env^^}_LINKER=clang" "CC_$env=clang" "CXX_$env=clang++" "AR_$env=llvm-ar" \
		"CFLAGS_$env=${clang[*]}" "CXXFLAGS_$env=${clang[*]}"
	cross=(env RUSTFLAGS="$rustflags ${clang[*]/#/-Clink-arg=} -Clink-arg=-fuse-ld=lld")
	build=(cargo build)
	objcopy=llvm-objcopy
	;;
*)
	cross=()
	build=(cargo build)
	objcopy=objcopy
	;;
esac
# A macOS bundle's Info.plist and icon come from this host's own Tern (`tern
# bundle`), which runs once and needs no optimization. Built unoptimized, at
# the lowest priority and in its own target directory (so neither build waits
# on the other's lock), it fills the cores the shipped build leaves idle
# while it compiles and links tern, instead of a second release build
# after it. Both compiling tern at once can exhaust the host's memory:
# the kernel then kills the bundler's compilers first (`choom`, which they
# inherit), and the bundler builds again alone once the shipped build is done.
if [[ $target == macos-* ]]; then
	bundler_dir=$target_dir/bundler
	bundler_build=(cargo build -p tern --bin tern --no-default-features --locked
		--config profile.dev.opt-level=0 --config 'profile.dev.package."*".opt-level=0')
	CARGO_TARGET_DIR=$bundler_dir choom -n 1000 -- nice -n 19 "${bundler_build[@]}" \
		>"$stage/bundler.log" 2>&1 &
	bundler=$!
	trap 'kill "$bundler" 2>/dev/null || true; rm -rf "$stage"' EXIT
fi
# Release builds carry Luau's native code generator for plugins; dev builds
# leave it out (`luau-jit`, app/tern/Cargo.toml). Every `ci` profile build
# leaves out Tern's default features but the devtools (`devtools`): Send to
# cloud (`cloud`) and the Workplane (`workplane`) ship in none.
${cross[@]+"${cross[@]}"} "${build[@]}" "${products[@]}" --no-default-features \
	--features tern/luau-jit,tern/devtools \
	--profile ci --locked --target "$triple" >&2
bin=$target_dir/$triple/ci/tern

# Signs with rcodesign, as the Developer ID identity when one is set (else
# ad hoc); arguments go to `rcodesign sign`.
sign_macos() {
	local identity=()
	if [[ -n ${MACOS_SIGN_P12:-} ]]; then
		(umask 077 && printf '%s' "${MACOS_SIGN_P12_PASSWORD:-}" >"$stage/p12-password")
		identity=(--p12-file "$MACOS_SIGN_P12" --p12-password-file "$stage/p12-password")
	fi
	"$rcodesign" sign ${identity[@]+"${identity[@]}"} "$@" >&2
}

# Notarizes and staples $1 (the bundle or the disk image) when an API key is
# set. Apple's notary requests time out now and then while the submission
# carries on, so a failed submission is retried.
notarize() {
	local attempt
	if [[ -z ${APPLE_API_KEY_ID:-} ]]; then
		echo "$0: APPLE_API_KEY_ID unset: $1 is signed but not notarized" >&2
		return
	fi
	if [[ ! -f $stage/notary.json ]]; then
		"$rcodesign" encode-app-store-connect-api-key -o "$stage/notary.json" \
			"$APPLE_API_ISSUER_ID" "$APPLE_API_KEY_ID" "$APPLE_API_KEY_PATH" >&2
	fi
	for attempt in 1 2 3; do
		"$rcodesign" notary-submit --api-key-file "$stage/notary.json" \
			--max-wait-seconds 1800 --staple "$1" >&2 && return
		echo "$0: notarizing $1 attempt $attempt failed" >&2
		sleep 30
	done
	exit 1
}

# Writes the disk image $2 of the directory $1, volume Tern: an HFS+ volume
# with room for it, filled, an Applications link added, then compressed.
disk_image() {
	local dmg=$tools/libdmg-hfsplus-$libdmg_commit hfs=$stage/image.hfs
	if [[ ! -d $dmg ]]; then
		local src=$stage/libdmg-hfsplus
		git init -q "$src"
		git -C "$src" fetch -q --depth 1 https://github.com/mozilla/libdmg-hfsplus "$libdmg_commit"
		git -C "$src" checkout -q FETCH_HEAD
		cmake -S "$src" -B "$src/out" -DCMAKE_BUILD_TYPE=Release >&2
		cmake --build "$src/out" --target dmg-bin hfsplus -j "$(nproc)" >&2
		mkdir -p "$dmg.part"
		cp "$src/out/dmg/dmg" "$src/out/hfs/hfsplus" "$dmg.part/"
		mv "$dmg.part" "$dmg"
	fi
	dd if=/dev/zero of="$hfs" bs=1M count=$(($(du -sm "$1" | cut -f 1) * 11 / 10 + 8)) status=none
	mkfs.hfsplus -v Tern "$hfs" >&2
	"$dmg/hfsplus" "$hfs" addall "$1" >/dev/null
	"$dmg/hfsplus" "$hfs" symlink /Applications /Applications >/dev/null
	"$dmg/dmg" build "$hfs" "$2" >/dev/null
}

case $target in
macos-*)
	# Both executables ship stripped (CARGO_PROFILE_CI_STRIP; their line
	# tables are in the dSYMs): no symbol defined but the Mach-O header's.
	tray=$(dirname "$bin")/tern-tray
	for exe in "$bin" "$tray"; do
		named=$(llvm-nm --defined-only "$exe" | awk '$3 != "__mh_execute_header"')
		if [[ -n $named ]]; then
			printf '%s\n' "$named" | sed -n 1,20p >&2
			echo "$0: $exe still has symbols" >&2
			exit 1
		fi
		exports=$(llvm-objdump --macho --exports-trie "$exe")
		if [[ $exports =~ (^|$'\n')[[:blank:]]*0x[[:xdigit:]]+[[:blank:]] ]]; then
			printf '%s\n' "$exports" >&2
			echo "$0: $exe still exports symbols" >&2
			exit 1
		fi
	done
	libdmg_commit=ec239599c1f234a4e01ae3fe51214d0c77e5baa3
	rcodesign=$(tool rcodesign-0.29.0 \
		https://github.com/indygreg/apple-platform-rs/releases/download/apple-codesign%2F0.29.0/apple-codesign-0.29.0-ARCH-unknown-linux-musl.tar.gz \
		dbe85cedd8ee4217b64e9a0e4c2aef92ab8bcaaa41f20bde99781ff02e600002 \
		4af92c87ddf52f5f2d1258a3b4e56c7dcb8f1b2468df744976c5f139e031961f 1)/rcodesign
	if ! wait "$bundler" && ! { grep -q SIGKILL "$stage/bundler.log" &&
		CARGO_TARGET_DIR=$bundler_dir "${bundler_build[@]}" >"$stage/bundler.log" 2>&1; }; then
		cat "$stage/bundler.log" >&2
		echo "$0: building the host Tern that writes the bundle failed" >&2
		exit 1
	fi
	tail -n 1 "$stage/bundler.log" >&2
	"$bundler_dir/debug/tern" bundle --exe "$bin" --helper "$tray" \
		--icns app/tern/assets/icon/tern.icns --out "$stage/bundle" --version "$version" >&2
	app=$stage/bundle/Tern.app
	# Before signing: the bundle's seal covers them.
	cp "${notices[@]}" "$app/Contents/Resources/"
	archive=$out/$name.zip
	image=$out/$name.dmg
	symbols=$out/$name-symbols.zip
	rm -f "$archive" "$image" "$symbols"
	# The hardened runtime lets the bundle (the responsible process of every
	# program run in Tern) use the microphone and camera only when entitled.
	entitlements=app/tern/assets/macos-entitlements.plist
	# The helper apps in Contents/Helpers (Tern Tray, the menu bar icon) are
	# signed first, each with the bundle's flags and entitlements: rcodesign
	# scopes those to the main executable, and signing the bundle then keeps
	# a nested bundle's own.
	for target in "$app"/Contents/Helpers/*.app "$app"; do
		[[ -d $target ]] || continue
		if [[ -n ${MACOS_SIGN_P12:-} ]]; then
			sign_macos --code-signature-flags runtime --for-notarization \
				--entitlements-xml-file "$entitlements" "$target"
		else
			sign_macos --entitlements-xml-file "$entitlements" "$target"
		fi
	done
	if [[ -n ${MACOS_SIGN_P12:-} ]]; then
		notarize "$app"
	fi
	# The stapled bundle: installed Terns update from this.
	(cd "$stage/bundle" && zip -qry -X "$archive" Tern.app)
	# The disk image: the bundle and an Applications link to drag it onto.
	mkdir "$stage/image"
	cp -a "$app" "$stage/image/"
	disk_image "$stage/image" "$image"
	if [[ -n ${MACOS_SIGN_P12:-} ]]; then
		sign_macos "$image"
		notarize "$image"
	fi
	# Cargo links each dSYM to rustc's; zip stores what the link points at.
	(cd "$(dirname "$bin")" && zip -qr -X "$symbols" tern.dSYM tern-tray.dSYM)
	echo "$archive"
	echo "$image"
	echo "$symbols"
	exit
	;;
linux-*)
	mkdir -p "$stage/tern" "$stage/symbols/tern"
	cp "${notices[@]}" "$stage/tern/"
	"$objcopy" --only-keep-debug "$bin" "$stage/symbols/tern/tern.debug"
	"$objcopy" --strip-all --add-gnu-debuglink="$stage/symbols/tern/tern.debug" "$bin" "$stage/tern/tern"
	artifact=$out/$name.tar.gz
	symbols=$out/$name-symbols.tar.gz
	tar -C "$stage" -czf "$artifact" tern
	tar -C "$stage/symbols" -czf "$symbols" tern
	;;
windows-*)
	conpty_version=1.24.260710001
	case $target in
	windows-x86_64) conpty_arch=x64 ;;
	windows-arm64) conpty_arch=arm64 ;;
	esac
	nupkg=$stage/conpty.nupkg
	fetch "https://api.nuget.org/v3-flatcontainer/microsoft.windows.console.conpty/$conpty_version/microsoft.windows.console.conpty.$conpty_version.nupkg" \
		"$nupkg" 175640566a3b59c4b132070ee96c2c77e5ab7edd2e92732a5eb3610bbf63d90e
	dll=runtimes/win-$conpty_arch/native/conpty.dll
	console=build/native/runtimes/$conpty_arch/OpenConsole.exe
	unzip -q "$nupkg" "$dll" "$console" -d "$stage/conpty"

	payload=${TERN_WINDOWS_PAYLOAD_DIR:-$stage/tern}
	mkdir "$payload"
	mkdir -p "$stage/symbols/tern"
	cp "$bin.exe" "$payload/tern.exe"
	cp "$(dirname "$bin")/tern-console.exe" "$payload/tern.com"
	cp "$stage/conpty/$dll" "$stage/conpty/$console" "${notices[@]}" "$payload/"
	cp "$(dirname "$bin")"/{tern,tern_console}.pdb "$stage/symbols/tern/"
	if [[ -n ${TERN_WINDOWS_PAYLOAD_DIR:-} ]]; then
		artifact=$payload
	else
		artifact=$out/$name.zip
		rm -f "$artifact"
		(cd "$stage" && zip -qr -X "$artifact" tern)
	fi
	symbols=$out/$name-symbols.zip
	rm -f "$symbols"
	(cd "$stage/symbols" && zip -qr -X "$symbols" tern)
	;;
esac
echo "$artifact"
echo "$symbols"

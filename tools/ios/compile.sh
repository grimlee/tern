#!/usr/bin/env bash
# Compiles Tern for iPhone and iPad on Linux, all but the link, into
# OUT_DIR/Tern-VERSION-ios-objects.tar, which a Mac links and packages:
#
#   tools/ios/compile.sh VERSION OUT_DIR                                    # Linux
#   tools/ios/testflight.sh VERSION OUT_DIR --objects Tern-VERSION-ios-objects.tar  # Mac
#
# The optimized build takes a GitHub Mac over 100 minutes; the link, the Swift
# and the asset catalog, which need Xcode, take it a few.
#
# rustc runs its LTO here and hands the machine code to capture-link.sh in
# place of a linker. The C and C++ the build scripts hold (ring, zstd-sys,
# Luau, ...) compile with clang for iOS against the macOS SDK's headers:
# $SDKROOT, else $TERN_MACOS_SDK (the CI runner image's, what
# package-tern.sh's macOS legs take). Both SDKs ship the same C and C++
# library headers, which tell the platforms apart by the compiler's target;
# the symbols are resolved by the Mac's link, against the iOS SDK.
#
# Needs clang and llvm-ar.
set -euo pipefail

if (($# != 2)); then
	echo "usage: $0 VERSION OUT_DIR" >&2
	exit 2
fi
version=$1
mkdir -p "$2"
out=$(cd "$2" && pwd)
cd "$(dirname "$0")/../.."
source tools/ios/env.sh

sdk=${SDKROOT:-${TERN_MACOS_SDK:-}}
if [[ -z $sdk || ! -d $sdk ]]; then
	echo "$0: set SDKROOT or TERN_MACOS_SDK to a macOS SDK (tools/build/package-tern.sh pins the one CI uses)" >&2
	exit 1
fi

target=aarch64-apple-ios
rustup target add "$target" >&2
export SDKROOT=$sdk IPHONEOS_DEPLOYMENT_TARGET=$ios_target
export CC_aarch64_apple_ios=clang CXX_aarch64_apple_ios=clang++ AR_aarch64_apple_ios=llvm-ar
# cc probes for optional flags with -Werror: clang's warning that the SDK is
# another platform's would fail every probe, and drop the flags.
export CFLAGS_aarch64_apple_ios=-Wno-incompatible-sysroot CXXFLAGS_aarch64_apple_ios=-Wno-incompatible-sysroot
export CARGO_TARGET_AARCH64_APPLE_IOS_LINKER=$PWD/tools/ios/capture-link.sh
export TERN_VERSION=$version TERN_BUILD_COMMIT=${TERN_BUILD_COMMIT:-${GITHUB_SHA:-}}
# As build.sh, whose link the exports argument reaches (app/tern/build.rs).
# The line tables stay in the objects: dsymutil gathers them once linked.
export TERN_NO_EXPORTS=1 CARGO_INCREMENTAL=0 CARGO_PROFILE_CI_SPLIT_DEBUGINFO=unpacked
cargo build -p tern --bin tern --target "$target" --profile ci \
	--no-default-features --features devtools --locked >&2

objects=$out/Tern-$version-ios-objects.tar
tar -C "$(<"${CARGO_TARGET_DIR:-target}/$target/ci/tern")" -cf "$objects" .
echo "$objects"

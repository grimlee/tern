#!/usr/bin/env bash
# Publishes a build of a Stencil product to build.stencil.so from GitHub
# Actions.
#
#   tools/build/upload.sh PRODUCT VERSION FILE:PLATFORM:ARCH[:KIND]...
#
#   tools/build/upload.sh tern 0.1.0 dist/Tern-0.1.0-macos-arm64.zip:macos:arm64 \
#     dist/Tern-0.1.0-macos-arm64.dmg:macos:arm64:installer
#
# Authenticates with the job's GitHub OIDC token (the workflow needs
# `permissions: id-token: write`) for audience $BUILD_AUDIENCE (default
# build.stencil.so), declares the build with each file's name, size and
# sha256, PUTs every file straight to R2 through the presigned URL the service
# returns, then publishes the build. PLATFORM is macos, linux, linux-musl,
# windows, android or web; ARCH is arm64, x86_64, universal or wasm32; KIND is archive
# (the default: the portable package the app updates itself from), installer
# (what people download and run), symbols (the target's debug symbols, for
# admins, kept after the build is gone) or web (a file of the product's web
# client, served to anyone at /web/PRODUCT/VERSION/NAME). $BUILD_URL
# (default https://build.stencil.so) selects the service. $BUILD_NOTES, when
# set, names a Markdown file published as the build's release notes (the
# version's CHANGELOG.md section).
#
# Every build carries its signed manifest, which this adds as two more web
# files, PRODUCT-build-manifest.txt and PRODUCT-build-manifest.txt.sig (the
# format and the keys clients pin: app/tern/src/signed.rs, the scheme of
# omp's packages/coding-agent/src/cli/build-manifest.ts). The manifest names
# the product, the version, the channel (stable), the source
# ($GITHUB_REPOSITORY@$GITHUB_SHA) and every file's sha256, size, target
# (PLATFORM-ARCH) and name, and for each archive (KIND archive) a `tree
# <digest> <PLATFORM-ARCH>` line: the digest of the tree it unpacks to
# (tree-digest.ts), which installed Terns require of a tree patch's result
# before they patch instead of downloading the archive. The signature is
# Stencil Labs, Inc.'s Cloud KMS key's RSA signature over SHA-256 of
# `stencil.build-manifest.v1\n` and the manifest (codesign.ts
# sign-message, with the same OIDC token: Bun is
# needed). Before anything is created the signature is checked with openssl
# against the keys Tern pins (KEYS in signed.rs): a build clients would
# refuse is never published.
set -euo pipefail

if (($# < 3)); then
	echo "usage: $0 PRODUCT VERSION FILE:PLATFORM:ARCH[:KIND]..." >&2
	exit 2
fi
product=$1
version=$2
shift 2
: "${ACTIONS_ID_TOKEN_REQUEST_URL:?not set: run in GitHub Actions with permissions: id-token: write}"
: "${ACTIONS_ID_TOKEN_REQUEST_TOKEN:?not set: run in GitHub Actions with permissions: id-token: write}"
url=${BUILD_URL:-https://build.stencil.so}
audience=${BUILD_AUDIENCE:-build.stencil.so}
here=$(cd "$(dirname "$0")" && pwd)
# Files hashed, digested and uploaded at once: a build is gigabytes.
parallel=8
work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT

# curl with the given arguments: prints the response body, or on an HTTP
# error prints it to stderr and fails.
request() {
	local body
	if ! body=$(curl --fail-with-body --silent --show-error "$@"); then
		printf '%s\n' "$body" >&2
		return 1
	fi
	printf '%s' "$body"
}

token=$(request --header "Authorization: bearer $ACTIONS_ID_TOKEN_REQUEST_TOKEN" \
	"$ACTIONS_ID_TOKEN_REQUEST_URL&audience=$(jq -rn --arg a "$audience" '$a | @uri')")
token=$(jq -r .value <<<"$token")

# Splits FILE:PLATFORM:ARCH[:KIND] into $file, $platform, $arch and $kind,
# from the right, so FILE may hold `:`. A last field naming a kind is KIND
# (no arch is named archive, installer, symbols or web); otherwise KIND is
# archive.
parse() {
	local spec=$1
	kind=${spec##*:}
	case $kind in
	archive | installer | symbols | web) spec=${spec%:*} ;;
	*) kind=archive ;;
	esac
	arch=${spec##*:}
	local rest=${spec%:*}
	platform=${rest##*:}
	file=${rest%:*}
	if [[ $rest == "$spec" || $file == "$rest" || -z $platform || -z $arch || ! -f $file ]]; then
		echo "$0: $1: expected FILE:PLATFORM:ARCH[:KIND] naming an existing file" >&2
		exit 2
	fi
}

# Adds FILE:PLATFORM:ARCH[:KIND] to $files, with the SHA-256 in
# $work/sha256/NAME when hash_files wrote one.
declare_file() {
	parse "$1"
	local name sha256
	name=$(basename "$file")
	size=$(stat -c%s "$file" 2>/dev/null || stat -f%z "$file")
	if [[ -f $work/sha256/$name ]]; then
		sha256=$(<"$work/sha256/$name")
	else
		sha256=$(shasum -a 256 "$file" | cut -d' ' -f1)
	fi
	files=$(jq -c --arg name "$name" --arg platform "$platform" --arg arch "$arch" \
		--arg kind "$kind" --argjson size "$size" --arg sha256 "$sha256" \
		'. + [{name: $name, platform: $platform, arch: $arch, kind: $kind, size: $size, sha256: $sha256}]' <<<"$files")
}

# Writes each spec's SHA-256 to $work/sha256/NAME and each archive's tree
# digest to $work/tree/NAME, $parallel files at a time.
hash_files() {
	local spec
	mkdir -p "$work/sha256" "$work/tree"
	for spec in "$@"; do
		parse "$spec"
		printf '%s\0' "$file" >>"$work/all"
		if [[ $kind == archive ]]; then
			printf '%s\0' "$file" >>"$work/archives"
		fi
	done
	xargs -0 -P "$parallel" -I{} sh -c 'shasum -a 256 "$1" | cut -d" " -f1 >"$2/${1##*/}"' \
		sh {} "$work/sha256" <"$work/all"
	if [[ -f $work/archives ]]; then
		xargs -0 -P "$parallel" -I{} sh -c 'bun "$1" --output "$3/${2##*/}" "$2"' \
			sh "$here/tree-digest.ts" {} "$work/tree" <"$work/archives"
	fi
}

hash_files "$@"
files='[]'
trees=()
for spec in "$@"; do
	declare_file "$spec"
	if [[ $kind == archive ]]; then
		# A signature alone can't tell us whether the updater can read this record.
		digest=$(<"$work/tree/${file##*/}")
		if [[ ! $digest =~ ^[0-9a-f]{64}$ ]]; then
			echo "$0: $file: expected a 64-digit lowercase hex tree digest" >&2
			exit 1
		fi
		trees+=("tree $digest $platform-$arch")
	fi
done

# The signed manifest of every file above, signed and checked.
: "${GITHUB_REPOSITORY:?not set: the manifest names the source repository}"
: "${GITHUB_SHA:?not set: the manifest names the source commit}"
manifest="$work/$product-build-manifest.txt"
{
	printf 'product %s\nversion %s\nchannel stable\nsource %s@%s\n' \
		"$product" "$version" "$GITHUB_REPOSITORY" "$GITHUB_SHA"
	jq -r '.[] | "file \(.sha256) \(.size) \(.platform)-\(.arch) \(.name)"' <<<"$files"
	if ((${#trees[@]})); then
		printf '%s\n' "${trees[@]}"
	fi
} >"$manifest"
{
	printf 'stencil.build-manifest.v1\n'
	cat "$manifest"
} >"$work/message"
bun "$here/codesign.ts" sign-message "$work/message" "$manifest.sig"
# Each pinned key, one PEM file apiece.
awk -v dir="$work" '
	/"-----BEGIN PUBLIC KEY-----$/ { n++; out = dir "/key" n ".pem"; print "-----BEGIN PUBLIC KEY-----" >out; next }
	out != "" { print >out }
	/^-----END PUBLIC KEY-----/ { out = "" }
' "$here/../../app/tern/src/signed.rs"
verified=
for key in "$work"/key*.pem; do
	if openssl dgst -sha256 -verify "$key" -signature "$manifest.sig" "$work/message" >/dev/null; then
		verified=$key
		break
	fi
done
if [[ -z $verified ]]; then
	echo "$0: the build manifest's signature doesn't verify with a key Tern pins (app/tern/src/signed.rs)" >&2
	exit 1
fi
echo "signed $(basename "$manifest") ($(basename "$verified"))"
set -- "$@" "$manifest:web:wasm32:web" "$manifest.sig:web:wasm32:web"
declare_file "$manifest:web:wasm32:web"
declare_file "$manifest.sig:web:wasm32:web"

notes=
if [[ -n ${BUILD_NOTES:-} ]]; then
	notes=$(<"$BUILD_NOTES")
fi
created=$(jq -n --arg version "$version" --arg notes "$notes" --argjson files "$files" \
	'{version: $version, files: $files} + (if $notes == "" then {} else {notes: $notes} end)' |
	request --header "Authorization: Bearer $token" \
		--header "Content-Type: application/json" \
		--data-binary @- \
		"$url/api/products/$product/builds")
id=$(jq -r .build.id <<<"$created")
echo "created $product build $id ($version)"

# Every file to its presigned URL, $parallel at a time; xargs fails when any
# upload did.
for spec in "$@"; do
	parse "$spec"
	name=$(basename "$file")
	upload=$(jq -r --arg name "$name" '.uploads[] | select(.name == $name) | .url' <<<"$created")
	printf '%s\0%s\0' "$file" "$upload"
done | xargs -0 -n 2 -P "$parallel" sh -c '
	echo "uploading ${1##*/}"
	if ! body=$(curl --fail-with-body --silent --show-error --retry 3 --upload-file "$1" "$2"); then
		printf "%s\n" "$body" >&2
		exit 1
	fi' sh

published=$(request --retry 3 --header "Authorization: Bearer $token" \
	--data-binary '' \
	"$url/api/products/$product/builds/$id/publish")
echo "published $product build $id"
jq -r --arg url "$url" '.build.files[] | "  \(.kind)\t\($url)\(.url)"' <<<"$published"

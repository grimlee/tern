#!/usr/bin/env bash
# Cuts Tern's Unreleased notes into the version's section, writes the version
# into Tern's SDK packages (tools/build/sdk-version.ts), commits both on HEAD,
# tags that commit `v<version>` and pushes both to origin. The tag builds Tern
# and publishes it with those notes to build.stencil.so and as a GitHub release
# (.github/workflows/tern.yml); once that release ships, the SDK packages
# publish at the same version (.github/workflows/tern-sdk.yml).
#
#   tools/build/release.sh PRODUCT [VERSION | patch | minor | major]
#                          [--signing best-effort | required | skip] [--skip-ci] [-y]
#
#   tools/build/release.sh tern           # next patch after the newest v<version> tag
#   tools/build/release.sh tern minor     # 0.3.4 -> 0.4.0
#   tools/build/release.sh tern 1.0.0-rc.1
#   tools/build/release.sh tern --signing required
#
# PRODUCT is tern. Without a VERSION it bumps the patch of the newest tag
# (releasing it when that is a pre-release, 1.1.0-rc.2 -> 1.1.0), or
# releases the product crate's Cargo version when there is none yet. HEAD
# must be origin/main, the changelog and the SDK's manifests and lockfiles
# committed, and the version above the newest tag's.
# `tools/build/changelog.ts cut` fixes the changelog (bullets added to released
# sections move back to Unreleased), retitles Unreleased `## <version>` under
# a new, empty Unreleased and prints the notes. It asks before committing,
# tagging and pushing unless -y is given; declining puts the changelog and the
# SDK back. --signing writes a `Signing: <mode>` line into the tag's
# message, which the release workflow reads: best-effort (its default) ships a
# file unsigned when signing it fails, required fails the release instead,
# skip signs nothing. --skip-ci writes `CI: skip`: the workflow publishes once
# the builds succeed, without waiting for the CI gate (emergency releases).
set -euo pipefail

usage() {
	echo "usage: $0 PRODUCT [VERSION | patch | minor | major] [--signing best-effort | required | skip] [--skip-ci] [-y]" >&2
	exit 2
}

yes=
signing=
skip_ci=
args=()
while (($#)); do
	case $1 in
	-y | --yes) yes=1 ;;
	--skip-ci) skip_ci=1 ;;
	--signing)
		(($# >= 2)) || usage
		signing=$2
		shift
		;;
	-h | --help) usage ;;
	*) args+=("$1") ;;
	esac
	shift
done
case $signing in
"" | best-effort | required | skip) ;;
*) usage ;;
esac
((${#args[@]} >= 1 && ${#args[@]} <= 2)) || usage
product=${args[0]}
request=${args[1]:-patch}

case $product in
tern) crate=tern changelog=app/tern/CHANGELOG.md ;;
*)
	echo "$0: unknown product $product (known: tern)" >&2
	exit 2
	;;
esac

cd "$(dirname "$0")/../.."
git fetch --quiet --tags origin main
# The notes commit goes on top of HEAD and fast-forwards main.
if [[ $(git rev-parse HEAD) != "$(git rev-parse origin/main)" ]]; then
	echo "$0: HEAD ($(git rev-parse --short HEAD)) is not origin/main ($(git rev-parse --short origin/main)); push or pull first" >&2
	exit 1
fi
# The release commit's files: the notes, and the SDK packages, which carry
# Tern's version.
files=("$changelog")
sdk_files=$(bun tools/build/sdk-version.ts files)
while read -r file; do files+=("$file"); done <<<"$sdk_files"
dirty=$(git diff --name-only HEAD -- "${files[@]}")
if [[ -n $dirty ]]; then
	echo "$0: the release commit rewrites files with uncommitted changes; commit them first: ${dirty//$'\n'/ }" >&2
	exit 1
fi

latest=$(bun tools/build/release-tags.ts)

# Bumps one field of the newest tag's major.minor.patch (its pre-release and
# build suffixes dropped); a patch bump of a pre-release releases it.
bump() {
	local major minor patch
	IFS=. read -r major minor patch <<<"${latest%%[-+]*}"
	case $1 in
	major) echo "$((major + 1)).0.0" ;;
	minor) echo "$major.$((minor + 1)).0" ;;
	patch) [[ $latest == *-* ]] && echo "$major.$minor.$patch" || echo "$major.$minor.$((patch + 1))" ;;
	esac
}

case $request in
major | minor | patch)
	if [[ -n $latest ]]; then
		version=$(bump "$request")
	else
		version=$(cargo metadata --no-deps --format-version 1 |
			jq -r --arg crate "$crate" '.packages[] | select(.name == $crate) | .version')
	fi
	;;
*) version=$request ;;
esac

if [[ ${#version} -gt 64 || ! $version =~ ^[0-9]+\.[0-9]+\.[0-9]+([-+][0-9A-Za-z.+-]+)?$ ]]; then
	echo "$0: $version is not a version (MAJOR.MINOR.PATCH[-PRE][+BUILD])" >&2
	exit 2
fi
tag=v$version
if git rev-parse --quiet --verify "refs/tags/$tag" >/dev/null; then
	echo "$0: $tag already exists" >&2
	exit 1
fi
# Above the newest release: a higher MAJOR.MINOR.PATCH, or the same one
# leaving (or advancing) the newest's pre-release.
if [[ -n $latest ]]; then
	core=${version%%[-+]*} latest_core=${latest%%[-+]*}
	if [[ $core == "$latest_core" ]]; then
		[[ $latest == *-* ]]
	else
		[[ $(printf '%s\n%s\n' "$latest_core" "$core" | sort -V | tail -n 1) == "$core" ]]
	fi || {
		echo "$0: $version is not above the newest release $latest" >&2
		exit 1
	}
fi

# Until the release commit is made, any exit puts its files back.
trap 'git checkout --quiet -- "${files[@]}"' EXIT
# The release notes CI publishes with the build are the version's changelog
# section at the tag.
bun tools/build/changelog.ts cut "$changelog" "$version"
bun tools/build/sdk-version.ts set "$version"
echo "Releasing $product and its SDK $version${latest:+ (after $latest)} on $(git log -1 --format='%h %s' HEAD)${signing:+, signing $signing}${skip_ci:+, skipping CI}"
if [[ -z $yes ]]; then
	read -r -p "Commit these notes and the SDK version, tag $tag and push both? [y/N] " answer
	[[ $answer == [yY]* ]] || exit 1
fi
# Nothing to commit when an earlier run's release commit already reached main.
if ! git diff --quiet -- "${files[@]}"; then
	git commit --quiet --message "chore($product): cut the $version release" -- "${files[@]}"
fi
trap - EXIT
message=(--message "$product $version")
if [[ -n $signing ]]; then message+=(--message "Signing: $signing"); fi
if [[ -n $skip_ci ]]; then message+=(--message "CI: skip"); fi
git tag --annotate "$tag" "${message[@]}" HEAD
# Atomic: the tag never lands without the notes it publishes.
if ! git push --quiet --atomic origin HEAD:refs/heads/main "refs/tags/$tag"; then
	git tag --delete "$tag" >/dev/null
	echo "$0: push failed; deleted the local $tag. Land the release commit on main, then rerun" >&2
	exit 1
fi
echo "Pushed $tag: https://github.com/stencil-hq/tern/actions/workflows/$product.yml"

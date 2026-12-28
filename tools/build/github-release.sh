#!/usr/bin/env bash
# Publishes a Tern version as the GitHub release of its `v<version>` tag, with
# its changelog section as the notes.
#
#   tools/build/github-release.sh VERSION FILE...
#
# The release stays a draft until every file is uploaded. Running it again
# finishes that draft, or updates the published release after a retag. A
# version with a suffix (1.1.0-rc.1) is a pre-release. Needs $GH_TOKEN with
# `contents: write`, and $GH_REPO outside a checkout.
set -euo pipefail

if (($# < 2)); then
	echo "usage: $0 VERSION FILE..." >&2
	exit 2
fi
version=$1
shift
tag=v$version
title="Tern $version"
prerelease=false
if [[ ${version%%+*} == *-* ]]; then
	prerelease=true
fi
notes=$(mktemp)
trap 'rm -f "$notes"' EXIT
"$(dirname "$0")/release-notes.sh" "$version" >"$notes"

if ! gh release view "$tag" >/dev/null 2>&1; then
	gh release create "$tag" --verify-tag --draft --title "$title" --notes-file "$notes"
fi
gh release upload "$tag" --clobber "$@"
gh release edit "$tag" --draft=false --prerelease="$prerelease" --title "$title" --notes-file "$notes"

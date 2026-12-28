#!/usr/bin/env bash
# Prints a Tern version's release notes: its section of
# app/tern/CHANGELOG.md, without the `## <version>` heading.
#
#   tools/build/release-notes.sh VERSION
set -euo pipefail

if (($# != 1)); then
	echo "usage: $0 VERSION" >&2
	exit 2
fi
awk -v head="## $1" '$0 == head { on = 1; next } on && /^## / { exit } on' \
	"$(dirname "$0")/../../app/tern/CHANGELOG.md"

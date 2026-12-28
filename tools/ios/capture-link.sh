#!/usr/bin/env bash
# rustc's linker while tools/ios/compile.sh compiles Tern off a Mac, where
# nothing can link an iOS app: instead of linking, it keeps what the link
# takes in <output>.link, the files numbered in link order and the arguments
# one per line in `args`, naming those files as @LINK@/<file>. The output
# itself holds that directory's path, so a build cargo finds fresh still
# leads to it. tools/ios/build.sh --objects does the link.
#
# The build scripts' library directories (-L) are left out: rustc bundles the
# static libraries in them into the rlibs, and the rest are the SDK's.
#
# A dependency's own dylib (sevenz-rust2 builds one) goes into no app: an
# empty file stands in for it.
set -euo pipefail

output=
args=()
while (($#)); do
	case $1 in
	-o) output=$2 && shift ;;
	-L) shift ;;
	*) args+=("$1") ;;
	esac
	shift
done
: "${output:?no -o among the link arguments}"
if [[ $output == *.dylib ]]; then
	: >"$output"
	exit
fi

link=$output.link
rm -rf "$link"
mkdir "$link"
count=0
for arg in "${args[@]}"; do
	if [[ -f $arg ]]; then
		file=$((count += 1))-${arg##*/}
		cp "$arg" "$link/$file"
		arg=@LINK@/$file
	fi
	printf '%s\n' "$arg"
done >"$link/args"
printf '%s\n' "$link" >"$output"

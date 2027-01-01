#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Pack the two release executables and the licenses into
# <output directory>/fingerpost-<version>-<target>.zip, under a directory of
# the same name. Run from the repository root after `cargo build --release`.
# On Linux and macOS, zip keeps the executable bit. COPYFILE_DISABLE keeps
# macOS from adding AppleDouble files.
#   .github/release/build-zip.sh <version> <target> <output directory>

set -euo pipefail

version=$1
target=$2
out=$(mkdir -p "$3" && cd "$3" && pwd)
name="fingerpost-${version}-${target}"
case "$target" in
  *-linux-gnu | *-apple-darwin) ;;
  *) echo "unsupported ZIP target: $target" >&2; exit 1 ;;
esac

stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT
mkdir "${stage}/${name}"
cp target/release/fingerpost target/release/fingerpost-mcp \
  LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.md "${stage}/${name}/"

cd "$stage"
rm -f "${out}/${name}.zip"
COPYFILE_DISABLE=1 zip -qr "${out}/${name}.zip" "$name"

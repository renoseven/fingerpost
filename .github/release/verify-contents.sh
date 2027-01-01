#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Check the same files in an extracted archive or an installed package.
#   bash .github/release/verify-contents.sh <version> <commit> <bin dir> <license dir>

set -euo pipefail

version=$1
commit=$2
bin=$3
licenses=$4

for license in LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.md; do
  cmp "$license" "$licenses/$license"
done

for program in fingerpost fingerpost-mcp; do
  actual=$("$bin/$program" --version)
  expected="$program $version ($commit)"
  if [[ $actual != "$expected" ]]; then
    echo "expected '$expected', got '$actual'" >&2
    exit 1
  fi
done

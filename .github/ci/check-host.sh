#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Check that the native Rust toolchain matches the expected target:
#   .github/ci/check-host.sh <target>

set -euo pipefail

expected=$1
host=$(rustc -vV | awk '/^host:/ {print $2}' | tr -d '\r')
if [[ "$host" != "$expected" ]]; then
  echo "expected Rust host $expected, got $host" >&2
  exit 1
fi

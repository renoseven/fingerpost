#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Check the optional tag against Cargo.toml and write the release job outputs.
# Requires Cargo and jq. From the repository root:
#   .github/release/release-info.sh [<tag>]

set -euo pipefail

tag=${1-}
version=$(cargo metadata --locked --no-deps --format-version 1 \
  | jq -er '.packages[] | select(.name == "fingerpost") | .version')
if [ -n "$tag" ] && [ "$tag" != "v${version}" ]; then
  echo "tag ${tag} does not match package version ${version}" >&2
  exit 1
fi

# A hyphen in SemVer build metadata does not indicate a prerelease.
prerelease=false
if [[ ${version%%+*} == *-* ]]; then
  prerelease=true
fi

echo "version=$version"
echo "prerelease=$prerelease"

#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Lint workflows and shell scripts on Linux x86_64. From the repository root:
#   .github/ci/lint-workflows.sh

set -euo pipefail

version=1.7.12
archive="actionlint_${version}_linux_amd64.tar.gz"
sha256=8aca8db96f1b94770f1b0d72b6dddcb1ebb8123cb3712530b08cc387b349a3d8
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

curl -fsSL --retry 3 "https://github.com/rhysd/actionlint/releases/download/v${version}/${archive}" \
  -o "$stage/$archive"
echo "$sha256  $stage/$archive" | sha256sum --check
tar -xzf "$stage/$archive" -C "$stage" actionlint
"$stage/actionlint"

shopt -s globstar
shellcheck .github/**/*.sh

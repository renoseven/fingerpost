#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Pack HEAD into <output directory>/fingerpost-<version>.tar.gz, with the
# crates in vendor/ and the commit in .cargo_vcs_info.json, so the archive
# builds without network and its version line keeps the commit. From the
# repository root:
#   .github/release/build-source-archive.sh <version> <output directory>

set -euo pipefail

version=$1
out=$(mkdir -p "$2" && cd "$2" && pwd)
name="fingerpost-${version}"
commit=$(git rev-parse HEAD)
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

git archive --format=tar --prefix="${name}/" HEAD | tar -x -C "$stage"
(
  cd "$stage/${name}"
  mkdir .cargo
  cargo vendor --locked --versioned-dirs vendor > .cargo/config.toml
  printf '{\n  "git": {\n    "sha1": "%s"\n  },\n  "path_in_vcs": ""\n}\n' \
    "$commit" > .cargo_vcs_info.json
)
tar -C "$stage" --sort=name --owner=0 --group=0 --numeric-owner \
  --mtime="@$(git log -1 --format=%ct)" -cf - "${name}" \
  | gzip -9n > "${out}/${name}.tar.gz"

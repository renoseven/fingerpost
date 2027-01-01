#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Check the extracted licenses and executables, building the source
# archive offline first. Run from the repository root:
#   .github/release/verify-archive.sh <version> <archive>

set -euo pipefail

version=$1
archive=$2
name=${archive##*/}
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

case "$name" in
  "fingerpost-${version}.tar.gz")
    tar -xzf "$archive" -C "$stage"
    root="$stage/${name%.tar.gz}"
    # build-source-archive.sh archives HEAD, not local edits to the installation notes.
    for readme in README.md docs/zh-CN/README.md; do
      git show "HEAD:$readme" | cmp - "$root/$readme"
    done
    # build.rs uses the first seven digits of the packaged commit outside Git.
    commit=$(git rev-parse HEAD)
    commit=${commit:0:7}
    (
      cd "$root"
      CARGO_HOME="$stage/cargo" CARGO_TARGET_DIR="$stage/target" cargo build --frozen --release
    )
    bin="$stage/target/release"
    ;;
  "fingerpost-${version}-"*-linux-gnu.zip | "fingerpost-${version}-"*-apple-darwin.zip)
    root="$stage/${name%.zip}"
    bin=$root
    commit=$(git rev-parse --short HEAD)
    unzip -q "$archive" -d "$stage"
    ;;
  *)
    echo "unexpected archive for version ${version}: ${name}" >&2
    exit 1
    ;;
esac

bash .github/release/verify-contents.sh "$version" "$commit" "$bin" "$root"

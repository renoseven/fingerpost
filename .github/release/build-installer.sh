#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Pack both release executables and licenses into the installer of the
# target's system, under <output directory>/fingerpost-<version>-<target>:
#   Linux    .deb        needs dpkg-dev
#   macOS    .pkg        needs the Xcode command line tools
# Run from the repository root, on that system, after `cargo build --release`.
#   .github/release/build-installer.sh <version> <target> <output directory>

set -euo pipefail

version=$1
target=$2
out=$(mkdir -p "$3" && cd "$3" && pwd)
name="fingerpost-${version}-${target}"
stage=$(mktemp -d)
trap 'rm -rf "$stage"' EXIT

# Lay the files out under $1, with the executables in $1/bin.
stage_files() {
  install -d -m 755 "$1/bin" "$1/share/doc/fingerpost"
  install -m 755 target/release/fingerpost target/release/fingerpost-mcp "$1/bin/"
  install -m 644 LICENSE-MIT LICENSE-APACHE THIRD-PARTY-LICENSES.md \
    "$1/share/doc/fingerpost/"
}

# Debian's multiline fields use a leading space and a dot for a blank line.
deb_text() {
  sed -e 's/^/ /' -e 's/^ $/ ./' "$1"
}

pack_deb() {
  local arch depends root="$stage/root" base metadata installed_size
  case "$target" in
    x86_64-*) arch=amd64 ;;
    aarch64-*) arch=arm64 ;;
    *) echo "no Debian architecture for ${target}" >&2 && exit 1 ;;
  esac
  install -d -m 755 "$root/DEBIAN"
  stage_files "$root/usr"
  # Minimal images may discard every documentation file except copyright.
  {
    cat .github/release/templates/deb-copyright.in
    deb_text THIRD-PARTY-LICENSES.md
    printf '\nLicense: MIT\n'
    deb_text LICENSE-MIT
    printf '\nLicense: Apache-2.0\n'
    deb_text LICENSE-APACHE
  } > "$root/usr/share/doc/fingerpost/copyright"
  chmod 644 "$root/usr/share/doc/fingerpost/copyright"

  # dpkg-shlibdeps insists on a debian/control in the working directory.
  mkdir -p "$stage/debian"
  : > "$stage/debian/control"
  depends=$(cd "$stage" && dpkg-shlibdeps -O root/usr/bin/fingerpost root/usr/bin/fingerpost-mcp)

  # Only the first hyphen before '+' introduces a prerelease. Debian sorts
  # '~' before the release; the '-1' revision leaves other hyphens intact.
  base=${version%%+*}
  metadata=${version#"$base"}
  installed_size=$(du -sk "$root/usr" | cut -f1)
  sed -e "s/@VERSION@/${base/-/\~}${metadata}-1/" \
      -e "s/@ARCH@/$arch/" \
      -e "s/@INSTALLED_SIZE@/$installed_size/" \
      -e "s/@DEPENDS@/${depends#shlibs:Depends=}/" \
      .github/release/templates/deb-control.in > "$root/DEBIAN/control"

  # Older dpkg cannot read the zstd that Ubuntu uses by default.
  dpkg-deb --root-owner-group -Zxz --build "$root" "${out}/${name}.deb"
}

pack_pkg() {
  stage_files "$stage/root/usr/local"
  COPYFILE_DISABLE=1 pkgbuild --root "$stage/root" --install-location / \
    --identifier com.github.renoseven.fingerpost --version "$version" \
    "$stage/fingerpost.pkg"
  productbuild --distribution .github/release/templates/pkg-distribution.xml \
    --package-path "$stage" "${out}/${name}.pkg"
}

case "$target" in
  *-linux-gnu) pack_deb ;;
  *-apple-darwin) pack_pkg ;;
  *) echo "no installer for ${target}" >&2 && exit 1 ;;
esac

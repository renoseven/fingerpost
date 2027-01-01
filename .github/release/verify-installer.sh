#!/usr/bin/env bash
# SPDX-FileCopyrightText: 2027 renoseven <renoseven@foxmail.com>
# SPDX-License-Identifier: MIT OR Apache-2.0
#
# Install the package on this machine, check the licenses and executables,
# and uninstall it again (on macOS, which has no uninstaller, it stays). Meant
# for a disposable CI runner. Run from the repository root:
#   .github/release/verify-installer.sh <version> <installer>

set -euo pipefail

version=$1
installer=$(cd "$(dirname "$2")" && pwd)/${2##*/}
commit=$(git rev-parse --short HEAD)

check_removed() {
  if [ -e "$1" ]; then
    echo "$1 is still there after uninstalling" >&2
    exit 1
  fi
}

case "${installer##*/}" in
  "fingerpost-${version}-"*.deb)
    # Minimal Ubuntu images exclude /usr/share/doc/* by default.
    sudo apt-get -o 'Dpkg::Options::=--path-include=/usr/share/doc/fingerpost/*' install -y "$installer"
    bash .github/release/verify-contents.sh "$version" "$commit" /usr/bin /usr/share/doc/fingerpost
    # Decode the Debian continuation lines and compare all three full texts.
    sed -n -e 's/^ \.$/ /' -e 's/^ //p' /usr/share/doc/fingerpost/copyright \
      | cmp - <(cat THIRD-PARTY-LICENSES.md LICENSE-MIT LICENSE-APACHE)
    sudo apt-get remove -y fingerpost
    check_removed /usr/bin/fingerpost
    check_removed /usr/bin/fingerpost-mcp
    ;;
  "fingerpost-${version}-"*.pkg)
    sudo installer -pkg "$installer" -target /
    bash .github/release/verify-contents.sh "$version" "$commit" /usr/local/bin /usr/local/share/doc/fingerpost
    ;;
  *)
    echo "unexpected installer for version ${version}: ${installer##*/}" >&2
    exit 1
    ;;
esac

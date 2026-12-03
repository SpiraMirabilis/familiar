#!/usr/bin/env bash
# Verifies release version consistency across Cargo.toml, AppStream metainfo,
# AUR PKGBUILD, an optional git tag (e.g. v0.7.5), and Flatpak cargo-sources.json.
set -euo pipefail

cd "$(dirname "$0")/.."

cargo_ver=$(sed -n 's/^version = "\([^"]*\)"/\1/p' Cargo.toml | head -1)
metainfo_ver=$(sed -n 's/.*<release version="\([^"]*\)".*/\1/p' data/io.github.SpiraMirabilis.Familiar.metainfo.xml | head -1)
pkgbuild_ver=$(sed -n 's/^pkgver=\(.*\)/\1/p' packaging/aur/familiar/PKGBUILD | head -1)

if [ -z "$cargo_ver" ] || [ -z "$metainfo_ver" ] || [ -z "$pkgbuild_ver" ]; then
    echo "Failed to parse version(s): Cargo.toml='$cargo_ver' metainfo='$metainfo_ver' PKGBUILD='$pkgbuild_ver'" >&2
    exit 1
fi

expected="${1:-$cargo_ver}"
expected="${expected#v}"

fail=0
check() {
    local label="$1" actual="$2"
    if [ "$actual" != "$expected" ]; then
        echo "Version mismatch in $label: got '$actual', expected '$expected'" >&2
        fail=1
    fi
}

check "Cargo.toml" "$cargo_ver"
check "data/io.github.SpiraMirabilis.Familiar.metainfo.xml" "$metainfo_ver"
check "packaging/aur/familiar/PKGBUILD" "$pkgbuild_ver"

if [ "$fail" -ne 0 ]; then
    exit 1
fi

python3 packaging/flatpak/cargo-sources.py --check
echo "Release metadata verified for version $expected"

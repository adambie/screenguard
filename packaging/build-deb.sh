#!/bin/bash
set -euo pipefail

if [[ $# -lt 1 || $# -gt 2 ]]; then
    echo "Usage: $0 <version> [output.deb]" >&2
    exit 2
fi

version="$1"
if [[ ! "$version" =~ ^[0-9][0-9A-Za-z.+:~_-]*$ ]]; then
    echo "Invalid Debian package version: $version" >&2
    exit 2
fi

output="${2:-dist/screenguard-installer_${version}_all.deb}"
output_dir=$(dirname "$output")
mkdir -p "$output_dir"

package_dir=$(mktemp -d)
trap 'rm -rf "$package_dir"' EXIT

install -D -m 0644 packaging/deb/DEBIAN/control "$package_dir/DEBIAN/control"
sed -i "s/@VERSION@/${version}/" "$package_dir/DEBIAN/control"
install -D -m 0755 packaging/deb/usr/bin/screenguard-install \
    "$package_dir/usr/bin/screenguard-install"

dpkg-deb --build --root-owner-group "$package_dir" "$output"
echo "Built $output"

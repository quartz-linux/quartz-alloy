#!/bin/sh
# builds the alloy rpms. has to run on an aarch64 fedora machine (the laptop
# itself is fine), with rpm-build, cargo and network access.
#   packaging/build-native.sh [--without-manager]
# rpms land in packaging/out. copy them to quartz-support's
# packaging/aarch64-rpms for its repository build to pick up.
set -eu

here=$(cd "$(dirname "$0")" && pwd)
top=$(dirname "$here")
# alloy carries its own version, the one its binaries report
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' "$top/Cargo.toml")
out=$here/out
work=$here/work
with=--with
[ "${1:-}" = --without-manager ] && with=--without

rm -rf "$work"
mkdir -p "$work/SOURCES" "$out"
tar -C "$top" --exclude=./target --exclude=./packaging/work --exclude=./packaging/out --exclude=./.git \
	--transform "s|^\.|alloy-$version|" -czf "$work/SOURCES/alloy-$version.tar.gz" .
rpmbuild -bb --define "_topdir $work" --define "alloy_version $version" \
	--define "quartz_url ${REPO_URL:-https://example.invalid/quartz}" $with manager \
	"$here/alloy.spec" > "$work/build.log" 2>&1 || { tail -n 40 "$work/build.log"; exit 1; }
cp "$work"/RPMS/aarch64/*.rpm "$out/"
ls "$out"

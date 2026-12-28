#!/bin/sh
# Makes the downloads of a release: <folder>/<target>/emaigrator (.exe for Windows) becomes one archive for each
# target in <folder>, with the licences beside the program, and SHA256SUMS for all of them.
# Usage: sh scripts/release-files.sh 0.2.0 <folder>
set -eu
[ $# -eq 2 ] || { echo 'Usage: sh scripts/release-files.sh 0.2.0 <folder>' >&2; exit 2; }
version=$1
folder=$(cd "$2" && pwd)
cd "$(dirname "$0")/.."

targets='x86_64-unknown-linux-musl aarch64-unknown-linux-musl aarch64-apple-darwin x86_64-apple-darwin x86_64-pc-windows-msvc'
program() { case $1 in *windows*) echo emaigrator.exe ;; *) echo emaigrator ;; esac; }

# All of them, before the first archive.
missing=
for target in $targets; do
  [ -s "$folder/$target/$(program "$target")" ] || missing="$missing $target"
done
[ -z "$missing" ] || { echo "No program for:$missing" >&2; exit 1; }

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
sums=
for target in $targets; do
  name=emaigrator-$version-$target
  mkdir "$work/$name"
  cp "$folder/$target/$(program "$target")" LICENSE NOTICE THIRD-PARTY-LICENSES "$work/$name"
  # The storage of GitHub Actions does not keep the right to run a file.
  chmod 755 "$work/$name/$(program "$target")"
  case $target in
    *windows*) archive=$name.zip; (cd "$work" && zip -qr - "$name") > "$folder/$archive" ;;
    *) archive=$name.tar.gz; tar --owner=0 --group=0 --numeric-owner -czf "$folder/$archive" -C "$work" "$name" ;;
  esac
  sums="$sums $archive"
done
cd "$folder"
# shellcheck disable=SC2086 # one word for each archive
sha256sum $sums > SHA256SUMS

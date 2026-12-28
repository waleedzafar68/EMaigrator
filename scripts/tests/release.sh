#!/bin/sh
# Checks the two scripts of .github/workflows/release.yml, in a folder and a git repository of its own.
# ONLY=<test> runs one test.
set -eu
cd "$(dirname "$0")/../.."
. scripts/tests/lib.sh

top=$PWD
work=$(mktemp -d)
clean_at_end "$work" ''
# The settings of the person who runs this, such as signed tags, do not count.
export GIT_CONFIG_GLOBAL=/dev/null GIT_CONFIG_NOSYSTEM=1

# repository <folder> <version> <tag...>: with these tags and this version in Cargo.toml. The shell is in it then.
repository() {
  git init -q "$work/$1"
  cd "$work/$1"
  printf '[workspace]\nmembers = ["crates/*"]\n\n[workspace.package]\nversion = "%s"\nedition = "2024"\n' "$2" > Cargo.toml
  shift 2
  git -c user.name=test -c user.email=test@localhost commit -q --allow-empty -m test
  for tag in "$@"; do git tag "$tag"; done
}

meta() { sh "$top/scripts/release-meta.sh" "$@"; }

g07_version_and_changelog_must_match_the_tag() {
  repository match 0.2.2
  printf '# Changelog\n\n## [0.2.3]\n\nNewer.\n\n## [0.2.2] - 2027-02-01\n\n## [0.2.1]\n\nOlder.\n' > CHANGELOG.md
  exits 1 meta v0.2.3
  says 'tag v0.2.3 does not match version 0.2.2 in Cargo.toml'
  exits 1 meta v0.2.2
  says 'CHANGELOG.md has no text for 0.2.2'
  # Headings, blanks and a comment are no text, also with the line ends of Windows.
  printf '## [0.2.2]\r\n\r\n### Fixed\r\n\r\n<!-- to do -->\r\n' > CHANGELOG.md
  exits 1 meta v0.2.2
  says 'CHANGELOG.md has no text for 0.2.2'
  [ ! -e release-notes.md ]
  printf '# Changelog\n\n## [0.2.3]\n\nNewer.\n\n## [0.2.2] - 2027-02-01\n\nThis one.\n\n### Fixed\n\n- A fault.\n\n## [0.2.1]\n\nOlder.\n' > CHANGELOG.md
  exits 0 meta v0.2.2
  grep -qx 'This one.' release-notes.md
  grep -qx -- '- A fault.' release-notes.md
  if grep -nE 'Newer|Older|0\.2\.' release-notes.md; then echo "more than the section"; return 1; fi
  # What is no version could write anything into the list of tags.
  for tag in '' 0.2.2 v0.2 v0.2.2.1 'v0.2.2 latest' api-v0.2.2; do exits 2 meta "$tag"; done
  # Without the tags of the past, every release would be the newest.
  git -c user.name=test -c user.email=test@localhost commit -q --allow-empty -m second
  git clone -q --depth 1 "file://$PWD" ../shallow
  cp Cargo.toml CHANGELOG.md ../shallow
  cd ../shallow
  exits 1 meta v0.2.2
  says 'fetch-depth: 0'
}

# gives <version> <prerelease> <tags>
gives() {
  printf '[workspace.package]\nversion = "%s"\n' "$1" > Cargo.toml
  printf '## [%s]\n\nText.\n' "${1%%-*}" > CHANGELOG.md
  exits 0 meta "v$1"
  want=$(printf 'prerelease=%s\ntags=%s' "$2" "$3")
  [ "$said" = "$want" ] || { echo "v$1 gives: $said"; return 1; }
}

ops_new_16_latest_moves_only_for_the_newest_stable_release() {
  repository tags 0.0.0 v0.1.0 v0.2.0 v0.2.1 v0.3.0
  gives 0.3.1 false '0.3.1 0.3 latest'
  gives 0.2.2 false '0.2.2 0.2'
  gives 0.4.0-rc.1 true 0.4.0-rc.1
  # On GitHub the new tag is there already. A pre-release is not the newest one, and neither is another kind of tag.
  git tag v0.3.1
  git tag v0.4.0-rc.1
  git tag v9
  gives 0.3.1 false '0.3.1 0.3 latest'
  git tag v0.2.10
  gives 0.2.2 false 0.2.2
  # 0.20 is another line than 0.2, and 1.0.0 is newer than both.
  git tag v0.20.0
  gives 0.2.11 false '0.2.11 0.2'
  gives 1.0.0 false '1.0.0 1.0 latest'
}

ops_new_12_every_platform_has_an_archive() {
  linux='x86_64-unknown-linux-musl aarch64-unknown-linux-musl'
  apple='aarch64-apple-darwin x86_64-apple-darwin'
  windows=x86_64-pc-windows-msvc
  mkdir "$work/files"
  cd "$work/files"
  # Not executable: that is how a file comes back from the storage of GitHub Actions.
  for target in $linux $apple; do mkdir "$target"; echo "for $target" > "$target/emaigrator"; done
  : > aarch64-apple-darwin/emaigrator
  exits 1 sh "$top/scripts/release-files.sh" 0.2.0 "$PWD"
  says "$windows"
  says aarch64-apple-darwin
  [ -z "$(find . -maxdepth 1 -type f)" ] || { echo "it has made archives"; return 1; }
  echo 'for aarch64-apple-darwin' > aarch64-apple-darwin/emaigrator
  mkdir "$windows"
  echo "for $windows" > "$windows/emaigrator.exe"
  exits 0 sh "$top/scripts/release-files.sh" 0.2.0 "$PWD"

  mkdir out
  for target in $linux $apple $windows; do
    name=emaigrator-0.2.0-$target
    program=emaigrator
    case $target in
      *windows*) program=emaigrator.exe; unzip -q "$name.zip" -d out ;;
      *)
        tar -xzf "$name.tar.gz" -C out
        # Else it belongs to a stranger where root unpacks it. GNU tar writes "0/0", the one of macOS "0 0".
        tar --numeric-owner -tvzf "$name.tar.gz" > list
        if grep -vE '^[^ ]+ +(0 +)?0[/ ] *0 ' list; then echo "$name: not of root"; return 1; fi
        rm list
        ;;
    esac
    [ "$(cat "out/$name/$program")" = "for $target" ]
    [ "$target" = "$windows" ] || [ -x "out/$name/$program" ] || { echo "$name: not executable"; return 1; }
    for file in LICENSE NOTICE THIRD-PARTY-LICENSES; do cmp "$top/$file" "out/$name/$file"; done
    grep -q "$name" SHA256SUMS
  done
  [ "$(find . -maxdepth 1 -type f | wc -l)" -eq 6 ]
  [ "$(wc -l < SHA256SUMS)" -eq 5 ]
  exits 0 sha256sum -c SHA256SUMS
}

run_tests \
  g07_version_and_changelog_must_match_the_tag \
  ops_new_16_latest_moves_only_for_the_newest_stable_release \
  ops_new_12_every_platform_has_an_archive

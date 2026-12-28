#!/bin/sh
# Prints "prerelease=" and "tags=" (the tags of the image) for a release, and writes its part of CHANGELOG.md to
# release-notes.md. Fails when the tag, Cargo.toml and CHANGELOG.md do not fit together. Run it in the top folder.
# Usage: sh scripts/release-meta.sh v0.2.0
set -eu

fail() {
  echo "$1" >&2
  exit "${2:-1}"
}

tag=${1:-}
number='(0|[1-9][0-9]*)'
printf '%s\n' "$tag" | grep -qxE "v$number\.$number\.$number(-[0-9A-Za-z.-]+)?" ||
  fail 'Usage: sh scripts/release-meta.sh v0.2.0' 2
version=${tag#v}
stable=${version%%-*}

there=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
[ "$version" = "$there" ] || fail "tag $tag does not match version $there in Cargo.toml"

# A pre-release has the text of the version that it leads to.
notes=$(awk -v head="## [$stable]" '/^## / { on = index($0, head) == 1; next } on' CHANGELOG.md)
# Headings and a comment are no text.
printf '%s\n' "$notes" | tr -d '\r' | grep -vE '^[[:space:]]*(#+([[:space:]].*)?|<!--.*-->)?[[:space:]]*$' > /dev/null ||
  fail "CHANGELOG.md has no text for $stable"

# A clone without the old tags would make every release the newest.
[ "$(git rev-parse --is-shallow-repository)" = false ] || fail 'The tags are missing: the checkout needs fetch-depth: 0'

# newest <start of the version>: the highest stable version that begins so, with this one among them.
newest() {
  { git tag -l | sed 's/^v//'; echo "$version"; } | grep -xE "$number\.$number\.$number" |
    awk -v start="$1" 'index($0, start) == 1' | sort -t. -k1,1n -k2,2n -k3,3n | tail -n 1
}

prerelease=false
tags=$version
line=${version%.*}
if [ "$version" != "$stable" ]; then
  prerelease=true
else
  if [ "$(newest "$line.")" = "$version" ]; then tags="$tags $line"; fi
  if [ "$(newest '')" = "$version" ]; then tags="$tags latest"; fi
fi

printf '%s\n' "$notes" > release-notes.md
printf '%s\n' "prerelease=$prerelease" "tags=$tags"

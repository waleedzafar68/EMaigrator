#!/bin/sh
# Checks that nothing of the old program is left. ONLY=<test> runs one test. The documents are not read here,
# nor is the word list in ci.yml that names the old stack.
set -eu
cd "$(dirname "$0")/../.."
. scripts/tests/lib.sh

# in_tree <options of git grep>: every tracked file but those.
in_tree() { git grep "$@" -- ':!scripts/tests/' ':!*.md' ':!.github/workflows/ci.yml'; }

# prints <text> <command...>. Exit code 1 is "no match" of git grep, more is an error.
prints() {
  want=$1
  shift
  code=0
  said=$("$@") || code=$?
  [ "$code" -le 1 ] || { echo "exit code $code: $*"; return 1; }
  [ "$said" = "$want" ] || { printf '%s\nprints:\n%s\nand not:\n%s\n' "$*" "$said" "$want"; return 1; }
}

g03_dependabot_watches_cargo_and_not_nuget() {
  watched=$(sed -n 's/^ *- package-ecosystem: *//p' .github/dependabot.yml)
  echo "$watched" | grep -qx cargo || { echo "cargo is not watched"; return 1; }
  # Also in quotes or in capitals.
  prints '' grep -i nuget .github/dependabot.yml
}

g91_no_private_key_in_the_tree() {
  # That file holds the search pattern.
  prints web/scripts/scan-bundle.mjs in_tree -lE -e '-----BEGIN [A-Z ]*PRIVATE KEY-----'
}

o17_no_masstransit_in_the_tree() { prints '' in_tree -il masstransit; }

o18_no_mailkit_or_mimekit_in_the_tree() { prints '' in_tree -il -e mailkit -e mimekit; }

o19_no_nuget_manifest_in_the_tree() {
  prints '' git ls-files '*.csproj' '*.sln' '*.props' '*.cs' '*packages.lock.json'
  prints scripts/setup.ps1 git ls-files '*.ps1'
}

o21_no_questpdf_or_fluentassertions_in_the_tree() {
  prints '' in_tree -il -e questpdf -e fluentassertions
  prints '' git grep -il -e questpdf -e fluentassertions -- NOTICE README.md
}

run_tests \
  g03_dependabot_watches_cargo_and_not_nuget \
  g91_no_private_key_in_the_tree \
  o17_no_masstransit_in_the_tree \
  o18_no_mailkit_or_mimekit_in_the_tree \
  o19_no_nuget_manifest_in_the_tree \
  o21_no_questpdf_or_fluentassertions_in_the_tree

#!/bin/sh
# Checks that the documents describe the program of today. ONLY=<test> runs one test. The commands on the page about
# upgrades are only parsed here.
set -eu
cd "$(dirname "$0")/../.."
. scripts/tests/lib.sh

page=docs/UPGRADING.md

# finds_nothing <command...>. Exit code 1 is "no match" of git grep, more is an error.
finds_nothing() {
  code=0
  found=$("$@") || code=$?
  [ "$code" -le 1 ] || { echo "exit code $code: $*"; return 1; }
  [ -z "$found" ] || { printf 'finds:\n%s\n' "$found"; return 1; }
}

# has <file> <text>
has() { grep -qF -- "$2" "$1" || { echo "$1 does not say: $2"; return 1; }; }

g76_readme_says_what_is_not_copied() {
  lines=$(head -n 20 README.md | grep -cF 'It does not copy calendars, contacts, tasks, rules or settings.') || true
  [ "$lines" = 1 ] || { echo "$lines lines at the top of README.md say what is not copied"; return 1; }
}

g105_upgrading_page_has_every_step() {
  for heading in 'Back up' Upgrade 'Go back' 'From v0.1.0'; do
    grep -qxF "## $heading" "$page" || { echo "$page has no heading: $heading"; return 1; }
  done
  for text in pg_dump pg_restore SECRET_MASTER_KEY EMAIGRATOR_VERSION /health emaigrator_pgdata emaigrator_rabbitdata \
    emaigrator_redisdata OTEL_EXPORTER_OTLP_ENDPOINT OTEL_SERVICE_NAME Reconcile; do
    has "$page" "$text"
  done
  finds_nothing grep -nE 'down.* (-v|--volumes)' "$page"
  has README.md "($page)"
  # Each block alone: a reader pastes one at a time.
  blocks=$(grep -cx '```sh' "$page") || true
  [ "$blocks" -ge 4 ] || { echo "only $blocks blocks"; return 1; }
  n=0
  while [ "$n" -lt "$blocks" ]; do
    n=$((n + 1))
    block=$(awk -v want="$n" '/^```sh$/ { n++; on = n == want; next } /^```$/ { on = 0 } on' "$page")
    [ -n "$block" ] || { echo "block $n is empty"; return 1; }
    printf '%s\n' "$block" | sh -n || { echo "block $n does not parse"; return 1; }
    ! printf '%s\n' "$block" | sed '$d' | grep -v '&&$' || { echo "block $n goes on after a line that failed"; return 1; }
  done
}

g111_open_core_boundary_is_one_text() {
  # shellcheck disable=SC2016 # a price, not a variable
  finds_nothing git grep -niE -e stripe -e '\$[0-9]+ (per|a|for) ' -e 'costs \$[0-9]' -e 'per-mailbox base' \
    -e 'multi-tenant orchestration' -- '*.md' .github
  finds_nothing git grep -il stripe -- crates web/src
  has README.md 'Tenant separation by row **is** part of it.'
}

o14_no_ai_vendor_in_the_design() {
  finds_nothing git grep -niE 'kimi|haiku|openai|anthropic' -- '*.md' .github
  # The help of a local model is part of this repository, so no list of hosted-only features names AI.
  for file in README.md CLAUDE.md docs/CONTRIBUTING.md .github/PULL_REQUEST_TEMPLATE.md .github/ISSUE_TEMPLATE/feature_request.md; do
    list=$(tr '\n' ' ' <"$file" | grep -oiE 'hosted[- ]only[^.]*') || { echo "$file has no list that begins with hosted-only"; return 1; }
    ! printf '%s\n' "$list" | grep -w AI || { echo "in $file"; return 1; }
  done
  table=$(awk '/Only in the hosted layer/ { on = 1 } on && !/^\|/ { exit } on' DESIGN.md)
  [ -n "$table" ] || { echo 'DESIGN.md has no table of the hosted layer'; return 1; }
  ! printf '%s\n' "$table" | grep -w AI || { echo 'in DESIGN.md'; return 1; }
}

documents_name_no_part_of_the_old_stack() {
  words='(^|[^a-z0-9])\.NET([^a-z]|$)|(ASP|WireMock)\.NET|dotnet|rabbitmq|redis([^t]|$)|signalr|masstransit|ef core|nginx'
  words="$words|serilog|nuget|ASPNETCORE|questpdf|aws[ ]kms"
  finds_nothing git grep -niE "$words" -- '*.md' NOTICE .github deploy ":!$page" ':!CHANGELOG.md'
}

run_tests \
  g76_readme_says_what_is_not_copied \
  g105_upgrading_page_has_every_step \
  g111_open_core_boundary_is_one_text \
  o14_no_ai_vendor_in_the_design \
  documents_name_no_part_of_the_old_stack

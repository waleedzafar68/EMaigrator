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
  finds_nothing grep -nF 'down -v' "$page"
  has README.md "($page)"
  # Each block alone: a reader pastes one at a time.
  awk '/^```sh$/ { on = 1; n++; next }
    /^```$/ { if (on && close("sh -n") != 0) { print "block " n " does not parse, or is empty"; bad = 1 } on = 0; next }
    on { print | "sh -n" }
    END { if (n < 4) { print "only " n + 0 " blocks"; bad = 1 } exit bad }' "$page"
}

g111_open_core_boundary_is_one_text() {
  # shellcheck disable=SC2016 # a price, not a variable
  finds_nothing grep -nF -e Stripe -e '$20' -e 'per-mailbox base' -e 'Multi-tenant orchestration' DESIGN.md
  has README.md 'Tenant separation by row **is** part of it.'
  finds_nothing git grep -il stripe -- crates web/src
}

o14_no_ai_vendor_in_the_design() {
  finds_nothing git grep -niE 'kimi|haiku|openai|anthropic' -- '*.md' .github
  # The help of a local model is part of this repository, so no list of hosted-only features names AI.
  for file in DESIGN.md CLAUDE.md docs/CONTRIBUTING.md .github/PULL_REQUEST_TEMPLATE.md .github/ISSUE_TEMPLATE/*.md; do
    ! tr '\n' ' ' <"$file" | grep -oiE 'hosted[- ]only[^.]*' | grep -w AI || { echo "in $file"; return 1; }
  done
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

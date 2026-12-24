#!/bin/sh
# Runs crates/engine/tests/sql/contract_test.sql against the shipped migrations and statements.
# Usage: DATABASE_URL=postgres://... scripts/contract-sql.sh      (an empty PostgreSQL 16+ database)
set -eu
: "${DATABASE_URL:?an empty PostgreSQL 16 or later database}"
cd "$(dirname "$0")/../crates/engine"
tmp=$(mktemp -d)
trap 'rm -rf "$tmp"' EXIT
cat migrations/*.sql > "$tmp/schema.sql"
cp tests/sql/contract_test.sql "$tmp/"
for file in src/sql/*.sql; do
  name=$(basename "$file" .sql)
  first=$(head -n 1 "$file")
  if ! printf '%s\n' "$first" | grep -qE "^-- prepare $name(\(.*\))?\$"; then
    echo "$file: line 1 must be: -- prepare $name(<types>)" >&2
    exit 1
  fi
  { echo "${first#-- } as"; tail -n +2 "$file"; echo ';'; } >> "$tmp/statements.sql"
done
want=$(grep -cE "^select pg_temp\.ok\(|^do .*raise notice 'ok  " "$tmp/contract_test.sql")
psql "$DATABASE_URL" -X -v ON_ERROR_STOP=1 -q -f "$tmp/contract_test.sql" > "$tmp/out" 2>&1 || { cat "$tmp/out" >&2; exit 1; }
sed -n 's/.*NOTICE:  \(ok  .*\)/\1/p' "$tmp/out" | tee "$tmp/passed"
got=$(wc -l < "$tmp/passed")
echo "contract-sql: $((got)) of $want checks passed"
[ "$got" -eq "$want" ] && [ "$want" -gt 0 ]

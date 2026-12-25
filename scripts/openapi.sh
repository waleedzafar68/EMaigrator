#!/bin/sh
# Writes openapi.json from the Rust types, and web/src/api/generated.ts from that. Run it after a change of a
# route or a wire type, and commit both files. It needs `npm ci` in web/ first.
set -eu
cd "$(dirname "$0")/.."
text=$(cargo run -q -p emaigrator-server --example openapi)
printf '%s\n' "$text" > openapi.json
web/node_modules/.bin/openapi-typescript openapi.json -o web/src/api/generated.ts

#!/bin/sh
# Writes openapi.json from the Rust types. Run it after a change of a route or a wire type, and commit the file.
set -eu
cd "$(dirname "$0")/.."
text=$(cargo run -q -p emaigrator-server --example openapi)
printf '%s\n' "$text" > openapi.json

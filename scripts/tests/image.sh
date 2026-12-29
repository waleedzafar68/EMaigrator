#!/bin/sh
# Checks what the image promises, on a running container with a database beside it. IMAGE=<tag> takes that image,
# without it the script builds emaigrator:dev first. ONLY=<test> runs one test.
set -eu
cd "$(dirname "$0")/../.."
. scripts/tests/lib.sh

take_image
app=emaigrator-image-$$
db=$app-db
clean_at_end '' "$app"

last_lines() {
  for name in "$db" "$app"; do
    echo "the last lines of $name:"
    docker logs --tail 20 "$name" 2>&1 || true
  done
}

status() { curl -s -m 5 -o /dev/null -w '%{http_code}' "$url$1" || true; }
answers() { [ "$(status "$1")" = 200 ]; }
is_healthy() { [ "$(docker inspect -f '{{.State.Health.Status}}' "$app" 2>/dev/null)" = healthy ]; }
config() { docker image inspect -f "$1" "$IMAGE"; }

g02_image_builds_from_source_and_answers_health() {
  wait_for 60 answers /health
  page=$(curl -fsS -m 5 "$url/")
  echo "$page" | grep -qF '<div id="root">'
  files=$(echo "$page" | grep -oE '/assets/[^"]+')
  for file in $files; do
    [ "$(status "$file")" = 200 ] || { echo "$file is missing"; return 1; }
  done
  # Not "cargo auditable", which only writes the list of crates into the program.
  [ "$(grep -cE 'cargo[ -](audit|deny)([^a-z]|$)' deploy/Dockerfile)" = 0 ]
}

g90_container_runs_as_non_root() {
  [ "$(config '{{.Config.User}}')" = 65532:65532 ]
}

g90_health_command_needs_no_shell() {
  health=$(config '{{json .Config.Healthcheck}}')
  want='{"Test":["CMD","/emaigrator","health"],"Interval":10000000000,"Timeout":5000000000,"StartPeriod":60000000000,"Retries":3}'
  [ "$health" = "$want" ] || { echo "not the health check that is wanted: $health"; return 1; }
  wait_for 60 is_healthy
  # The other half of G-90: a program that hangs ends by itself. The image has no shell to look with.
  threads=$(docker run --rm --name "$app-look" --pid "container:$app" "$postgres" sh -c 'cat /proc/1/task/*/comm')
  echo "$threads" | grep -qx watchdog || { echo "no thread is named watchdog"; return 1; }
  docker stop "$db" >/dev/null
  # The server asks the database at most once a second, and its last good answer counts until then.
  sleep 2
  exits 1 docker exec "$app" /emaigrator health
  # "docker exec" gives 1 for a container that has ended, too.
  [ "$(docker inspect -f '{{.State.Running}}' "$app")" = true ] || { echo "the program has ended"; return 1; }
}

o26_minimal_image_has_all_the_program_needs() {
  exits 127 docker run --rm --name "$app-shell" --entrypoint /bin/sh "$IMAGE" -c true
  files=$(docker export "$app" | tar -tf -)
  if echo "$files" | grep -E '(^|/)(sh|ash|bash|dash|busybox)$'; then return 1; fi
  for file in etc/ssl/certs/ca-certificates.crt licenses/LICENSE licenses/NOTICE; do
    echo "$files" | grep -qxF "$file" || { echo "$file is missing"; return 1; }
  done
  docker cp "$app:/licenses/THIRD-PARTY-LICENSES" - | tar -xOf - | grep -F aws-lc-rs >/dev/null
  # The list of crates inside the program, for a scan of the image. Only "cargo auditable" writes it.
  docker cp "$app:/emaigrator" - | tar -xOf - | grep -aF .dep-v0 >/dev/null || { echo "no list of crates"; return 1; }
  # It runs on a read-only disk and without any privilege.
  limits=$(docker inspect -f '{{.HostConfig.ReadonlyRootfs}} {{.HostConfig.CapDrop}} {{.HostConfig.SecurityOpt}}' "$app")
  [ "$limits" = 'true [ALL] [no-new-privileges]' ] || { echo "the container has more rights than it needs: $limits"; return 1; }
  wait_for 60 is_healthy
  exits 0 docker exec "$app" /emaigrator health
}

g07_binary_prints_the_workspace_version() {
  exits 0 docker run --rm --name "$app-version" "$IMAGE" --version
  version=$(sed -n '/^\[workspace.package]$/,/^$/s/^version = "\(.*\)"$/\1/p' Cargo.toml)
  { [ -n "$version" ] && [ "$said" = "emaigrator $version" ]; } || { echo "not version $version: $said"; return 1; }
}

command_line() {
  docker run --rm --name "$app-cli" --network "$app" -e "EMAIGRATOR_DATABASE__URL=postgres://postgres@$db:5432/cli" \
    -e EMAIGRATOR_DATABASE__PASSWORD -e EMAIGRATOR_SECRETS__MASTER_KEY "$IMAGE" "$@"
}
standard_error() { { "$@" >/dev/null; } 2>&1; }

ops_new_12_command_line_runs_from_the_image() {
  # Empty: the server has filled the other one already.
  docker exec "$db" createdb -h 127.0.0.1 -U postgres cli
  exits 0 command_line migrate
  # Only a database that was asked can say this.
  exits 7 standard_error command_line status --id 00000000-0000-7000-8000-000000000000
  says 'No migration with id 00000000-0000-7000-8000-000000000000.'
}

# The version that the other jobs of the CI test with.
postgres=$(sed -n 's/^ *image: \(postgres:.*\)/\1/p' .github/workflows/ci.yml | head -n 1)
POSTGRES_PASSWORD=$(openssl rand -hex 16)
EMAIGRATOR_DATABASE__PASSWORD=$POSTGRES_PASSWORD
EMAIGRATOR_SECRETS__MASTER_KEY=$(openssl rand -base64 32)
export POSTGRES_PASSWORD EMAIGRATOR_DATABASE__PASSWORD EMAIGRATOR_SECRETS__MASTER_KEY

docker network create "$app" >/dev/null
docker run -d --name "$db" --network "$app" -e POSTGRES_PASSWORD "$postgres" >/dev/null
# -h: the server that sets up the database listens on the socket only.
wait_for 60 docker exec "$db" pg_isready -q -h 127.0.0.1 -U postgres
docker run -d --name "$app" --network "$app" -p 127.0.0.1::8080 \
  --read-only --cap-drop ALL --security-opt no-new-privileges \
  -e "EMAIGRATOR_DATABASE__URL=postgres://postgres@$db:5432/postgres" \
  -e EMAIGRATOR_DATABASE__PASSWORD -e EMAIGRATOR_SECRETS__MASTER_KEY "$IMAGE" >/dev/null
# Without a port the program has ended already: then the tests fail and show its last lines.
url=http://$(docker port "$app" 8080 || true)

# The one about the health command stops the database, so it is the last.
run_tests \
  g02_image_builds_from_source_and_answers_health \
  g90_container_runs_as_non_root \
  o26_minimal_image_has_all_the_program_needs \
  g07_binary_prints_the_workspace_version \
  ops_new_12_command_line_runs_from_the_image \
  g90_health_command_needs_no_shell

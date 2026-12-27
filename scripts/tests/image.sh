#!/bin/sh
# Checks what the image promises, on a running container with a database beside it. IMAGE=<tag> takes that image,
# without it the script builds emaigrator:dev first. ONLY=<test> runs one test.
set -eu
cd "$(dirname "$0")/../.."
. scripts/tests/lib.sh

if [ -z "${IMAGE:-}" ]; then
  IMAGE=emaigrator:dev
  docker build -f deploy/Dockerfile -t "$IMAGE" .
fi

app=emaigrator-image-$$
db=$app-db
clean() {
  # -v: the image of PostgreSQL makes a volume without a name.
  docker rm -fv "$app" "$db" >/dev/null 2>&1 || true
  docker network rm "$app" >/dev/null 2>&1 || true
}
trap clean EXIT
trap 'exit 130' HUP INT TERM

# wait_for <seconds> <command...>
wait_for() {
  left=$1
  shift
  until "$@"; do
    left=$((left - 1))
    [ "$left" -gt 0 ] || { echo "not within the time: $*"; docker logs --tail 20 "$app"; return 1; }
    sleep 1
  done
}

status() { curl -s -m 5 -o /dev/null -w '%{http_code}' "$url$1" || true; }
answers() { [ "$(status "$1")" = 200 ]; }
is_healthy() { [ "$(docker inspect -f '{{.State.Health.Status}}' "$app" 2>/dev/null)" = healthy ]; }
config() { docker image inspect -f "$1" "$IMAGE"; }

# exits <code> <command...>
exits() {
  want=$1
  shift
  code=0
  "$@" || code=$?
  [ "$code" -eq "$want" ] || { echo "exit code $code and not $want: $*"; return 1; }
}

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
  [ "$(config '{{json .Config.Healthcheck.Test}}')" = '["CMD","/emaigrator","health"]' ]
  wait_for 60 is_healthy
  # The other half of G-90: a program that hangs ends by itself. The image has no shell to look with.
  threads=$(docker run --rm --pid "container:$app" "$postgres" sh -c 'cat /proc/1/task/*/comm')
  echo "$threads" | grep -qx watchdog || { echo "no thread is named watchdog"; return 1; }
  docker stop "$db" >/dev/null
  # The server asks the database at most once a second, and its last good answer counts until then.
  sleep 2
  exits 1 docker exec "$app" /emaigrator health
}

o26_minimal_image_has_all_the_program_needs() {
  exits 127 docker run --rm --entrypoint /bin/sh "$IMAGE" -c true
  files=$(docker export "$app" | tar -tf -)
  if echo "$files" | grep -E '(^|/)(sh|ash|bash|dash|busybox)$'; then return 1; fi
  for file in etc/ssl/certs/ca-certificates.crt licenses/LICENSE licenses/NOTICE; do
    echo "$files" | grep -qxF "$file" || { echo "$file is missing"; return 1; }
  done
  docker cp "$app:/licenses/THIRD-PARTY-LICENSES" - | tar -xOf - | grep -F aws-lc-rs >/dev/null
  # It runs on a read-only disk and without any privilege.
  wait_for 60 is_healthy
  exits 0 docker exec "$app" /emaigrator health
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
  -e EMAIGRATOR_LISTEN=0.0.0.0:8080 -e "EMAIGRATOR_DATABASE__URL=postgres://postgres@$db:5432/postgres" \
  -e EMAIGRATOR_DATABASE__PASSWORD -e EMAIGRATOR_SECRETS__MASTER_KEY "$IMAGE" >/dev/null
# Without a port the program has ended already: then the tests fail and show its last lines.
url=http://$(docker port "$app" 8080 || true)

# The one about the health command stops the database, so it is the last.
run_tests \
  g02_image_builds_from_source_and_answers_health \
  g90_container_runs_as_non_root \
  o26_minimal_image_has_all_the_program_needs \
  g90_health_command_needs_no_shell

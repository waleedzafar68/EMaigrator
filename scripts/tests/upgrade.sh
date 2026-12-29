#!/bin/sh
# Runs the commands of docs/UPGRADING.md with real Docker, as a reader pastes them: block by block, taken from the page.
# All in a clone of its own, with containers of its own. IMAGE=<tag> takes that image, without it the script builds
# emaigrator:dev first. ONLY=<test> runs one test. Needs the whole history and the port 3000.
set -eu
cd "$(dirname "$0")/../.."
. scripts/tests/lib.sh

if python3 -c 'import socket; socket.create_connection(("localhost", 3000), 2)' 2>/dev/null; then
  echo "Port 3000 is in use, and the page needs it: stop that program first." >&2
  exit 2
fi
take_image
top=$PWD
page=$top/docs/UPGRADING.md
web=http://localhost:3000
work=$(mktemp -d)
export COMPOSE_PROJECT_NAME=emaigrator-upgrade-$$
clean_at_end "$work" "$COMPOSE_PROJECT_NAME"

# A variable of the shell wins over deploy/.env, and the reader has none of these.
unset POSTGRES_USER POSTGRES_DB POSTGRES_PASSWORD SECRET_MASTER_KEY EMAIGRATOR_VERSION WEB_BIND WEB_PORT WEB_ORIGIN \
  TRUSTED_PROXIES DOMAIN COMPOSE_PROFILES COMPOSE_FILE COMPOSE_ENV_FILES
export EMAIGRATOR_IMAGE="${IMAGE%:*}"
# For v0.1.0: the database image that 0.2.0 has too, a port that is free, and what is left of a run that was killed
# must not come back with Docker.
POSTGRES_IMAGE=$(sed -n 's/^ *image: \(postgres:.*\)/\1/p' deploy/docker-compose.yml)
POSTGRES_PORT=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
RESTART_POLICY=no
export POSTGRES_IMAGE POSTGRES_PORT RESTART_POLICY

# The place that the reader's clone comes from: v0.1.0 as it is, and the files on this disk as v0.2.0.
# Without the clean-up that git starts by itself in the background: it moves files away under a clone that is running.
export GIT_CONFIG_GLOBAL="$work/gitconfig"
printf '%s\n' '[user]' 'name = test' 'email = test@example.com' '[maintenance]' 'auto = false' '[gc]' 'auto = 0' >"$GIT_CONFIG_GLOBAL"
copy_to "$work/origin"
git init -q "$work/origin"
(
  cd "$work/origin"
  git add -Af
  git commit -qm v0.2.0
  git update-ref refs/tags/v0.2.0 HEAD
  # The commit of v0.1.0. Its tag is withdrawn, but a reader who has that version has the tag too.
  git fetch -q --no-tags "$top" 2cb30137735d4a931bdb7928a7f6463ae4b79629:refs/tags/v0.1.0
)

# In front of each block. Everything goes to the real docker, with three exceptions:
# - "pull": the image under test is in no registry, so only an image that is missing here is pulled.
# - A plain "up -d", which only v0.1.0 has: starts its database alone. Its other images are not tested here, and their
#   ports can be in use.
# - "pg_dump" with CUT set: gives a backup that is cut off, and no error.
# shellcheck disable=SC2016 # for the shell of the block
docker='docker() {
  case $* in
    *" pull") command docker "$@" --policy missing ;;
    *" pg_dump "*) if [ -n "${CUT:-}" ]; then command docker "$@" | head -c 1000; else command docker "$@"; fi ;;
    *" up -d") command docker "$@" --wait postgres ;;
    *) command docker "$@" ;;
  esac
}
'

compose() { docker compose -f deploy/docker-compose.yml "$@"; }

# block <heading> <number>: prints this sh block of the page, counted from the heading to the next one.
block() {
  awk -v heading="$1" -v want="$2" '
    /^```/ { code = !code; hit = code && on && $0 == "```sh" && ++n == want; next }
    !code && /^#+ / { sub(/^#+ /, ""); on = $0 == heading }
    hit' "$page"
}

# pasted <exit code> <heading> <number>
pasted() {
  text=$(block "$2" "$3")
  [ -n "$text" ] || { echo "the page has no block $3 under \"$2\""; return 1; }
  code=0
  said=$(sh -c "$docker$text" 2>&1 </dev/null) || code=$?
  [ "$code" -eq "$1" ] || {
    printf '%s\n' "\"$2\", block $3, ends with $code and not $1:" "$text" "It says:" "$said"
    compose logs --tail 20 2>&1 || true
    return 1
  }
}

twice() {
  pasted 0 "$@"
  pasted 0 "$@" || { echo "pasted for the second time"; return 1; }
}

# taken <file> <heading> <number>: the block stops when it would move a settings file to a name that is in use.
taken() {
  echo SECRET_MASTER_KEY=of-another-installation >"$1"
  stopped=yes
  pasted 1 "$2" "$3" || stopped=no
  grep -qsx SECRET_MASTER_KEY=of-another-installation "$1" ||
    { echo "$1 held the key of another installation, and the block did not leave it alone"; return 1; }
  [ "$stopped" = yes ] || { echo "the block did not move the settings file, and ends as if all was well"; return 1; }
  # What the page says then: give that file another name.
  mv "$1" ../other.env
}

# reader <tag>: a new clone with this version, and nothing in Docker.
reader() {
  # What the test before left. In a shell of its own, because "clean" switches Ctrl+C off.
  (folder=; clean)
  rm -rf "$work/clone" "$work/cookies"
  git clone -q "$work/origin" "$work/clone"
  cd "$work/clone"
  git checkout -q "$1"
}

# The version that setup.sh wrote is not released yet.
use_image() {
  sed "s/^EMAIGRATOR_VERSION=.*/EMAIGRATOR_VERSION=${IMAGE##*:}/" deploy/.env >../env
  cat ../env >deploy/.env
}

key_of() { sed -n 's/^SECRET_MASTER_KEY=//p' "$1"; }

api() {
  path=$1
  shift
  curl -fsS -m 10 -b ../cookies -c ../cookies -H "Origin: $web" -H 'Content-Type: application/json' "$@" "$web/api/v1$path"
}

# The first admin, and one draft.
first_admin() {
  account="\"email\":\"admin@example.com\",\"password\":\"$(openssl rand -hex 16)\""
  api /auth/register -d "{\"code\":\"$(setup_code -f deploy/docker-compose.yml)\",$account}" >/dev/null
  draft=$(api /migrations -X POST | jq -r .id)
  admin_and_draft
}

admin_and_draft() {
  api /auth/login -d "{$account}" >/dev/null || { echo "the admin cannot sign in"; return 1; }
  found=$(api "/migrations/$draft" | jq -r .id)
  { [ "${#draft}" = 36 ] && [ "$found" = "$draft" ]; } || { echo "the draft was \"$draft\" and is \"$found\""; return 1; }
}

# runs <services>: these and no others of this project.
runs() {
  running=$(docker ps -f "label=com.docker.compose.project=$COMPOSE_PROJECT_NAME" \
    --format '{{.Label "com.docker.compose.service"}}' | sort | xargs)
  [ "$running" = "$1" ] || { echo "\"$running\" runs, and not \"$1\""; return 1; }
}

new_version_answers() {
  answer=$(curl -fsS -m 10 "$web/health") || true
  [ "$answer" = '{"status":"ok"}' ] || { echo "/health answers: $answer"; return 1; }
  runs 'emaigrator postgres'
}

old_row_is_there() {
  row=$(compose exec -T postgres psql -U emaigrator -Atc 'SELECT "MigrationId" FROM "__EFMigrationsHistory"' </dev/null) || true
  [ "$row" = 20260101000000_Old ] || { echo "the old database holds: $row"; return 1; }
}

# nothing_lost <key>: this key is in use, each master key is in one file, and both backups are what they were.
nothing_lost() {
  [ "$(key_of deploy/.env)" = "$1" ] || { echo "deploy/.env has the key of the other version"; return 1; }
  for key in "$old_key" "$new_key"; do
    [ "$(cat deploy/.env deploy/.env.v0.* | grep -cxF "SECRET_MASTER_KEY=$key")" = 1 ] ||
      { echo "a master key is not in one file: $(grep -c . deploy/.env deploy/.env.v0.*)"; return 1; }
  done
  [ "$(cksum emaigrator-v0.1.0.dump emaigrator.dump)" = "$backups" ] || { echo "a backup has changed"; return 1; }
}

# From v0.1.0 with a backup to 0.2.0.
there() {
  twice 'From v0.1.0' 2
  runs ''
  pasted 0 'From v0.1.0' 3
  use_image
  pasted 0 'From v0.1.0' 3
  twice 'From v0.1.0' 4
  new_version_answers
}

back() {
  twice 'Back to v0.1.0' 1
  runs postgres
  old_row_is_there
  nothing_lost "$old_key"
}

g105_upgrade_from_v0_1_0_works_as_written() {
  reader v0.1.0
  old_key=$(openssl rand -base64 32)
  sed "s|^SECRET_MASTER_KEY=.*|SECRET_MASTER_KEY=$old_key|" deploy/.env.example >deploy/.env

  # No database runs, so there is no backup, and no file may look like one.
  pasted 1 'From v0.1.0' 1
  [ ! -e emaigrator-v0.1.0.dump ] || { echo "the backup failed, and its file has the name of a whole one"; return 1; }

  exits 0 compose up -d --wait postgres
  exits 0 compose exec -T postgres psql -U emaigrator -v ON_ERROR_STOP=1 -c 'CREATE TABLE "__EFMigrationsHistory"
    ("MigrationId" text PRIMARY KEY, "ProductVersion" text NOT NULL)' \
    -c "INSERT INTO \"__EFMigrationsHistory\" VALUES ('20260101000000_Old', '10.0.0')"
  pasted 1 'From v0.1.0' 2
  runs postgres

  # 0.2.0 is checked out too early.
  git checkout -q v0.2.0
  pasted 1 'From v0.1.0' 1
  twice 'From v0.1.0' 5
  old_row_is_there
  # The clone of the reader is older than 0.2.0.
  git tag -d v0.2.0 >/dev/null

  export CUT=yes
  pasted 1 'From v0.1.0' 1
  unset CUT
  [ ! -e emaigrator-v0.1.0.dump ] || { echo "a backup that is cut off has the name of a whole one"; return 1; }
  pasted 0 'From v0.1.0' 1
  compose exec -T postgres pg_restore -f - <emaigrator-v0.1.0.dump | grep 20260101000000_Old >/dev/null ||
    { echo "the backup does not hold the row"; return 1; }
  first=$(cksum emaigrator-v0.1.0.dump)
  pasted 1 'From v0.1.0' 1
  [ "$(cksum emaigrator-v0.1.0.dump)" = "$first" ] || { echo "the second paste replaced the backup"; return 1; }

  taken deploy/.env.v0.1.0 'From v0.1.0' 2
  there
  docker volume inspect "${COMPOSE_PROJECT_NAME}_pgdata" >/dev/null
  new_key=$(key_of deploy/.env)
  # Both files of 0.2.0 are there: the one in use stays.
  printf '%s\n' SECRET_MASTER_KEY=of-another-installation EMAIGRATOR_VERSION=0.2.0 >deploy/.env.v0.2.0
  pasted 0 'From v0.1.0' 3
  [ "$(key_of deploy/.env)" = "$new_key" ] || { echo "the block that gets 0.2.0 replaced deploy/.env"; return 1; }
  mv deploy/.env.v0.2.0 ../other.env
  # The stop block once more, when 0.2.0 is there already: its file keeps its name.
  pasted 0 'From v0.1.0' 2
  [ "$(key_of deploy/.env)" = "$new_key" ] || { echo "the stop block moved the settings of 0.2.0 away"; return 1; }
  pasted 0 'From v0.1.0' 4
  first_admin
  pasted 0 'Back up' 1
  backups=$(cksum emaigrator-v0.1.0.dump emaigrator.dump)
  nothing_lost "$new_key"

  taken deploy/.env.v0.2.0 'Back to v0.1.0' 1
  back
  taken deploy/.env.v0.1.0 'Back to v0.1.0' 1

  taken deploy/.env.v0.1.0 'Back to v0.1.0' 2
  twice 'Back to v0.1.0' 2
  new_version_answers
  admin_and_draft
  nothing_lost "$new_key"
  taken deploy/.env.v0.2.0 'Back to v0.1.0' 2

  # And once more by the first way.
  back
  there
  admin_and_draft
  nothing_lost "$new_key"
}

g105_backup_and_restore_works_as_written() {
  reader v0.2.0
  exits 0 sh scripts/setup.sh
  use_image
  exits 0 compose up -d --wait
  first_admin
  key=$(key_of deploy/.env)

  pasted 0 'Back up' 1
  first=$(cksum <emaigrator.dump)
  export CUT=yes
  pasted 1 'Back up' 1
  unset CUT
  pasted 0 'Back up' 1
  second=$(cksum <emaigrator.dump)

  twice Upgrade 1
  twice Upgrade 2
  new_version_answers

  # A backup that is cut off must not cost the database.
  mv emaigrator.dump ../whole.dump
  head -c 1000 ../whole.dump >emaigrator.dump
  pasted 1 'Go back' 1
  pasted 1 'Go back' 2
  admin_and_draft || { echo "after \"Go back\" with a backup that is cut off"; return 1; }
  mv ../whole.dump emaigrator.dump

  # As on another computer: the files are there, and the database is empty.
  exits 0 compose down
  pasted 1 'Back up' 1
  exits 0 docker volume rm "${COMPOSE_PROJECT_NAME}_db"
  twice 'Go back' 3
  if api /auth/login -d "{$account}" >/dev/null 2>&1; then echo "the database is not empty"; return 1; fi

  twice 'Go back' 1
  twice 'Go back' 2
  twice 'Go back' 3
  new_version_answers
  admin_and_draft
  { [ "$(cksum <emaigrator.dump)" = "$second" ] && [ "$(cksum <"$(echo emaigrator-2*.dump)")" = "$first" ]; } ||
    { echo "a backup has changed: $(ls emaigrator*)"; return 1; }
  [ "$(key_of deploy/.env)" = "$key" ] || { echo "the master key has changed"; return 1; }
}

# A new block of the page needs its place in a test.
blocks=$(grep -cE '^ *```[a-z]' "$page") || true
[ "$blocks" = 13 ] || { echo "the page has $blocks blocks, and this script knows 13" >&2; exit 1; }

run_tests \
  g105_upgrade_from_v0_1_0_works_as_written \
  g105_backup_and_restore_works_as_written

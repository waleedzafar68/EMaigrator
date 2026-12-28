#!/bin/sh
# Checks the compose stack: first what Compose reads in the files, then running containers. All in a copy of the
# clone. IMAGE=<tag> takes that image, without it the script builds emaigrator:dev first. ONLY=<test> runs one test.
set -eu
cd "$(dirname "$0")/../.."
. scripts/tests/lib.sh

take_image
top=$PWD
work=$(mktemp -d)
export COMPOSE_PROJECT_NAME=emaigrator-test-$$
clean_at_end "$work" "$COMPOSE_PROJECT_NAME"
copy_to "$work/clone"
# Compose reads the .env of the current folder too.
cd "$work/clone"

# A variable of the shell wins over deploy/.env.
unset POSTGRES_PASSWORD SECRET_MASTER_KEY EMAIGRATOR_IMAGE EMAIGRATOR_VERSION WEB_BIND WEB_PORT WEB_ORIGIN \
  TRUSTED_PROXIES DOMAIN COMPOSE_PROFILES COMPOSE_FILE COMPOSE_ENV_FILES

key=$(openssl rand -base64 32)
account_password=$(openssl rand -hex 16)
port=$(python3 -c 'import socket; s = socket.socket(); s.bind(("127.0.0.1", 0)); print(s.getsockname()[1])')
# Ports 80 and 443 can be in use on this computer, and nobody else shall reach a test.
# "no": what is left of a run that was killed must not come back with Docker.
cat >../ports.yml <<'YML'
services:
  postgres: { restart: "no" }
  emaigrator: { restart: "no" }
  caddy: { restart: "no", ports: !override ["127.0.0.1::80", "127.0.0.1::443"] }
YML

compose() { docker compose -f deploy/docker-compose.yml "$@"; }
# For all that runs.
stack() { compose -f ../ports.yml "$@"; }

# settings [<line>...]: writes deploy/.env with what a start needs, and these lines.
settings() {
  printf '%s\n' "POSTGRES_PASSWORD='p@ss/w;o#r \$d'" "SECRET_MASTER_KEY=$key" \
    "EMAIGRATOR_IMAGE=${IMAGE%:*}" "EMAIGRATOR_VERSION=${IMAGE##*:}" "$@" >deploy/.env
}

last_lines() { stack logs --tail 20 2>&1 || true; }

# up [<line>...]: the stack with these lines in deploy/.env. The same lines again change nothing.
up() {
  settings "WEB_PORT=$port" "$@"
  exits 0 stack up -d --wait || { last_lines; return 1; }
}

up_https() {
  up COMPOSE_PROFILES=https DOMAIN=localhost WEB_ORIGIN=https://localhost TRUSTED_PROXIES=172.16.0.0/12,192.168.0.0/16
  wait_for 30 https_answers
}

# Only curl gets the certificate of Caddy, not this computer.
https_answers() {
  stack exec -T caddy cat /data/caddy/pki/authorities/local/root.crt >../root.crt 2>/dev/null &&
    [ "$(web -o /dev/null -w '%{http_code}' https://localhost/health)" = 200 ]
}

# web <curl options> <address>: "localhost" on the ports that this run has.
web() {
  if [ -e ../root.crt ]; then
    set -- --cacert ../root.crt --connect-to "localhost:443:$(stack port caddy 443)" \
      --connect-to "localhost:80:$(stack port caddy 80)" "$@"
  fi
  curl -s -m 10 "$@"
}

# sign_in <origin>: prints the headers of the answer and keeps the cookie. The first call makes the account.
sign_in() {
  account="\"email\":\"admin@example.com\",\"password\":\"$account_password\""
  code=$(setup_code -f deploy/docker-compose.yml)
  for try in "register {\"code\":\"$code\",$account}" "login {$account}"; do
    head=$(web -D - -o /dev/null -c ../cookies -H "Origin: $1" -H 'Content-Type: application/json' \
      -d "${try#* }" "$1/api/v1/auth/${try%% *}")
    case $head in HTTP/*' 20'[01]*) echo "$head"; return ;; esac
  done
  echo "no sign-in: $head" >&2
  return 1
}

# refuses_to_serve [<option>...]: "serve" ends with code 7. Not in the foreground: a server that starts never ends.
refuses_to_serve() {
  one=$(stack run -d --no-deps "$@" emaigrator serve 2>/dev/null)
  wait_for 30 serve_has_ended
  said=$(docker logs "$one" 2>&1)
  code=$(docker inspect -f '{{.State.ExitCode}}' "$one")
  docker rm -f "$one" >/dev/null
  [ "$code" = 7 ] || { echo "exit code $code and not 7: $said"; return 1; }
}

serve_has_ended() { [ "$(docker inspect -f '{{.State.Status}}' "$one")" = exited ]; }

g80_no_start_without_secrets() {
  rm -f deploy/.env
  exits 1 compose config
  says scripts/setup
  # Compose names one missing variable, not always the same one. So here only one is missing.
  for name in POSTGRES_PASSWORD SECRET_MASTER_KEY; do
    settings
    sed "/^$name=/d" deploy/.env >../env
    mv ../env deploy/.env
    exits 1 compose config
    says "required variable $name is missing a value: run scripts/setup first"
  done
}

ops_new_10_unedited_example_stops_with_a_clear_message() {
  cp deploy/.env.example deploy/.env
  exits 1 compose config
  says 'is missing a value: '
  says scripts/setup
}

g81_only_the_web_port_is_published() {
  settings
  ports=$(compose config --format json | jq -c '[.services[].ports[]? | [.host_ip, .published, .target]]')
  [ "$ports" = '[["127.0.0.1","3000",8080]]' ] || { echo "other ports: $ports"; return 1; }
}

ops_new_11_app_port_stays_local_beside_the_proxy() {
  settings
  ports=$(compose --profile https config --format json |
    jq -c '[.services | to_entries[] | .key as $name | .value.ports[]? | [$name, .host_ip, .published, .target]] | sort')
  want='[["caddy",null,"443",443],["caddy",null,"80",80],["emaigrator","127.0.0.1","3000",8080]]'
  [ "$ports" = "$want" ] || { echo "other ports: $ports"; return 1; }
}

ops_new_20_any_setting_reaches_the_container() {
  settings EMAIGRATOR_SMTP__HOST=smtp.example.com
  host=$(compose config --format json | jq -r .services.emaigrator.environment.EMAIGRATOR_SMTP__HOST)
  [ "$host" = smtp.example.com ] || { echo "the container gets: $host"; return 1; }
}

o20_images_are_pinned_and_match_ci() {
  settings
  compose --profile https config --format json >../config.json
  [ "$(jq '[.services[] | select(has("build"))] | length' ../config.json)" = 0 ] || { echo "a service has build"; return 1; }
  images=$(jq -r '.services | del(.emaigrator)[].image' ../config.json)
  for image in $images; do
    echo "$image" | grep -qEx '[a-z]+:[0-9]+\.[0-9.]+-alpine@sha256:[0-9a-f]{64}' || { echo "not pinned: $image"; return 1; }
  done
  postgres=$(jq -r .services.postgres.image ../config.json)
  ci=$(sed -n 's/^ *image: \(postgres:.*\)/\1/p' .github/workflows/ci.yml | sort -u)
  [ "$ci" = "$postgres" ] || { echo "ci.yml tests with: $ci"; return 1; }
  # image.sh reads it in ci.yml.
  if grep -nE 'postgres:[a-z0-9]' scripts/tests/image.sh; then echo "image.sh names a version of its own"; return 1; fi
}

the_stack_keeps_its_data_and_its_limits() {
  settings WEB_BIND=127.0.0.2 TRUSTED_PROXIES=10.0.0.0/8 DOMAIN=mail.example.com
  compose --profile https config --format json >../config.json
  wrong=$(jq -r --arg project "$COMPOSE_PROJECT_NAME" '
    def volumes: [.volumes[]? | [.type, .source, .target]];
    .volumes as $volumes | .services | {
      "volume of postgres": (.postgres | volumes == [["volume", "db", "/var/lib/postgresql/data"]]),
      "volume of caddy": (.caddy | volumes == [["volume", "caddy", "/data"]]),
      "names of the volumes": ($volumes | map_values(.name) == {db: "\($project)_db", caddy: "\($project)_caddy"}),
      "read_only": (.emaigrator.read_only == true),
      "cap_drop": (.emaigrator.cap_drop == ["ALL"]),
      "security_opt": (.emaigrator.security_opt == ["no-new-privileges:true"]),
      "stop_grace_period": (.emaigrator.stop_grace_period == "40s"),
      "restart": ([.[].restart] == ["unless-stopped", "unless-stopped", "unless-stopped"]),
      "logging": ([.[].logging | [.driver, .options["max-size"], .options["max-file"]]] | unique == [["json-file", "10m", "3"]]),
      "command of caddy": (.caddy.command == ["caddy", "reverse-proxy", "--from", "mail.example.com", "--to", "emaigrator:8080"]),
      "user of emaigrator, which the image sets": (.emaigrator.user == null),
      "caddy waits for emaigrator": (.caddy.depends_on.emaigrator.condition == "service_healthy"),
      "emaigrator waits for postgres": (.emaigrator.depends_on.postgres.condition == "service_healthy"),
      "TRUSTED_PROXIES": (.emaigrator.environment.EMAIGRATOR_TRUSTED_PROXIES == "10.0.0.0/8"),
      "WEB_BIND": ([.emaigrator.ports[].host_ip] == ["127.0.0.2"]),
      "health check of postgres, over TCP": (.postgres.healthcheck.test[0:4] == ["CMD", "pg_isready", "-h", "127.0.0.1"]),
      "health check of emaigrator": (.emaigrator.healthcheck.test == ["CMD", "/emaigrator", "health"]),
      "no more rights for emaigrator": (.emaigrator | .privileged != true and .cap_add == null and .volumes == null),
      "health check of caddy, over its network": (.caddy.healthcheck.test ==
        ["CMD", "wget", "-q", "--spider", "http://emaigrator:8080/health/live"])
    } | to_entries[] | select(.value | not).key' ../config.json)
  [ -z "$wrong" ] || { echo "not as it must be: $wrong"; return 1; }
}

ops_new_19_any_character_works_in_the_password() {
  up
  answer=$(curl -s -m 10 -o /dev/null -w '%{http_code}' "http://localhost:$port/health")
  [ "$answer" = 200 ] || { echo "/health answers $answer"; last_lines; return 1; }
}

g83_sign_in_lasts_on_http_localhost_and_on_https() {
  up
  head=$(sign_in "http://localhost:$port")
  echo "$head" | grep -qi '^set-cookie: emaigrator=' || { echo "$head"; return 1; }
  if echo "$head" | grep -i '^set-cookie:.*; *secure'; then echo "a browser drops this cookie on http"; return 1; fi
  answer=$(curl -s -m 10 -b ../cookies -o /dev/null -w '%{http_code}' "http://localhost:$port/api/v1/auth/me")
  [ "$answer" = 200 ] || { echo "signed in, and /auth/me answers $answer"; return 1; }
  # The account is still there after "down": else the program asks for the first one again.
  exits 0 stack down
  up
  [ -z "$(setup_code -f deploy/docker-compose.yml)" ] || { echo "after down and up the account is gone"; return 1; }

  up_https
  head=$(sign_in https://localhost)
  echo "$head" | grep -qi '^set-cookie: __Host-emaigrator=.*; *secure' || { echo "$head"; return 1; }
  answer=$(web -b ../cookies -o /dev/null -w '%{http_code}' https://localhost/api/v1/auth/me)
  [ "$answer" = 200 ] || { echo "signed in on https, and /auth/me answers $answer"; return 1; }

  settings WEB_ORIGIN=http://server.example.com
  refuses_to_serve
  says public_url
}

f11_https_profile_serves_the_app_and_live_events() {
  up_https
  web https://localhost/ | grep -qF '<div id="root">' || { echo "no page on https"; return 1; }
  moved=$(web -o /dev/null -w '%{http_code} %{redirect_url}' http://localhost/) || true
  case $moved in 30[1278]' https://localhost/') ;; *) echo "http answers: $moved"; return 1 ;; esac
  sign_in https://localhost >/dev/null
  id=$(web -b ../cookies -X POST -H 'Origin: https://localhost' https://localhost/api/v1/migrations | jq -r .id)
  code=0
  events=$(web -N -m 2 -b ../cookies "https://localhost/api/v1/events?migrationId=$id") || code=$?
  # 28: curl itself has ended the open connection, after 2 s.
  [ "$code" = 28 ] || { echo "the stream has ended: $code $events"; return 1; }
  echo "$events" | grep -qx 'event: snapshot' || { echo "no snapshot within 2 s: $events"; return 1; }
}

ops_new_21_checks_run_with_an_env_file_and_cover_every_service() {
  up_https
  exits 0 stack --profile https up -d --wait
  running=$(stack ps --services --status running | sort | tr '\n' ' ')
  all=$(stack --profile https config --services | sort | tr '\n' ' ')
  [ "$running" = 'caddy emaigrator postgres ' ] && [ "$running" = "$all" ] || { echo "$running, and not $all"; return 1; }
}

core_new_5_no_key_is_shipped_and_no_public_key_is_accepted() {
  exits 1 git -C "$top" grep -nE '[A-Za-z0-9+/]{43}=' -- deploy
  settings
  for value in '' change-me-base64-encoded-32-byte-key "$(printf %043d 0 | tr 0 A)="; do
    refuses_to_serve -e "EMAIGRATOR_SECRETS__MASTER_KEY=$value"
    # An empty value counts as not set, and then the text can name the whole section.
    if [ -n "$value" ]; then says secrets.master_key; else says secrets; fi
  done
}

ops_new_20_key_vault_settings_reach_the_program() {
  settings EMAIGRATOR_SECRETS__MODE=AzureKeyVault EMAIGRATOR_SECRETS__KEY_URL=not-an-address AZURE_CLIENT_ID=id-1
  id=$(compose config --format json | jq -r .services.emaigrator.environment.AZURE_CLIENT_ID)
  [ "$id" = id-1 ] || { echo "the container gets: $id"; return 1; }
  refuses_to_serve
  # Without the setting the program names it too: "is missing".
  says 'secrets.key_url: must be the address of a key'
  case $said in *secrets.master_key*) echo "asks for the local key: $said"; return 1 ;; esac
}

ops_new_22_build_context_holds_no_secret_and_no_build_output() {
  for file in deploy/.env id_rsa web/node_modules/x web/dist/x crates/core/target/x; do
    mkdir -p "$(dirname "$file")"
    echo decoy >"$file"
  done
  printf 'FROM scratch\nCOPY . /\n' | exits 0 docker buildx build -f - --output type=local,dest=../context .
  if grep -rlx decoy ../context; then echo "these files enter the build"; return 1; fi
  for file in Cargo.lock crates/emaigrator/src/main.rs; do
    [ -f "../context/$file" ] || { echo "$file does not enter the build"; return 1; }
  done
  [ "$(git -C "$top" ls-files '*.dockerignore')" = .dockerignore ] || { echo "more than one .dockerignore"; return 1; }
}

# First what needs no container. The one with the decoys leaves them in the copy, so it is the last.
run_tests \
  g80_no_start_without_secrets \
  ops_new_10_unedited_example_stops_with_a_clear_message \
  g81_only_the_web_port_is_published \
  ops_new_11_app_port_stays_local_beside_the_proxy \
  ops_new_20_any_setting_reaches_the_container \
  o20_images_are_pinned_and_match_ci \
  the_stack_keeps_its_data_and_its_limits \
  ops_new_19_any_character_works_in_the_password \
  g83_sign_in_lasts_on_http_localhost_and_on_https \
  f11_https_profile_serves_the_app_and_live_events \
  ops_new_21_checks_run_with_an_env_file_and_cover_every_service \
  core_new_5_no_key_is_shipped_and_no_public_key_is_accepted \
  ops_new_20_key_vault_settings_reach_the_program \
  ops_new_22_build_context_holds_no_secret_and_no_build_output

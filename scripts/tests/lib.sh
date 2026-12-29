# shellcheck shell=sh
# For the scripts beside this file, which read it with ".".

# In a git hook they name the repository of the hook, and the "git init", "commit" and "tag" of a test would go there.
# shellcheck disable=SC2046 # a list of names
unset $(git rev-parse --local-env-vars)

# run_tests name...: runs each function in a shell of its own and prints "ok   name" or "FAIL name", then the
# count. ONLY=name runs one. Fails when a test failed or none ran. Never call it inside "if" or before "||":
# there the shell ignores "set -e", and no test could fail.
run_tests() {
  set +e
  ok=0
  bad=0
  for t in "$@"; do
    [ "${ONLY:-$t}" = "$t" ] || continue
    ( set -eu; "$t" )
    # shellcheck disable=SC2181 # "if ( ... )" would switch "set -e" off
    if [ $? -eq 0 ]; then echo "ok   $t"; ok=$((ok + 1)); else echo "FAIL $t"; bad=$((bad + 1)); fi
  done
  echo "$ok ok, $bad failed"
  # On again for the caller: else a line after this call would hide a failed test.
  set -e
  [ "$ok" -gt 0 ] && [ "$bad" -eq 0 ]
}

# clean_at_end <folder> <name>: at the end of the script, also after Ctrl+C, the folder goes, and all that Docker has
# under this name or a longer one ("name-db", "name_default"). Either may be empty.
clean_at_end() {
  folder=$1
  made=$2
  trap 'clean || true' EXIT
  trap 'exit 130' HUP INT TERM
}

clean() {
  # A second Ctrl+C ends the docker command too, so there is more than one try.
  trap '' HUP INT TERM
  [ -z "$folder" ] || rm -rf "$folder"
  [ -n "$made" ] || return 0
  # The whole number of the process: 123 is not 1234, which can be another run.
  ours="name=^$made([-_]|\$)"
  for _ in 1 2 3 4 5; do
    # -v: the image of PostgreSQL makes a volume without a name.
    for id in $(docker ps -aq -f "$ours"); do docker rm -fv "$id"; done >/dev/null 2>&1
    for id in $(docker network ls -q -f "$ours"); do docker network rm "$id"; done >/dev/null 2>&1
    for id in $(docker volume ls -q -f "$ours"); do docker volume rm "$id"; done >/dev/null 2>&1
    # Docker still finishes a container whose command has just been stopped.
    sleep 0.3
    left=$(docker ps -aq -f "$ours"; docker network ls -q -f "$ours"; docker volume ls -q -f "$ours")
    [ -n "$left" ] || return 0
  done
  echo "Docker still has something of $made" >&2
}

# copy_to <folder>: the tracked files as they are on the disk. A test that writes a deploy/.env does it there: the one
# of the clone can hold the only copy of a key.
copy_to() {
  mkdir "$1"
  git ls-files -z | tar --null -T - -cf - | tar -xf - -C "$1"
}

# Without IMAGE=<tag>, builds emaigrator:dev and takes that.
take_image() {
  if [ -z "${IMAGE:-}" ]; then
    IMAGE=emaigrator:dev
    docker build --load -f deploy/Dockerfile -t "$IMAGE" .
  fi
  # A name with a typing error ends here, and no registry is asked for it.
  docker image inspect "$IMAGE" >/dev/null
}

# wait_for <seconds> <command...>. The script has a function last_lines, which shows what the containers said.
wait_for() {
  end=$(($(date +%s) + $1))
  shift
  until "$@"; do
    if [ "$(date +%s)" -ge "$end" ]; then
      echo "not within the time: $*"
      last_lines
      return 1
    fi
    sleep 1
  done
}

# exits <code> <command...>. What the command said is in $said.
exits() {
  want=$1
  shift
  code=0
  said=$("$@" 2>&1) || code=$?
  [ "$code" -eq "$want" ] || { echo "exit code $code and not $want: $*"; echo "$said"; return 1; }
}

# says <text>: the command before this line said it.
says() {
  case $said in *"$1"*) ;; *) echo "not said: $1"; echo "$said"; return 1 ;; esac
}

# setup_code <compose options>: the newest setup code. Each start without a user makes a new one.
setup_code() { docker compose "$@" logs --no-log-prefix emaigrator 2>&1 | sed -n 's/^Setup link: .*#setup=//p' | tail -n 1; }

# shellcheck shell=sh
# For the scripts beside this file, which read it with ".".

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

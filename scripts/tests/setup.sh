#!/bin/sh
# Checks scripts/setup.sh and scripts/setup.ps1, each in a copy of the clone. ONLY=<test> runs one test.
set -eu
cd "$(dirname "$0")/../.."
. scripts/tests/lib.sh

kinds="sh"
if command -v pwsh >/dev/null; then
  kinds="sh ps1"
elif [ -n "${CI:-}" ]; then
  echo "pwsh is missing, so nobody tests scripts/setup.ps1" >&2
  exit 1
else
  echo "note: no pwsh here, so scripts/setup.ps1 is not tested"
fi

work=$(mktemp -d)
clean_at_end "$work" ''

# setup <kind> <clone> [<argument>...]
setup() {
  kind=$1
  script=$2/scripts/setup.$1
  shift 2
  case $kind in
    sh) sh "$script" "$@" ;;
    ps1) pwsh -NoProfile -File "$script" "$@" ;;
  esac
}

# value <name> <clone>
value() { sed -n "s/^$1=//p" "$2/deploy/.env"; }

g80_setup_writes_strong_secrets_and_keeps_an_existing_file() {
  for kind in $kinds; do
    one=$work/$kind-one
    two=$work/$kind-two
    copy_to "$one"
    copy_to "$two"
    exits 0 setup "$kind" "$one"
    key=$(value SECRET_MASTER_KEY "$one")
    password=$(value POSTGRES_PASSWORD "$one")
    [ "$(printf %s "$key" | base64 -d | wc -c)" -eq 32 ] || { echo "$kind: the key has not 32 bytes"; return 1; }
    echo "$password" | grep -qEx '[0-9a-f]{64}' || { echo "$kind: not 64 hex characters"; return 1; }
    grep -qxF "version = \"$(value EMAIGRATOR_VERSION "$one")\"" Cargo.toml || { echo "$kind: another version"; return 1; }
    case $said in *"$key"* | *"$password"*) echo "$kind: a secret is in the output"; return 1 ;; esac
    case $(uname) in
      MINGW* | MSYS*) ;;
      *) [ -n "$(find "$one/deploy/.env" -perm 600)" ] || { echo "$kind: others can read the file"; return 1; } ;;
    esac

    before=$(cksum "$one/deploy/.env")
    exits 1 setup "$kind" "$one"
    says 'already exists and was not changed'
    [ "$(cksum "$one/deploy/.env")" = "$before" ] || { echo "$kind: the file is another one"; return 1; }

    exits 0 setup "$kind" "$two"
    [ "$key" != "$(value SECRET_MASTER_KEY "$two")" ] || { echo "$kind: the same key twice"; return 1; }
    [ "$password" != "$(value POSTGRES_PASSWORD "$two")" ] || { echo "$kind: the same password twice"; return 1; }
  done
}

f11_setup_with_a_domain_writes_the_https_settings() {
  for kind in $kinds; do
    clone=$work/$kind-domain
    copy_to "$clone"
    if [ "$kind" = sh ]; then option=--domain; else option=-Domain; fi
    exits 2 setup "$kind" "$clone" "$option-name" mail.example.com
    exits 2 setup "$kind" "$clone" "$option" https://mail.example.com
    exits 2 setup "$kind" "$clone" "$option" mail.example.com more
    [ ! -e "$clone/deploy/.env" ] || { echo "$kind: a wrong option wrote the file"; return 1; }

    exits 0 setup "$kind" "$clone" "$option" mail.example.com
    for line in COMPOSE_PROFILES=https DOMAIN=mail.example.com WEB_ORIGIN=https://mail.example.com \
      TRUSTED_PROXIES=172.16.0.0/12,192.168.0.0/16; do
      grep -qxF "$line" "$clone/deploy/.env" || { echo "$kind: no line $line"; return 1; }
    done
    for name in SECRET_MASTER_KEY POSTGRES_PASSWORD; do
      [ -n "$(value $name "$clone")" ] || { echo "$kind: no $name"; return 1; }
    done
  done
}

run_tests \
  g80_setup_writes_strong_secrets_and_keeps_an_existing_file \
  f11_setup_with_a_domain_writes_the_https_settings

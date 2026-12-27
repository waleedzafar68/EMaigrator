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

# The option for a domain, in the words of $kind.
option() { if [ "$kind" = sh ]; then echo --domain; else echo -Domain; fi; }

says_not() {
  case $said in *"$1"*) echo "$kind says: $1"; return 1 ;; esac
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
    says 'already exists and was not changed. It holds the key and the password'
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
    option=$(option)
    exits 2 setup "$kind" "$clone" "$option-name" mail.example.com
    exits 2 setup "$kind" "$clone" "$option" mail.example.com more
    for name in '' https://mail.example.com mail.example.com:443 .example.com example.com. example.com- -a.example.com \
      a..example.com a.-example.com a-.example.com server 192.0.2.7 'b\303\274cher.example' 'a.example
X=1'; do
      name=$(printf %b "$name")
      exits 2 setup "$kind" "$clone" "$option" "$name"
    done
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

a_refusal_never_advises_what_stops_an_installation() {
  for kind in $kinds; do
    clone=$work/$kind-refusal
    copy_to "$clone"
    exits 0 setup "$kind" "$clone"
    exits 1 setup "$kind" "$clone"
    says 'For an update, change EMAIGRATOR_VERSION in it.'
    says 'Move it away only for a new, empty installation, and keep it.'
    says_not https
    says_not 'older version'
    exits 1 setup "$kind" "$clone" "$(option)" mail.example.com
    says 'For https, add these lines to it:
COMPOSE_PROFILES=https
DOMAIN=mail.example.com
WEB_ORIGIN=https://mail.example.com
TRUSTED_PROXIES=172.16.0.0/12,192.168.0.0/16
Move it away only'
    [ -z "$(value DOMAIN "$clone")" ] || { echo "$kind: the file has changed"; return 1; }

    # As v0.1.0 had it. Here a new file is right.
    printf '%s\n' POSTGRES_PASSWORD=change-me '# EMAIGRATOR_VERSION=' >"$clone/deploy/.env"
    before=$(cksum "$clone/deploy/.env")
    exits 1 setup "$kind" "$clone"
    says 'deploy/.env is from an older version. Move it away, keep it, and run this again.'
    says_not 'already exists'
    [ "$(cksum "$clone/deploy/.env")" = "$before" ] || { echo "$kind: the old file has changed"; return 1; }

    # Nobody may call a file old that cannot be read. Root reads every file.
    if [ "$(id -u)" -ne 0 ]; then
      chmod 000 "$clone/deploy/.env"
      exits 1 setup "$kind" "$clone"
      says 'already exists and was not changed'
    fi
  done
}

# Each write fails as on a full disk. Without the trap, the system ends the shell.
on_a_full_disk() { (trap '' XFSZ; ulimit -f 0; "$@"); }

a_file_that_cannot_be_written_is_no_success() {
  for kind in $kinds; do
    clone=$work/$kind-full
    copy_to "$clone"
    if [ "$kind" = sh ]; then
      exits 1 on_a_full_disk setup sh "$clone"
      says 'could not be written'
      says_not 'is written'
      # The shell of macOS prints later what it could not write.
      says_not POSTGRES_PASSWORD
      exits 1 on_a_full_disk setup sh "$clone" --domain mail.example.com
      rm "$clone/deploy/.env"
    fi
    : >"$clone/deploy/.env"
    exits 1 setup "$kind" "$clone"
    says 'could not be written'
    says_not 'was not changed'
    rm -r "$clone/deploy"
    exits 1 setup "$kind" "$clone"
    says 'could not be written'
    [ "$kind" = sh ] || says 'Could not find a part of the path'
  done

  # A command that is broken on this system.
  clone=$work/broken
  copy_to "$clone"
  mkdir "$work/bin"
  printf '#!/bin/sh\nexit 1\n' >"$work/bin/base64"
  chmod +x "$work/bin/base64"
  PATH=$work/bin:$PATH
  exits 1 setup sh "$clone"
  says 'The secrets could not be made.'
  [ ! -e "$clone/deploy/.env" ] || { echo "a file without a key"; return 1; }
}

setup_says_what_to_do_next() {
  for kind in $kinds; do
    for domain in '' mail.example.com localhost; do
      clone=$work/$kind-next$domain
      copy_to "$clone"
      if [ -z "$domain" ]; then exits 0 setup "$kind" "$clone"; else exits 0 setup "$kind" "$clone" "$(option)" "$domain"; fi
      says 'is written. Keep a copy of it somewhere else'
      says 'docker compose -f deploy/docker-compose.yml up -d --wait'
      says 'docker compose -f deploy/docker-compose.yml logs emaigrator   (the "Setup link" for the first account, or'
      says_not 'Other accounts'
      if [ "$domain" = mail.example.com ]; then
        says 'https needs a DNS record of mail.example.com for this server and its ports 80 and 443 open.'
        says 'docker compose -f deploy/docker-compose.yml logs caddy'
      else
        says_not 'DNS record'
      fi
    done
  done
  case $kinds in *ps1*) ;; *) return 0 ;; esac
  # The variable that every Windows has.
  clone=$work/windows
  copy_to "$clone"
  export OS=Windows_NT
  exits 0 setup ps1 "$clone"
  says 'Other accounts of this computer may be able to read'
}

an_exported_cdpath_changes_nothing() {
  clone=$work/cdpath
  copy_to "$clone"
  mkdir -p "$work/other/scripts" "$work/other/deploy"
  cp Cargo.toml "$work/other"
  exits 0 env "CDPATH=$work/other" sh -c 'cd "$1" && sh scripts/setup.sh' - "$clone"
  [ -e "$clone/deploy/.env" ] && [ ! -e "$work/other/deploy/.env" ] || { echo "the secrets are in another folder"; return 1; }
}

run_tests \
  g80_setup_writes_strong_secrets_and_keeps_an_existing_file \
  f11_setup_with_a_domain_writes_the_https_settings \
  a_refusal_never_advises_what_stops_an_installation \
  a_file_that_cannot_be_written_is_no_success \
  setup_says_what_to_do_next \
  an_exported_cdpath_changes_nothing

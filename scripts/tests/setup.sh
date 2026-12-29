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
  case $said in *"$1"*) echo "said: $1"; return 1 ;; esac
}

# value <name> <clone>
value() { sed -n "s/^$1=//p" "$2/deploy/.env"; }

# run <code> <kind> <clone> [<argument>...]: setup ends with this code, and shows no secret that is in the file then.
run() {
  ends_with=$1
  shift
  exits "$ends_with" setup "$@"
  for secret_name in SECRET_MASTER_KEY POSTGRES_PASSWORD; do
    secret=$(value "$secret_name" "$2" 2>/dev/null) || continue
    [ -z "$secret" ] || case $said in *"$secret"*) echo "$1: $secret_name is in the output"; return 1 ;; esac
  done
}

g80_setup_writes_strong_secrets_and_keeps_an_existing_file() {
  for kind in $kinds; do
    one=$work/$kind-one
    two=$work/$kind-two
    copy_to "$one"
    copy_to "$two"
    run 0 "$kind" "$one"
    key=$(value SECRET_MASTER_KEY "$one")
    password=$(value POSTGRES_PASSWORD "$one")
    [ "$(printf %s "$key" | base64 -d | wc -c)" -eq 32 ] || { echo "$kind: the key has not 32 bytes"; return 1; }
    echo "$password" | grep -qEx '[0-9a-f]{64}' || { echo "$kind: not 64 hex characters"; return 1; }
    grep -qxF "version = \"$(value EMAIGRATOR_VERSION "$one")\"" Cargo.toml || { echo "$kind: another version"; return 1; }
    case $(uname) in
      MINGW* | MSYS*) ;;
      *) [ -n "$(find "$one/deploy/.env" -perm 600)" ] || { echo "$kind: others can read the file"; return 1; } ;;
    esac

    before=$(cksum "$one/deploy/.env")
    run 1 "$kind" "$one"
    says 'already exists and was not changed. It holds the key and the password'
    [ "$(cksum "$one/deploy/.env")" = "$before" ] || { echo "$kind: the file is another one"; return 1; }

    run 0 "$kind" "$two"
    [ "$key" != "$(value SECRET_MASTER_KEY "$two")" ] || { echo "$kind: the same key twice"; return 1; }
    [ "$password" != "$(value POSTGRES_PASSWORD "$two")" ] || { echo "$kind: the same password twice"; return 1; }
  done
}

f11_setup_with_a_domain_writes_the_https_settings() {
  for kind in $kinds; do
    clone=$work/$kind-domain
    copy_to "$clone"
    option=$(option)
    run 2 "$kind" "$clone" "$option-name" mail.example.com
    run 2 "$kind" "$clone" "$option" mail.example.com more
    for name in '' https://mail.example.com mail.example.com:443 .example.com example.com. example.com- -a.example.com \
      a..example.com a.-example.com a-.example.com server 192.0.2.7 'b\303\274cher.example' 'a.example
X=1'; do
      name=$(printf %b "$name")
      run 2 "$kind" "$clone" "$option" "$name"
    done
    [ ! -e "$clone/deploy/.env" ] || { echo "$kind: a wrong option wrote the file"; return 1; }

    run 0 "$kind" "$clone" "$option" mail.example.com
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
    run 0 "$kind" "$clone"
    run 1 "$kind" "$clone"
    says 'For an update, change EMAIGRATOR_VERSION in it.
Then run: docker compose -f deploy/docker-compose.yml up -d --wait
Move it away only'
    says 'Move it away only for a new, empty installation, and keep it. In this folder, give the new one another COMPOSE_PROJECT_NAME in deploy/.env.'
    says_not https
    says_not 'older version'
    says_not 'is from v0.1.0'
    run 1 "$kind" "$clone" "$(option)" mail.example.com
    says 'For https, add these lines to it:
COMPOSE_PROFILES=https
DOMAIN=mail.example.com
WEB_ORIGIN=https://mail.example.com
TRUSTED_PROXIES=172.16.0.0/12,192.168.0.0/16
Then run: docker compose -f deploy/docker-compose.yml up -d --wait
Move it away only'
    [ -z "$(value DOMAIN "$clone")" ] || { echo "$kind: the file has changed"; return 1; }
    # Who follows the advice.
    version=$(value EMAIGRATOR_VERSION "$clone")
    echo "$said" | sed -n '/^COMPOSE_PROFILES=/,/^TRUSTED_PROXIES=/p' >>"$clone/deploy/.env"
    [ "$(value EMAIGRATOR_VERSION "$clone")" = "$version" ] || { echo "$kind: the new lines spoil the version"; return 1; }
    [ "$(value DOMAIN "$clone")" = mail.example.com ] || { echo "$kind: the domain does not arrive"; return 1; }

    # Compose reads the version in all of these.
    for line in '  EMAIGRATOR_VERSION=1' 'export EMAIGRATOR_VERSION=1' 'EMAIGRATOR_VERSION =1' 'EMAIGRATOR_VERSION: 1' \
      '\0357\0273\0277EMAIGRATOR_VERSION=1'; do
      printf '%b\n' "$line" POSTGRES_PASSWORD=a-password >"$clone/deploy/.env"
      before=$(cksum "$clone/deploy/.env")
      run 1 "$kind" "$clone"
      says 'already exists and was not changed'
      [ "$(cksum "$clone/deploy/.env")" = "$before" ] || { echo "$kind: the file has changed"; return 1; }
    done

    # As v0.1.0 had it. Here a new file is right.
    printf '%s\n' POSTGRES_PASSWORD=change-me '# EMAIGRATOR_VERSION=' >"$clone/deploy/.env"
    before=$(cksum "$clone/deploy/.env")
    run 1 "$kind" "$clone"
    # The page about upgrades names the file for setup.sh. On Windows it sends its readers to Git Bash.
    case $kind in
      sh) says 'deploy/.env is from v0.1.0. Rename it to deploy/.env.v0.1.0 (if that name is taken, use another), keep it, and run this again.' ;;
      ps1) says 'deploy/.env is from an older version. Move it away, keep it, and run this again.' ;;
    esac
    says_not 'already exists'
    [ "$(cksum "$clone/deploy/.env")" = "$before" ] || { echo "$kind: the old file has changed"; return 1; }

    # Nobody may call a file old that cannot be read. Root reads every file.
    if [ "$(id -u)" -ne 0 ]; then
      chmod 000 "$clone/deploy/.env"
      run 1 "$kind" "$clone"
      says 'It holds the key and the password'
      says_not 'has no value'
    fi
    rm -f "$clone/deploy/.env"
    mkdir "$clone/deploy/.env"
    run 1 "$kind" "$clone"
    says 'already exists and was not changed'
  done
}

# Compose says "run scripts/setup first" for such a file, so setup names what is missing.
a_refusal_names_a_secret_without_a_value() {
  for kind in $kinds; do
    clone=$work/$kind-no-value
    copy_to "$clone"
    run 0 "$kind" "$clone"
    cp "$clone/deploy/.env" "$clone/good"
    run 1 "$kind" "$clone"
    says_not 'has no value'
    for name in POSTGRES_PASSWORD SECRET_MASTER_KEY; do
      sed "/^$name=/d" "$clone/good" >"$clone/deploy/.env"
      no_value "$name"
      # As Compose reads them: these are empty, and the last line counts.
      for line in "$name=" "$name=''" "  export $name = \"\" # old" "$name:   " "$name=$(printf '\r')" "$name=''   "; do
        { cat "$clone/good"; printf '%s\n' "$line"; } >"$clone/deploy/.env"
        no_value "$name"
      done
      # And these have a value.
      for line in "export $name=other-value" "$name : other-value" "$name=# other-value"; do
        { sed "/^$name=/d" "$clone/good"; printf '%s\n' "$name=" "$line"; } >"$clone/deploy/.env"
        run 1 "$kind" "$clone"
        says 'It holds the key and the password'
        says_not 'has no value'
      done
      # Compose tells capital and small letters apart, so this is another name.
      { cat "$clone/good"; echo "$name=" | tr '[:upper:]' '[:lower:]'; } >"$clone/deploy/.env"
      run 1 "$kind" "$clone"
      says_not 'has no value'
    done
    cp deploy/.env.example "$clone/deploy/.env"
    run 1 "$kind" "$clone"
    says 'But POSTGRES_PASSWORD has no value in it.'
    says 'But SECRET_MASTER_KEY has no value in it.'
    says_not 'It holds the key'
  done
  # A hand-made form that neither script reads as Compose does. Both answer it alike.
  case $kinds in *ps1*) ;; *) return 0 ;; esac
  { sed '/^POSTGRES_PASSWORD=/d' "$clone/good"; echo "POSTGRES_PASSWORD='' x"; } >"$clone/deploy/.env"
  run 1 sh "$clone"
  from_sh=$said
  run 1 ps1 "$clone"
  [ "$said" = "$from_sh" ] || { printf '%s\n' "sh says:" "$from_sh" "ps1 says:" "$said"; return 1; }
}

# no_value <name>: the refusal for deploy/.env of $clone names this one, and only this one.
no_value() {
  run 1 "$kind" "$clone"
  says "deploy/.env already exists and was not changed.
But $1 has no value in it. Put that line back from your copy. If this installation never ran, move the file away and run this again.
For an update"
  says_not 'It holds the key'
  [ "$(printf '%s\n' "$said" | grep -c 'has no value')" -eq 1 ] || { echo "$kind: names another one too"; echo "$said"; return 1; }
}

# Each write fails as on a full disk. Without the trap, the system ends the shell.
on_a_full_disk() { (trap '' XFSZ; ulimit -f 0; "$@"); }

a_file_that_cannot_be_written_is_no_success() {
  for kind in $kinds; do
    clone=$work/$kind-full
    copy_to "$clone"
    exits 1 on_a_full_disk setup "$kind" "$clone"
    says 'could not be written'
    says_not 'is written'
    # The shell of macOS prints later what it could not write.
    says_not POSTGRES_PASSWORD
    rm "$clone/deploy/.env"
    exits 1 on_a_full_disk setup "$kind" "$clone" "$(option)" mail.example.com
    says 'could not be written'
    : >"$clone/deploy/.env"
    run 1 "$kind" "$clone"
    says 'could not be written'
    says_not 'was not changed'
    rm -r "$clone/deploy"
    run 1 "$kind" "$clone"
    says 'could not be written'
    [ "$kind" = sh ] || says 'Could not find a part of the path'
    # Only our own text, and not the one of the shell.
    says_not setup.sh
  done

  # A command that is broken on this system, and a folder without a version.
  for broken in base64 od version; do
    clone=$work/broken-$broken
    copy_to "$clone"
    mkdir "$clone/bin"
    if [ "$broken" = version ]; then
      echo '[workspace]' >"$clone/Cargo.toml"
    else
      printf '#!/bin/sh\nexit 1\n' >"$clone/bin/$broken"
      chmod +x "$clone/bin/$broken"
    fi
    exits 1 env "PATH=$clone/bin:$PATH" sh "$clone/scripts/setup.sh"
    says 'The secrets could not be made.'
    [ ! -e "$clone/deploy/.env" ] || { echo "a file, although $broken is broken"; return 1; }
  done
}

setup_says_what_to_do_next() {
  for kind in $kinds; do
    for domain in '' mail.example.com localhost mail.localhost server.local mail.internal NAS.Internal mail.home.arpa mail.nonlocal \
      mail.notlocalhost; do
      clone=$work/$kind-next$domain
      copy_to "$clone"
      if [ -z "$domain" ]; then run 0 "$kind" "$clone"; else run 0 "$kind" "$clone" "$(option)" "$domain"; fi
      says 'is written. Keep a copy of it somewhere else'
      says 'In the folder of EMaigrator:
Start:  docker compose -f deploy/docker-compose.yml up -d --wait'
      says 'docker compose -f deploy/docker-compose.yml logs emaigrator   (the "Setup link" for the first account, or'
      says 'reason why it does not start)
If a port was in use: free it (for the web page you can also change WEB_PORT), run docker compose -f deploy/docker-compose.yml down, then Start again.'
      says_not 'Other accounts'
      case $domain in
        '') says_not 'DNS record'; says_not 'The browser warns' ;;
        mail.example.com | mail.nonlocal | mail.notlocalhost)
          says "https needs a public DNS record of $domain for this server and its ports 80 and 443 open."
          says 'docker compose -f deploy/docker-compose.yml logs caddy'
          says_not 'The browser warns'
          ;;
        *localhost)
          says "The browser warns about https://$domain, because Caddy makes that certificate itself."
          says_not 'DNS record'
          says_not 'in your network'
          ;;
        *)
          says "$domain must lead to this server in your network. The browser warns about https://$domain, because Caddy makes that certificate itself."
          says_not 'DNS record'
          ;;
      esac
    done
  done
  case $kinds in *ps1*) ;; *) return 0 ;; esac
  # The variable that every Windows has.
  clone=$work/windows
  copy_to "$clone"
  export OS=Windows_NT
  run 0 ps1 "$clone"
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

a_trace_shows_no_secret() {
  clone=$work/trace
  copy_to "$clone"
  exits 0 sh -x "$clone/scripts/setup.sh"
  for name in SECRET_MASTER_KEY POSTGRES_PASSWORD; do
    says_not "$(value $name "$clone")"
  done
}

run_tests \
  g80_setup_writes_strong_secrets_and_keeps_an_existing_file \
  f11_setup_with_a_domain_writes_the_https_settings \
  a_refusal_never_advises_what_stops_an_installation \
  a_refusal_names_a_secret_without_a_value \
  a_file_that_cannot_be_written_is_no_success \
  setup_says_what_to_do_next \
  an_exported_cdpath_changes_nothing \
  a_trace_shows_no_secret

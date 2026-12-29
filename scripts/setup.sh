#!/bin/sh
# Writes deploy/.env with new secrets, for "docker compose -f deploy/docker-compose.yml up -d". Never changes a file
# that is there. With a domain, the stack answers on https with a certificate for it.
# Usage: sh scripts/setup.sh [--domain mail.example.com]
# A trace ("sh -x") would show the secrets.
set +x
set -eu
umask 077
# In every language only the letters of a host name count as letters.
export LC_ALL=C

usage() {
  echo "Usage: sh scripts/setup.sh [--domain mail.example.com]" >&2
  exit 2
}

# For a file that is there. It never changes and never moves it.
refuse() {
  version_line=0
  # As Compose reads it: also with blanks, "export" or a byte order mark in front, and with ":" for "=".
  grep -qE '^[^#A-Za-z0-9_]*(export[[:space:]]+)?EMAIGRATOR_VERSION[[:space:]]*[=:]' deploy/.env 2>/dev/null || version_line=$?
  # 1: no such line. 2: this user cannot read the file, so nobody knows.
  if [ "$version_line" -eq 1 ] && [ ! -d deploy/.env ]; then
    echo "deploy/.env is from v0.1.0. Rename it to deploy/.env.v0.1.0 (if that name is taken, use another), keep it, and run this again." >&2
    exit 1
  fi
  no_value=
  if [ -f deploy/.env ] && [ -r deploy/.env ]; then
    for name in POSTGRES_PASSWORD SECRET_MASTER_KEY; do
      # As Compose reads it: the last such line counts, and quotes with nothing in them are no value.
      value=$(sed -nE -e 's/[[:space:]]+$//' -e "s/^[^#A-Za-z0-9_]*(export[[:space:]]+)?${name}[[:space:]]*[=:][[:space:]]*//p" deploy/.env | tail -n 1)
      case $value in
        '' | "''" | '""' | "''"[[:space:]]*'#'* | '""'[[:space:]]*'#'*)
          no_value="$no_value
But $name has no value in it. Put that line back from your copy. If this installation never ran, move the file away and run this again."
          ;;
      esac
    done
  fi
  if [ -z "$no_value" ]; then
    echo "deploy/.env already exists and was not changed. It holds the key and the password of this installation: with a new file the program cannot open its database." >&2
  else
    printf '%s\n' "deploy/.env already exists and was not changed.$no_value" >&2
  fi
  if [ -z "$https" ]; then
    echo "For an update, change EMAIGRATOR_VERSION in it." >&2
  else
    printf '%s\n' "For an update, change EMAIGRATOR_VERSION in it. For https, add these lines to it:" "$https" >&2
  fi
  echo "Then run: docker compose -f deploy/docker-compose.yml up -d --wait" >&2
  echo "Move it away only for a new, empty installation, and keep it. In this folder, give the new one another COMPOSE_PROJECT_NAME in deploy/.env." >&2
  exit 1
}

domain=
if [ $# -gt 0 ]; then
  { [ $# -eq 2 ] && [ "$1" = --domain ]; } || usage
  domain=$2
  case $domain in
    localhost) ;;
    *[!A-Za-z0-9.-]* | [.-]* | *[.-] | *..* | *.-* | *-.*) usage ;;
    # No address such as 192.0.2.7: Caddy gets no public certificate for it here.
    *.*) case ${domain##*.} in [!A-Za-z]*) usage ;; esac ;;
    *) usage ;;
  esac
fi
# With it, "cd" can go into another project.
unset CDPATH
cd "$(dirname "$0")/.."

https=
[ -z "$domain" ] || https="COMPOSE_PROFILES=https
DOMAIN=$domain
WEB_ORIGIN=https://$domain
TRUSTED_PROXIES=172.16.0.0/12,192.168.0.0/16"

key=$(head -c 32 /dev/urandom | base64 | tr -d '\n')
password=$(od -An -v -N32 -tx1 /dev/urandom | tr -d ' \n')
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
# A command that is missing on this system gives a short text here, and no error.
if [ ${#key} -ne 44 ] || [ ${#password} -ne 64 ] || [ -z "$version" ]; then
  echo "The secrets could not be made. deploy/.env was not written." >&2
  exit 1
fi

# "set -C": a file that is there stays as it is. "exec": else the shell of macOS prints the secrets when the disk is full.
if ! (
  set -C
  exec > deploy/.env &&
    printf '%s\n' "POSTGRES_PASSWORD=$password" "SECRET_MASTER_KEY=$key" "EMAIGRATOR_VERSION=$version" ${https:+"$https"}
) 2>/dev/null; then
  if [ -s deploy/.env ]; then refuse; fi
  echo "deploy/.env could not be written. Is the disk full, or the folder not yours? Delete the file if it is empty." >&2
  exit 1
fi

cat <<'TEXT'
deploy/.env is written. Keep a copy of it somewhere else, because without the key stored passwords cannot be read.
In the folder of EMaigrator:
Start:  docker compose -f deploy/docker-compose.yml up -d --wait
Then:   docker compose -f deploy/docker-compose.yml logs emaigrator   (the "Setup link" for the first account, or the reason why it does not start)
If a port was in use: free it (for the web page you can also change WEB_PORT), run docker compose -f deploy/docker-compose.yml down, then Start again.
TEXT
# A name in capital letters is the same name.
case $(printf %s "$domain" | tr '[:upper:]' '[:lower:]') in
  '') ;;
  localhost | *.localhost) echo "The browser warns about https://$domain, because Caddy makes that certificate itself." ;;
  *.local | *.internal | *.home.arpa) echo "$domain must lead to this server in your network. The browser warns about https://$domain, because Caddy makes that certificate itself." ;;
  *) echo "https needs a public DNS record of $domain for this server and its ports 80 and 443 open. What Caddy says: docker compose -f deploy/docker-compose.yml logs caddy" ;;
esac

#!/bin/sh
# Writes deploy/.env with new secrets, for "docker compose -f deploy/docker-compose.yml up -d". Never changes a file
# that is there. With a domain, the stack answers on https with a certificate for it.
# Usage: sh scripts/setup.sh [--domain mail.example.com]
set -eu
umask 077

usage() {
  echo "Usage: sh scripts/setup.sh [--domain mail.example.com]" >&2
  exit 2
}

domain=
if [ $# -gt 0 ]; then
  { [ $# -eq 2 ] && [ "$1" = --domain ]; } || usage
  domain=$2
  case $domain in '' | [!A-Za-z0-9]* | *[!A-Za-z0-9.-]*) usage ;; esac
fi
cd "$(dirname "$0")/.."

key=$(head -c 32 /dev/urandom | base64 | tr -d '\n')
password=$(od -An -v -N32 -tx1 /dev/urandom | tr -d ' \n')
version=$(sed -n 's/^version = "\(.*\)"$/\1/p' Cargo.toml | head -n 1)
# A command that is missing on this system gives a short text here, and no error.
if [ ${#key} -ne 44 ] || [ ${#password} -ne 64 ] || [ -z "$version" ]; then
  echo "The secrets could not be made. deploy/.env was not written." >&2
  exit 1
fi

write() {
  printf '%s\n' "POSTGRES_PASSWORD=$password" "SECRET_MASTER_KEY=$key" "EMAIGRATOR_VERSION=$version"
  [ -z "$domain" ] || printf '%s\n' COMPOSE_PROFILES=https "DOMAIN=$domain" "WEB_ORIGIN=https://$domain" \
    TRUSTED_PROXIES=172.16.0.0/12,192.168.0.0/16
}

# "set -C": a file that is there stays as it is. In a shell of its own, where it ends again.
if ! (set -C; write > deploy/.env) 2>/dev/null; then
  if [ -s deploy/.env ]; then
    echo "deploy/.env already exists and was not changed. Move it away first to make a new one." >&2
  else
    echo "deploy/.env could not be written. Is the disk full, or the folder not yours? Delete the file if it is empty." >&2
  fi
  exit 1
fi
echo "deploy/.env is written. Keep a copy of it somewhere else, because without the key stored passwords cannot be read."

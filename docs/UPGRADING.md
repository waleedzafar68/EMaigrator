# Upgrading EMaigrator

Back up, then change the version. If something goes wrong, the old version and the backup bring you back.

This page is for the installation with Docker. Run the commands in the folder of EMaigrator, one block after the
other. On Windows use Git Bash or WSL: PowerShell before 7.4 damages a backup file, and no PowerShell knows `<`.

- [Back up](#back-up)
- [Upgrade](#upgrade)
- [Go back](#go-back)
- [From v0.1.0](#from-v010)
- [A port is in use](#a-port-is-in-use)
- [The program without Docker](#the-program-without-docker)

## Back up

```sh
docker compose -f deploy/docker-compose.yml exec -T postgres pg_dump -U emaigrator -Fc emaigrator > emaigrator.dump
```

Copy two files to another disk or computer: `emaigrator.dump` and `deploy/.env`. The backup is of no use for stored
passwords without the `SECRET_MASTER_KEY` in `deploy/.env`: nobody can open them then.

Keep both files where only you can read them. The backup holds the addresses, the folder names and the subjects of
your migrations. It holds no mail, because EMaigrator stores none.

## Upgrade

Make a backup first. Then get the new version:

```sh
git fetch --tags
```

Check out its tag, for example `git checkout v0.2.1`. In `deploy/.env`, change `EMAIGRATOR_VERSION` to the same number,
for example `EMAIGRATOR_VERSION=0.2.1`. Then start it:

```sh
docker compose -f deploy/docker-compose.yml pull
docker compose -f deploy/docker-compose.yml up -d --wait
curl -fsS http://localhost:3000/health
```

The last command answers `{"status":"ok"}`. With another `WEB_PORT`, put that number in place of 3000.

The program brings its database up to date when it starts. A migration that was running goes on by itself.

It does not start? `docker compose -f deploy/docker-compose.yml logs emaigrator` says why.

## Go back

The database only changes forward. An old version therefore needs the backup that you made with it.

What you did after the backup is gone from the program: accounts, migrations, results. Mail that was copied since then
stays in the new mailboxes. The next run finds it there and does not copy it again.

First check that the backup can be read. This lists what is in it:

```sh
docker compose -f deploy/docker-compose.yml exec -T postgres pg_restore --list < emaigrator.dump
```

Go on only if that ended without an error, because the next commands delete the database of today:

```sh
docker compose -f deploy/docker-compose.yml stop emaigrator
docker compose -f deploy/docker-compose.yml exec -T postgres dropdb -U emaigrator --force emaigrator
docker compose -f deploy/docker-compose.yml exec -T postgres createdb -U emaigrator emaigrator
docker compose -f deploy/docker-compose.yml exec -T postgres pg_restore -U emaigrator -d emaigrator --exit-on-error < emaigrator.dump
```

Check out the tag of the old version, and put its number into `EMAIGRATOR_VERSION` in `deploy/.env`. The line
`SECRET_MASTER_KEY` must be the one from the time of the backup. Then:

```sh
docker compose -f deploy/docker-compose.yml up -d --wait
```

**On another computer:** get the same version there, put your `deploy/.env` in its place, start it once with the last
command, then do the steps of this section.

## From v0.1.0

0.2.0 is a new program with a new database. It takes nothing over: no accounts, no migrations, no stored passwords, no
results. The old database stays on your computer as it is, so you can go back.

First let running migrations end, or cancel them. Then save the old database and stop the old version. Do this before
you check out the new one. If you changed `POSTGRES_USER` or `POSTGRES_DB`, put your names in place of `emaigrator`.

```sh
docker compose -f deploy/docker-compose.yml exec -T postgres pg_dump -U emaigrator -Fc emaigrator > emaigrator-v0.1.0.dump
docker compose -f deploy/docker-compose.yml down
[ ! -f deploy/.env ] || mv deploy/.env deploy/.env.v0.1.0
```

Then start the new version. `setup.sh` writes a new `deploy/.env`:

```sh
git fetch --tags
git checkout v0.2.0
sh scripts/setup.sh
docker compose -f deploy/docker-compose.yml up -d --wait
```

The next step is the first account: see the [quickstart](../README.md#quickstart). Copy the settings that you still
need, such as `WEB_PORT`, from `deploy/.env.v0.1.0` by hand. Leave the old passwords and keys there.

Containers of v0.1.0 still run, because you checked out 0.2.0 too early?
`docker compose -f deploy/docker-compose.yml down --remove-orphans` stops them all and deletes no data. Then start again.

### What to do with the old mailboxes and passwords

- **A mailbox that v0.1.0 copied in part: start it as Reconcile**, not as a new copy. On the web page, choose "Check and
  repair" as the first step. v0.1.0 left no mark on its copies, so a new copy would bring that mail a second time.
  Reconcile also compares the Message-ID of each mail. The command line cannot start this: its `reconcile` needs a
  migration that 0.2.0 made.
- **v0.1.0 never deleted stored passwords.** When you no longer need it, delete its three volumes:
  `docker volume rm emaigrator_pgdata emaigrator_rabbitdata emaigrator_redisdata`. Delete `emaigrator-v0.1.0.dump` and
  `deploy/.env.v0.1.0` too. With a `COMPOSE_PROJECT_NAME` of your own, the names of the volumes begin with that.
- **Did v0.1.0 run with its default keys?** That is so when it had no `deploy/.env`, or none with a `SECRET_MASTER_KEY`
  of your own. Then change the passwords of the mailboxes, and make a new client secret for the Microsoft 365 app.

### What is different

- **The web page answers only on the computer that it runs on.** v0.1.0 also answered other computers. For
  those, use https: see [the README](../README.md#https-and-other-computers).
- **PostgreSQL has no port on your computer any more.** Commands reach it as in the section "Back up".
- **The log of a migration begins with the first message that was read.** v0.1.0 showed the newest mail first.
- **The command line has no `--match` any more.** `reconcile` always compares by its own mark, then by Message-ID.
- **Logs go to standard error.** `docker compose -f deploy/docker-compose.yml logs emaigrator` shows them.

These names in an old `deploy/.env` are not read any more, and no message says so:

| Name | Now |
|---|---|
| `JWT_SIGNING_KEY` | A sign-in is a session in the database. There is no key for it |
| `RABBITMQ_*`, `REDIS_*` | There is no message queue and no cache server |
| `POSTGRES_USER`, `POSTGRES_DB`, `POSTGRES_PORT`, `API_PORT` | Fixed. Only `WEB_PORT` is left |
| `POSTGRES_IMAGE`, `RABBITMQ_IMAGE`, `REDIS_IMAGE`, `API_IMAGE`, `WORKERS_IMAGE`, `WEB_IMAGE` | One image: `EMAIGRATOR_IMAGE` and `EMAIGRATOR_VERSION` |
| `SECRET_STORE_MODE` | `EMAIGRATOR_SECRETS__MODE` |
| `RESTART_POLICY` | Fixed to `unless-stopped` |
| `ASPNETCORE_ENVIRONMENT`, `DOTNET_ENVIRONMENT` | Nothing. There is one way to run it |
| `OTEL_EXPORTER_OTLP_ENDPOINT` | `EMAIGRATOR_TELEMETRY__OTLP_ENDPOINT`. It sends traces only, over HTTP |
| `OTEL_SERVICE_NAME` | Nothing. The name is always `emaigrator` |

Metrics are on a page of their own when `EMAIGRATOR_TELEMETRY__METRICS_LISTEN` is set. Every setting is in
[`deploy/emaigrator.example.toml`](../deploy/emaigrator.example.toml).

### Back to v0.1.0

Your migrations of 0.2.0 stay in its own volume.

```sh
docker compose -f deploy/docker-compose.yml down
mv deploy/.env deploy/.env.v0.2.0
git checkout v0.1.0
[ ! -f deploy/.env.v0.1.0 ] || mv deploy/.env.v0.1.0 deploy/.env
docker compose -f deploy/docker-compose.yml up -d
```

To return to 0.2.0 later, run `down`, move the `deploy/.env` files back the same way, check out `v0.2.0` and run
`docker compose -f deploy/docker-compose.yml up -d --wait`.

## A port is in use

Docker says that a port is already allocated, or that the address is in use? Then:

1. Stop the other program. For the web page you can also choose another port: `WEB_PORT=3001` in `deploy/.env`. The
   ports 80 and 443 of https cannot be changed there.
2. Run `docker compose -f deploy/docker-compose.yml down`. The data stays.
3. Run `docker compose -f deploy/docker-compose.yml up -d --wait`.

## The program without Docker

With a [download](https://github.com/waleedzafar68/EMaigrator/releases) and your own PostgreSQL 16 or later:

1. Stop the program, and back up its database with `pg_dump -Fc`. Keep the settings file or the `EMAIGRATOR_` variables
   too: they hold the master key.
2. Put the new program in place of the old one, and start it. `serve`, `run`, `resume` and `reconcile` bring the
   database up to date, and `emaigrator migrate` does only that.
3. To go back, restore the backup into an empty database and start the old program.

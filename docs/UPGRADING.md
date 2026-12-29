# Upgrading EMaigrator

Back up, then change the version. If something goes wrong, the old version and the backup bring you back.

**You have v0.1.0? Go straight to [From v0.1.0](#from-v010).** The sections "Back up", "Upgrade" and "Go back" are for
0.2.0 and later.

This page is for the installation with Docker. Run the commands in the folder of EMaigrator, one block after the
other. On Windows use Git Bash or WSL: PowerShell before 7.4 damages a backup file, and no PowerShell knows `<`.

**When a line of a block fails, the lines after it do not run.** Solve the problem and paste the whole block again.

- [From v0.1.0](#from-v010)
  - [Back to v0.1.0](#back-to-v010)
- [Back up](#back-up)
- [Upgrade](#upgrade)
- [Go back](#go-back)
- [A port is in use](#a-port-is-in-use)
- [The program without Docker](#the-program-without-docker)

## Back up

```sh
docker compose -f deploy/docker-compose.yml exec -T postgres pg_dump -U emaigrator -Fc emaigrator > emaigrator.part &&
  docker compose -f deploy/docker-compose.yml exec -T postgres pg_restore -f - < emaigrator.part > /dev/null &&
  { [ ! -s emaigrator.dump ] || { old="emaigrator-$(date +%Y%m%d-%H%M%S).dump" && [ ! -e "$old" ] && mv emaigrator.dump "$old"; }; } &&
  mv emaigrator.part emaigrator.dump
```

No error means that the backup is whole. An earlier backup stays: its name gets the date on which it was replaced.

Copy two files away from this computer, to two different places: `emaigrator.dump` and `deploy/.env`. Whoever has both can
open the stored passwords. The backup is of no use for stored passwords without the `SECRET_MASTER_KEY` in `deploy/.env`:
nobody can open them then.

Keep both files where only you can read them. The backup holds the accounts of EMaigrator, the addresses and folder names
of your migrations, the subjects if you chose to keep them, and encrypted passwords of mailboxes. It holds no mail,
because EMaigrator stores none.

## Upgrade

Make a backup first. Then get the new version:

```sh
git fetch --tags
```

1. Check out its tag, for example `git checkout v0.2.1`.
2. In `deploy/.env`, change `EMAIGRATOR_VERSION` to the same number, for example `EMAIGRATOR_VERSION=0.2.1`.

**Do both before the next block.** Without step 2 it runs the old version, and the last command still answers ok. Then
start it:

```sh
docker compose -f deploy/docker-compose.yml pull &&
  docker compose -f deploy/docker-compose.yml up -d --wait &&
  curl -fsS http://localhost:3000/health
```

The last command answers `{"status":"ok"}`. With another `WEB_PORT`, put that number in place of 3000.

The program brings its database up to date when it starts. A migration that was running goes on by itself.

It does not start? `docker compose -f deploy/docker-compose.yml logs emaigrator` says why.

## Go back

The database only changes forward. An old version therefore needs the backup that you made with it. If you made another
backup since then, `emaigrator.dump` is the newer one and does not fit. Use the file with a date in its name, and write
that name in place of `emaigrator.dump` in both blocks below, twice in the second one. The date says when the file was
replaced, not when it was made. Of several, take the first date after the upgrade.

What you did after the backup is gone from the program: accounts, migrations, results. Mail that was copied since then
stays in the new mailboxes. The next run finds it there and does not copy it again.

First check that the whole backup can be read. This prints nothing when it is good:

```sh
docker compose -f deploy/docker-compose.yml exec -T postgres pg_restore -f - < emaigrator.dump > /dev/null
```

Go on only if both are true:

- That command ended without an error.
- The line `SECRET_MASTER_KEY` in `deploy/.env` is the one from the time of the backup.

**The next commands delete the database of today:**

```sh
docker compose -f deploy/docker-compose.yml exec -T postgres pg_restore -f - < emaigrator.dump > /dev/null &&
  docker compose -f deploy/docker-compose.yml stop emaigrator &&
  docker compose -f deploy/docker-compose.yml exec -T postgres dropdb -U emaigrator --if-exists --force emaigrator &&
  docker compose -f deploy/docker-compose.yml exec -T postgres createdb -U emaigrator emaigrator &&
  docker compose -f deploy/docker-compose.yml exec -T postgres pg_restore -U emaigrator -d emaigrator --exit-on-error < emaigrator.dump
```

1. Check out the tag of the old version.
2. Put its number into `EMAIGRATOR_VERSION` in `deploy/.env`.

**Do both before the next block.** Otherwise the newer version starts and changes the restored database again. Then:

```sh
docker compose -f deploy/docker-compose.yml up -d --wait
```

It worked when `curl -fsS http://localhost:3000/health` answers `{"status":"ok"}`. With another `WEB_PORT`, put that number
in place of 3000. Then sign in and look for your migrations.

**On another computer:** get the same version there, put your `deploy/.env` in its place, start it once with the last
command, then do the steps of this section.

## From v0.1.0

0.2.0 is a new program with a new database. It takes nothing over: no accounts, no migrations, no stored passwords, no
results. The old database stays on your computer as it is, so you can go back.

**v0.1.0 is withdrawn. Until you upgrade, stop it, or let no other computer reach its ports.** It gets no fixes, and it
opens its web page, its database and its other services to every computer that can reach yours. A firewall such as ufw
on the same computer does not close the ports that Docker opens. Read today, not after the upgrade, whether you have to
change passwords: [What to do with the old mailboxes and passwords](#what-to-do-with-the-old-mailboxes-and-passwords).

The backup below needs the old database. If you stopped v0.1.0, first start only that one:
`docker compose -f deploy/docker-compose.yml up -d --wait postgres`. This opens the port of the
database again, so make the backup at once.

0.2.0 needs Docker Compose 2.24 or later. `docker compose version` shows yours. Update it before you stop the old version.

First let running migrations end, or cancel them. Then save the old database, before you check out the new version. If you
changed `POSTGRES_USER` or `POSTGRES_DB`, put your names in place of `emaigrator`.

```sh
[ ! -s emaigrator-v0.1.0.dump ] &&
  [ ! -f scripts/setup.sh ] &&
  docker compose -f deploy/docker-compose.yml exec -T postgres pg_dump -U emaigrator -Fc emaigrator > emaigrator-v0.1.0.part &&
  docker compose -f deploy/docker-compose.yml exec -T postgres pg_restore -f - < emaigrator-v0.1.0.part > /dev/null &&
  mv emaigrator-v0.1.0.part emaigrator-v0.1.0.dump
```

The file `emaigrator-v0.1.0.dump` appears only when the backup is whole, and this never replaces one that is there. For a
newer backup, give the old file another name first. Copy the file to another disk or computer.

The block does nothing, and says nothing, in two cases: `emaigrator-v0.1.0.dump` is there already, or you have checked out
0.2.0 already. In the second case first do the step "Containers of v0.1.0 still run" at the end of this section.

Then stop the old version. This stops nothing as long as there is no backup:

```sh
[ -s emaigrator-v0.1.0.dump ] &&
  docker compose -f deploy/docker-compose.yml down &&
  { [ ! -f deploy/.env ] || grep -q '^[^#]*EMAIGRATOR_VERSION' deploy/.env || { [ ! -e deploy/.env.v0.1.0 ] && mv deploy/.env deploy/.env.v0.1.0; }; }
```

It worked when Docker lists the old containers as removed, and an old `deploy/.env` is now `deploy/.env.v0.1.0`. If it
prints nothing, look for `emaigrator-v0.1.0.dump`: when it is missing or empty, make the backup first. When it is there,
no container was left to stop. The blocks of this page never replace a settings file that is there. Are the containers
gone, but `deploy/.env` still has its old name and no line `EMAIGRATOR_VERSION`? Then the name `deploy/.env.v0.1.0` is
taken: give that file another name, keep it, and paste the block again.

Then get the new version. `setup.sh` writes a new `deploy/.env`. If you used 0.2.0 here before, its old file comes back:

```sh
git fetch --tags &&
  git checkout v0.2.0 &&
  { [ -f deploy/.env ] || [ ! -f deploy/.env.v0.2.0 ] || mv deploy/.env.v0.2.0 deploy/.env; } &&
  { grep -qs '^[^#]*EMAIGRATOR_VERSION' deploy/.env || sh scripts/setup.sh; }
```

Git refuses the checkout when you changed a file of the repository: `git stash` puts your change aside. Then paste the
block again.

Before you start it, look into `deploy/.env.v0.1.0`. If there is no such file, go on to the next block.

- **`COMPOSE_PROJECT_NAME`:** if the line is there, copy it into the new `deploy/.env` now. Later is too late, because
  another name is another, empty installation.
- **`WEB_PORT`:** if you changed it, copy that line too.
- **Leave there:** the old passwords, the keys and `WEB_ORIGIN`. `WEB_ORIGIN` means something else now.

Then start it:

```sh
git checkout v0.2.0 &&
  grep -q '^[^#]*EMAIGRATOR_VERSION' deploy/.env &&
  docker compose -f deploy/docker-compose.yml up -d --wait
```

It worked when `curl -fsS http://localhost:3000/health` answers `{"status":"ok"}`. With another `WEB_PORT`, put that number
in place of 3000. The next step is the first account: see the [quickstart](../README.md#quickstart).

**Containers of v0.1.0 still run, because you checked out 0.2.0 too early?** Go back to the old files and start only the old
database. This deletes no data:

```sh
git checkout v0.1.0 &&
  docker compose -f deploy/docker-compose.yml down --remove-orphans &&
  docker compose -f deploy/docker-compose.yml up -d --wait postgres
```

Then begin again with the backup at the top of this section.

### What to do with the old mailboxes and passwords

- **Did v0.1.0 run with a default key or password?** Look into its settings file: `deploy/.env`, or after the upgrade
  `deploy/.env.v0.1.0`. The answer is yes when there was no such file, or when `SECRET_MASTER_KEY`, `JWT_SIGNING_KEY` or
  `POSTGRES_PASSWORD` is missing in it or still begins with `change-me`. If the answer is yes and other computers could reach
  v0.1.0, somebody may have read or changed your migrations and used the stored passwords. Without a firewall in front of
  your computer, every computer in its network could reach it. Then change the passwords of the mailboxes. For the
  Microsoft 365 app, make a new client secret and delete the old one under Certificates & secrets: the old one works until
  you delete it or it expires.
- **A mailbox that v0.1.0 copied in part: choose "Check and repair" on the web page as the first step**, not a new copy. A
  new copy would bring that mail a second time, because v0.1.0 left no mark on its copies. "Check and repair" (Reconcile)
  also compares the Message-ID of each mail. The command line cannot start this: its `reconcile` needs a migration that
  0.2.0 made.
- **v0.1.0 never deleted stored passwords.** When you no longer need it, delete its three volumes:
  `docker volume rm emaigrator_pgdata emaigrator_rabbitdata emaigrator_redisdata`. Delete `emaigrator-v0.1.0.dump` and
  `deploy/.env.v0.1.0` too. With a `COMPOSE_PROJECT_NAME` of your own, the names of the volumes begin with that.

### Back to v0.1.0

Only for a short time, for example to read an old result. v0.1.0 is withdrawn and gets no fixes: let no other computer
reach its ports. Your migrations of 0.2.0 stay in their own volume. When this computer has no images of v0.1.0 any more,
Docker builds them from the old files, which takes some minutes.

```sh
git checkout v0.1.0 &&
  docker compose -f deploy/docker-compose.yml down --remove-orphans &&
  { ! grep -qs '^[^#]*EMAIGRATOR_VERSION' deploy/.env || { [ ! -e deploy/.env.v0.2.0 ] && mv deploy/.env deploy/.env.v0.2.0; }; } &&
  { [ ! -f deploy/.env.v0.1.0 ] || { [ ! -e deploy/.env ] && mv deploy/.env.v0.1.0 deploy/.env; }; } &&
  docker compose -f deploy/docker-compose.yml up -d
```

It worked when `curl -fsS http://localhost:8080/health` answers with `"status":"Healthy"`. That can take a minute. With another
`API_PORT`, put that number in place of 8080.

To return to 0.2.0 later:

```sh
docker compose -f deploy/docker-compose.yml down &&
  { [ ! -f deploy/.env ] || grep -q '^[^#]*EMAIGRATOR_VERSION' deploy/.env || { [ ! -e deploy/.env.v0.1.0 ] && mv deploy/.env deploy/.env.v0.1.0; }; } &&
  { [ ! -f deploy/.env.v0.2.0 ] || { [ ! -e deploy/.env ] && mv deploy/.env.v0.2.0 deploy/.env; }; } &&
  git checkout v0.2.0 &&
  docker compose -f deploy/docker-compose.yml up -d --wait
```

Did one of the two blocks above start nothing, and no message says why? Then a name is taken. If `deploy/.env` has a line
`EMAIGRATOR_VERSION`, give `deploy/.env.v0.2.0` another name, else `deploy/.env.v0.1.0`. Keep that file, and paste the
same block again.

Does 0.2.0 then not start, and its log says `password authentication failed`? Then the file that you renamed is the right
one. Give `deploy/.env` another name, rename the other file to `deploy/.env`, and paste the block again. Keep both files.

### What is different

- **The web page answers only on the computer that it runs on.** v0.1.0 also answered other computers. For
  those, use https: see [the README](../README.md#https-and-other-computers).
- **PostgreSQL has no port on your computer any more.** Commands reach it as in the section "Back up".
- **The log of a migration begins with the first message that was read.** v0.1.0 showed the newest mail first.
- **The command line has no `--match` any more.** `reconcile` always compares by its own mark, then by Message-ID.
- **Logs go to standard error.** `docker compose -f deploy/docker-compose.yml logs emaigrator` shows them.
- **Some names in an old `deploy/.env` are not read any more**, and no message says so. The list:

<details>
<summary>Names in an old deploy/.env that are not read any more</summary>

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

</details>

Metrics are on a page of their own when `EMAIGRATOR_TELEMETRY__METRICS_LISTEN` is set. Every setting is in
[`deploy/emaigrator.example.toml`](../deploy/emaigrator.example.toml).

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
2. Put the new program in place of the old one, and start it. `serve`, `preflight`, `run`, `resume` and `reconcile`
   bring the database up to date, and `emaigrator migrate` does only that.
3. To go back, restore the backup into an empty database and start the old program.

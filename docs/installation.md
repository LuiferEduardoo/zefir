# Installation

Zefir installs as a hardened systemd service, in one of two modes:

| Mode | Runs | Use it for |
|---|---|---|
| `all-in-one` | `zefir-control serve --with-agent` (`zefir-control.service`): the API, the dashboard and the embedded agent | A single server, or the first server of a fleet |
| `agent` | `zefir-agent run` (`zefir-agent.service`), enrolled with an existing Control Plane | Every other server of a fleet ([multi-server](multi-server.md)) |

Pick your path:

| Your server | Go to |
|---|---|
| New, nothing on ports 80/443 | [Fresh server](#fresh-server) |
| Already runs nginx in front of Docker containers | [Server with nginx and Docker apps](#server-with-nginx-and-docker-apps) |
| Joins an existing Zefir fleet | [Another server joining the fleet](#another-server-joining-the-fleet) |

> **Versions.** `v0.1.0` is the first published release. Registry
> credentials (`zefir registries`, the `docker login` import), the
> installer's refusal when ports 80/443 are taken, the agent's wait for
> Caddy at startup and the dashboard's service-link fix landed after it:
> use a newer release, or [build from source](#from-source).

## Fresh server

### 1. Before you start

| Requirement | Check |
|---|---|
| Linux with systemd, run as root | Tested: Ubuntu 22.04/24.04, Debian 12/13. Best effort: Rocky Linux/AlmaLinux 9, Fedora. Others get a warning and continue. |
| `x86_64` or `aarch64` | `uname -m` |
| A DNS **A** (and only if the server has IPv6, **AAAA**) record for the dashboard domain, pointing to the server, **before** installing | `getent hosts cp.example.com` |
| Ports 80 and 443 open to the Internet, **also in the cloud provider's firewall or security group** | Let's Encrypt validates through them |
| Ports 80, 443, 8443 and 8444 free on the server | `ss -ltnp '( sport = :80 or sport = :443 or sport = :8443 or sport = :8444 )'` |
| At least 1 GiB free in `/var/lib/zefir` (5 GiB recommended) | `df -h /var/lib` |

Docker is installed when missing (Docker's convenience script on
Ubuntu/Debian). Port 8444 (the gRPC listener for agents) only needs to be
reachable by your other servers.

### 2. Install

```bash
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
  | sudo sh -s -- --domain cp.example.com --acme-email ops@example.com
```

Without `--domain`, it starts the [interactive installer](#the-interactive-installer),
which asks for the domain and the email.

### 3. What you will see

Abridged, in order:

```text
zefir-install: Ubuntu 24.04.1 LTS: supported
zefir-install: running: /usr/local/bin/zefir install --mode all-in-one --domain cp.example.com --acme-email ops@example.com --yes
Checks
  [ ok ] architecture  x86_64
  [ ok ] privileges    running as root
  [ ok ] port 80       free
  …
  [ ok ] dns           cp.example.com resolves to this server (203.0.113.10)
…
[1/…] …                              # each step of the summary
  waiting for zefir-control on http://127.0.0.1:8443/healthz
  reading the setup token in /var/lib/zefir/setup-token
  waiting for the certificate of cp.example.com (Let's Encrypt, up to 90 s)
Zefir is running.

  Dashboard:    https://cp.example.com/
  Setup token:  Jq3…

Open the dashboard and paste the setup token to create the first administrator.
The token works once and changes if zefir-control restarts before you use it
(read it again with: sudo cat /var/lib/zefir/setup-token).
```

A `[FAIL]` check stops the installer before it changes anything (see
[troubleshooting](#troubleshooting)). Each wait lasts at most 90 seconds;
only the first one (`/healthz`) is fatal.

### 4. Create the first administrator

1. Open `https://cp.example.com/`. With no user yet, the dashboard sends you
   to `/setup`.
2. Fill in **Setup token** (the one printed), **Admin username** (`admin` by
   default), **Password** (at least 12 characters) and **Confirm password**.
3. Submit: you are signed in. The token works once; the file is removed as
   soon as a user exists.

Lost the token? `sudo cat /var/lib/zefir/setup-token`. Prefer the command
line?

```bash
sudo -u zefir zefir-control --config /etc/zefir/zefir.toml user create --username admin
```

If the message says **the certificate is not issued yet**, see
[certificate not issued](#certificate-not-issued). Meanwhile the dashboard is
reachable through an SSH tunnel:

```bash
ssh -N -L 8443:127.0.0.1:8443 root@server   # then open http://127.0.0.1:8443/
```

### 5. Next steps

Go to [after installing](#after-installing): CLI login, CI, private images.

## Server with nginx and Docker apps

Zefir's Caddy needs ports 80 and 443. When nginx holds them, the installer
**refuses** unless at least one container is migrated, so that nginx hands
the ports over to Caddy. Nothing changes before that check:

```text
Caddy cannot be started, and the Control Plane does not run without it: port 80 is held by nginx on the host; port 443 is held by nginx on the host. Free ports 80 and 443 (stop or reconfigure what holds them) and run `zefir install` again, or migrate nginx's containers with `--migrate all` (or `--migrate <container>,…`; the migration screen of the terminal interface) so nginx hands ports 80/443 over to Caddy. Nothing was changed.
```

When anything other than nginx holds 80 or 443, a migration cannot help:
free the ports first.

What a migration does, in short ([full guide](migration.md)):

- Each selected container becomes a Zefir service: same image, environment
  (credentials become sealed secrets), volumes (mounted in place, never
  copied) and the domains of its nginx sites.
- Caddy takes 80/443. nginx keeps serving the sites you did not migrate,
  in plain HTTP, behind Caddy on `--nginx-port` (default 8080).
- Old containers are **stopped, not removed**. Everything changed is backed
  up first, under `/var/lib/zefir/migration/<timestamp>/`.

### 1. Back up your databases

Zefir mounts the same volumes and never deletes them, but a migration
restarts every selected container (databases use `stop-first`, so they are
down until the new container passes its probe). Take a real dump first:

```bash
docker exec <postgres-container> pg_dumpall -U postgres > /root/pg-backup.sql
docker exec <mysql-container> sh -c 'mysqldump -uroot -p"$MYSQL_ROOT_PASSWORD" --all-databases' > /root/mysql-backup.sql
```

### 2. Make private images pullable

Zefir pulls through the Docker Engine API, which never reads
`~/.docker/config.json`. The migration therefore **imports root's
`docker login` credentials** from `/root/.docker/config.json`, for the
registries of the selected images, unless Zefir already has one:

```bash
# As root, with a GitHub token that has the read:packages scope
echo "$GHCR_TOKEN" | docker login ghcr.io -u <github-user> --password-stdin
```

Only plain `auths` entries are imported. Entries kept by a credential helper
(`credsStore`, `credHelpers`) or holding an identity token are skipped, and
an image that cannot be pulled fails its deployment (that service is
restored).

When the Control Plane already runs (a later migration, or an agent node of
an existing fleet), you can add the credential directly instead:

```bash
zefir registries add ghcr.io --username <github-user>   # prompts for the token (read:packages)
```

### 3. Install the binaries, then preview

`install.sh --dry-run` only prints the `zefir install` command it would
run; it does not show the migration. Install the binaries first, then
preview with `zefir install --dry-run`:

```bash
# Installs the binaries and opens the interactive installer: press q to quit
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh | sudo sh

# Preview: checks, candidates, summary and every change, nothing applied
sudo zefir install --mode all-in-one --domain cp.example.com \
  --acme-email ops@example.com --migrate all --no-tui --dry-run
```

Read the preview:

| Look for | Meaning |
|---|---|
| `[ready]` | Maps 1:1 to a Zefir service. |
| `[review]` and its findings | Something nginx did is not replicated (extra `location`s, auth, headers, static files…): see [what needs manual review](migration.md#what-needs-manual-review). |
| `[unsupported]` | Never migrated (host networking, privileged, no image reference…). |
| `migration: would migrate \`shop-api-1\` as shop/api` | The service each container becomes. |
| `… is stop-first (…): it is down from stopping … until its new container is ready` | That service (a database) has downtime during its cutover. |

**Migrate a Compose project's services together.** Migrated services do not
join the old Compose network: they reach each other by **Zefir service
name** on their project network. A service that calls a sibling by its
Compose name breaks when only one of them is migrated, and breaks too if
the preview shows the sibling renamed (slugs are lowercase, at most 20
characters, `-2` when taken).

### 4. Migrate

```bash
# Everything that can be migrated
sudo zefir install --mode all-in-one --domain cp.example.com \
  --acme-email ops@example.com --migrate all --yes

# Or by container name or project/service
sudo zefir install --mode all-in-one --domain cp.example.com \
  --acme-email ops@example.com --migrate shop/api,shop/db,blog --yes
```

Or run `sudo zefir install` and pick services on the **Migration** screen
(Space ticks, **Migrate all**, **Choose services**, **Skip**).

`--nginx-port PORT` (default 8080, never 80 or 443) is the port nginx keeps
serving the non-migrated sites on, behind Caddy. It is **not** a loopback
port:

| nginx runs | It listens on |
|---|---|
| On the host | `<zefir-edge gateway>:<nginx-port>` (for example `172.18.0.1:8080`): reachable from the host and from containers, not from outside |
| In a container that does not publish 80/443 | `<nginx-port>` inside the container, which joins the `zefir-edge` network |
| In a container that publishes 80/443 | Nothing: Docker cannot unpublish a port, so the container is stopped and every site it serves must be migrated |

Change it only when the port is taken on that address.

### 5. Read the result

The final message ends with one sentence per outcome:

```text
Zefir is running. … Migrated: shop-api-1, blog. Restored shop-db-1: <reason>. Registry credentials imported from `docker login`: ghcr.io (manage them with `zefir registries`). Backup: /var/lib/zefir/migration/20261223T042640Z.
```

| Word | Meaning |
|---|---|
| `Migrated` | Served by Zefir now; the old container is stopped. |
| `Restored <name>: <reason>` | That service failed: its Zefir service was deleted (volumes kept), the old container and its nginx sites are back. Fix the reason before migrating it again. |
| `Backup` | Where `rollback` and `finalize` read from. |

Then check each domain in a browser and in the dashboard.

### 6. Undo or finish

```bash
sudo zefir migrate rollback    # back to nginx and the old containers
sudo zefir migrate finalize    # once everything works: remove the stopped old containers
```

`rollback` deletes the services the migration created (never volumes),
stops Caddy if the migration started it, restarts the old containers and
restores nginx. `finalize` removes the old containers (volumes, images and
nginx files stay); a rollback after it cannot bring them back. Both take
`--backup DIR` (default: the latest migration) and `--yes`. Details:
[rollback](migration.md#rollback), [finalize](migration.md#finalize).

The migration's own admin API token, `zefir-migration` (7 days), should be
[revoked](#known-limitations) when you are done.

## Another server joining the fleet

On the Control Plane create an enrollment token, then run the command it
prints on the new server, as root:

```bash
zefir nodes token create --name edge-1 --tag prod
# on the new server:
curl -fsSL https://cp.example.com/install.sh \
  | ZEFIR_ENROLL_TOKEN=zfe_… sh -s -- --cp https://cp.example.com:8444 --ca-sha256 3b1f…
```

See [enrollment tokens](#enrollment-tokens) and
[multi-server](multi-server.md#install-script).

## After installing

### Use the CLI

1. Create an API token (shown once): in the dashboard, **Settings** → API
   tokens, or on the server:

   ```bash
   sudo -u zefir zefir-control --config /etc/zefir/zefir.toml token create --name laptop
   ```

   The scope defaults to `admin`; add `--scope deploy` (or `read`) for a
   narrower one.

2. Save it in a CLI profile (checked against the server first; prompts for
   the token without echo):

   ```bash
   zefir login --url https://cp.example.com
   zefir login --url https://cp.example.com --profile prod --token-stdin < token.txt
   zefir whoami
   ```

   Profiles live in `~/.config/zefir/config.toml` of the user running
   `zefir`. See [CLI](cli.md).

### Private images

Add a credential once per registry (needs an `admin` token):

```bash
zefir registries add ghcr.io --username <github-user>   # token with read:packages
zefir registries list
```

Or in the dashboard (**Settings**). See
[private registries](deployments.md#private-registries).

### Deploy from CI

1. Create the service's webhook signing secret (shown once; calling again
   rotates it). In the dashboard: the service page → **Deploy webhook** →
   **Rotate webhook secret**. Or through the API:

   ```bash
   curl -s -X POST -H "Authorization: Bearer $ZEFIR_TOKEN" \
     https://cp.example.com/api/v1/projects/shop/services/api/webhook-secret
   ```

2. Add two repository secrets in GitHub:

   | Secret | Value |
   |---|---|
   | `ZEFIR_URL` | `https://cp.example.com` |
   | `ZEFIR_WEBHOOK_SECRET` | The secret from step 1 |

3. Add the workflow from [deployments](deployments.md#ci-github-actions).

## Getting the binaries

`zefir install` installs services, not binaries: the binary of the chosen
mode must already be at `/usr/local/bin/zefir-control` (all-in-one) or
`/usr/local/bin/zefir-agent` (agent); the checks fail otherwise.

### From a release: `install.sh`

`deploy/install.sh` (POSIX `sh`, attached to every release and served by
every Control Plane at `GET /install.sh`, see
[multi-server](multi-server.md#install-script)) checks the distribution,
installs Docker when it is missing, downloads the binaries and verifies each
one against the release's `SHA256SUMS` before installing anything. All its
messages start with `zefir-install:`.

**Mode.** With `--cp` or `ZEFIR_ENROLL_TOKEN` it installs an **agent**;
otherwise **all-in-one**. `--mode all-in-one|agent` forces one.

| Mode and input | What happens |
|---|---|
| all-in-one with `--domain` (or `ZEFIR_DOMAIN`) or `--no-domain` | Installs `zefir`, `zefir-control` and `zefir-agent`, then runs `zefir install --mode all-in-one --domain … [--acme-email …] --yes`: the checks, the [DNS check](#dns-check), the installation, the wait and the final message. |
| all-in-one without a domain, with a terminal | The same binaries, then the [interactive installer](#the-interactive-installer). Piped (`curl … \| sudo sh`), it reads the terminal through `/dev/tty`. |
| all-in-one without a domain and without any terminal | Fails before changing anything: `no terminal for the interactive installer: pass --domain (or ZEFIR_INTERACTIVE=0)`. |
| agent, piped (stdin is not a terminal) | Non-interactive: downloads `zefir-agent`, creates the user, the directories and the unit, enrolls (with `--cp`) and starts the service. |
| agent, from a terminal (`sh install.sh`) | Hand-over to `zefir install --mode agent …`, the token through `ZEFIR_ENROLL_TOKEN`. |

`ZEFIR_INTERACTIVE=0` never starts the interactive installer, `1` always
does; a dry run or a staged install (`DESTDIR`) never does on its own.

| Option | Variable | Meaning |
|---|---|---|
| `--domain HOST` | `ZEFIR_DOMAIN` | All-in-one: the dashboard's domain (passed to `zefir install`). |
| `--acme-email EMAIL` | `ZEFIR_ACME_EMAIL` | Let's Encrypt account email. |
| `--no-domain` | | All-in-one without a domain (dashboard on `127.0.0.1:8443`). |
| `--skip-dns-check` | | Passed to `zefir install`. |
| `--migrate all\|none\|NAMES` | | Passed to `zefir install` (default: nothing is migrated). Unattended, it is applied at once: [preview first](#3-install-the-binaries-then-preview). |
| `--mode all-in-one\|agent` | | Forces the mode. |
| `--install-docker`, `--no-install-docker` | `ZEFIR_INSTALL_DOCKER=auto\|1\|0` | Install Docker when it is missing (default), or fail instead. |
| `--cp`, `--ca-sha256`, `--token`, `--name`, `--tags`, `--force` | `ZEFIR_ENROLL_TOKEN` | Agent enrollment ([multi-server](multi-server.md#install-script)). |
| `--version V` | `ZEFIR_VERSION` | The release to install (default: the script's own). |
| `--dry-run` | | Download and verify, then print what would change; for all-in-one it prints the `zefir install` command it would run, without running it. |
| | `ZEFIR_RELEASE_URL`, `ZEFIR_TARGET` | A mirror; another target ([release assets](#release-assets)). |

`--nginx-port` is not an `install.sh` option: pass it to `zefir install`.

**`sudo` and variables.** `sudo` resets the environment, so
`ZEFIR_DOMAIN=… curl … | sudo sh` loses the variable. Give it after `sudo`,
or use the flags:

```bash
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
  | sudo ZEFIR_DOMAIN=cp.example.com ZEFIR_ACME_EMAIL=ops@example.com sh
```

**Distributions.** systemd and root are required. Read from
`/etc/os-release`:

| Line printed | Distributions |
|---|---|
| `<name>: supported` | Ubuntu 22.04 and 24.04, Debian 12 and 13 |
| `<name>: supported on a best-effort basis (tier 2)` | Rocky Linux and AlmaLinux 9, Fedora |
| `warning: <name> is not a tested distribution … continuing` | Anything else: the binaries are static, but Docker's installation and the services are untested there |

**Docker.** When `docker` is missing, the script installs it before
downloading anything else, unless `--no-install-docker`:

| Distribution (`ID`) | Method |
|---|---|
| `ubuntu`, `debian`, `raspbian`, `fedora` | Docker's convenience script, `https://get.docker.com` (Docker CE and the Compose plugin) |
| `centos`, `rocky`, `almalinux` | `dnf` with Docker's CentOS repository (`download.docker.com/linux/centos/docker-ce.repo`) |
| `rhel` | `dnf` with Docker's RHEL repository |
| others | Fails: install Docker yourself, then run the script again |

Then `systemctl enable --now docker` and `docker info` must answer. The
convenience script is a second remote script run as root, not pinned to a
version: install Docker yourself first (and pass `--no-install-docker`) to
avoid it.

**Truncation.** The whole script runs from a function called on its last
line: a download cut short while piping runs nothing.

### Release assets

Releases are built by `.github/workflows/release.yml` from a tag
`v<version>` (see [development](development.md#cutting-a-release)) and
published under
`https://github.com/LuiferEduardoo/zefir/releases/download/v<version>/`
(`ZEFIR_RELEASE_URL` replaces the base for a mirror; `https://` or `file://`
only):

```text
zefir-agent-<version>-<arch>-unknown-linux-musl     # every node
zefir-<version>-<arch>-unknown-linux-musl           # the CLI and installer (hand-over)
zefir-control-<version>-<arch>-unknown-linux-musl   # the Control Plane, dashboard embedded (hand-over)
install.sh                                          # this script, defaulting to <version>
SHA256SUMS                                          # sha256sum output for every file above
```

The binaries are static (musl), so they run on any Linux distribution with
glibc or musl. `install.sh` verifies each download against `SHA256SUMS`, which
proves the files match each other but not who built them. Every asset also has
a GitHub artifact attestation (keyless build provenance) that ties it to the
release workflow of this repository:

```bash
gh attestation verify zefir-control-<version>-x86_64-unknown-linux-musl \
  --repo LuiferEduardoo/zefir
```

`<arch>` is `x86_64` or `aarch64` (from `uname -m`); the target is always
`<arch>-unknown-linux-musl` (`ZEFIR_TARGET` overrides it). The default version
is the one the script was released with (a Control Plane serves its own
version), so a node gets the agent matching its Control Plane.

### From source

```bash
cargo build --release -p zefir-cli -p zefir-control -p zefir-agent
sudo install -m 755 target/release/zefir target/release/zefir-control \
  target/release/zefir-agent /usr/local/bin/
sudo zefir install
```

Build the dashboard first (`cd web && npm ci && npm run build`): without
`web/build`, `zefir-control` serves a placeholder page instead of the
dashboard.

### Upgrade

Zefir updates itself from version 0.2 on (see [updates](updates.md)): the
dashboard shows new releases, applies them with one click or inside a
maintenance window, and updates every node of the fleet.

By hand, run the same one-liner again (or install newer binaries and run
`sudo zefir install`): every step is idempotent, the service is restarted,
and configuration, master key and enrolled identity are kept.

#### Upgrading from 0.1.0

Version 0.1.0 has no self-updater. Run the install command **once more on
every server**, the Control Plane first, with the same options as the first
install:

```bash
# The Control Plane (the options of the first install, e.g. its domain)
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
  | sudo sh -s -- --domain zefir.example.com

# Every other node (already enrolled: no token is needed)
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
  | sudo sh -s -- --mode agent
```

This installs the new binaries and the self-updater
(`zefir-updater.path`, `zefir-updater.service`, `/var/lib/zefir/update`,
`/var/lib/zefir-updater`, and `zefir` on agent nodes). From then on, later
releases are applied from the dashboard or `zefir update apply`.

## The interactive installer

```bash
sudo zefir install
```

| Screen | What it does |
|---|---|
| Welcome | Choose all-in-one or agent. |
| System checks | Architecture (`x86_64`, `aarch64`), root, systemd, Docker reachable, ports 80 and 443 (and 8443, 8444 all-in-one) free or held by nginx (nginx then has to hand them over through a migration, or the summary is refused), free disk in the data directory (fails below 1 GiB, warns below 5 GiB), the binary of the mode, and where nginx runs. A failed check blocks the installation; `r` checks again. |
| Configuration | All-in-one: domain (required: the dashboard is published on `https://<domain>/`, and agents dial it; `--no-domain` on the command line installs without one), ACME email, data directory. Agent: Control Plane URL, enrollment token (masked), CA fingerprint, node name, ACME email, data directory. Invalid values are reported on their field. |
| Migration | Shown when Docker runs containers Zefir does not manage: each candidate with its image, service name, domains, port, volumes, secret-looking variables, classification (`ready`, `needs_review`, `unsupported`) and every finding with the exact nginx directive. Answer **Migrate all**, **Choose services** (space ticks a candidate; unsupported ones cannot be ticked) or **Skip** (the default). See [migration](migration.md). |
| Summary | The [DNS check](#dns-check) of the domain; every change, in order, with the exact command or file; what is kept (existing configuration, key, identity, Caddy container); the migration, its downtime and, for a partial one, what to review in the sites nginx keeps. Enter applies it (not while the domain does not resolve). |
| Installation | Each step as it runs, its output, then the migration; all-in-one, the [wait for the Control Plane](#what-the-installer-waits-for) and the final message with the dashboard's address and the setup token. |

On exit it prints the final message again (the screen is cleared) and the
equivalent non-interactive command, so the same installation can be
repeated (the enrollment token is never printed: the command reads it from
`ZEFIR_ENROLL_TOKEN`).

Keys: arrows and Tab move, Enter continues, Esc goes back, `q` or Ctrl+C
quits (except while the installation runs).

## Without a terminal

Every screen has a flag. Without a terminal (or with `--yes` or `--no-tui`)
`zefir install` prints the checks, the candidates and the summary, and
applies it only with `--yes`:

```bash
# All-in-one
sudo zefir install --mode all-in-one --domain cp.example.com \
  --acme-email ops@example.com --yes

# Agent (the values `zefir nodes token create` prints)
sudo ZEFIR_ENROLL_TOKEN=zfe_… zefir install --mode agent \
  --cp https://cp.example.com:8444 --ca-sha256 3b1f… [--name edge-1] [--tags prod,eu] --yes
```

| Flag | Meaning |
|---|---|
| `--mode all-in-one\|agent` | The mode (required without a terminal). |
| `--domain HOST` | All-in-one: the dashboard and the API are published on `https://HOST/` through Caddy with a Let's Encrypt certificate (`[auth] public_url`, `[proxy] socket`, `[dashboard] publish`), and the `[grpc]` listener for agents uses this server name. Required all-in-one, unless `--no-domain`. |
| `--no-domain` | All-in-one without a domain: the dashboard stays on `127.0.0.1:8443` (reach it through an SSH tunnel) and no `[grpc]` listener is opened. |
| `--skip-dns-check` | Do not check that the domain resolves to this server (split DNS, a record created later). |
| `--acme-email EMAIL` | Let's Encrypt account email (`caddy.acme_email`). |
| `--data-dir DIR` | Data directory (default `/var/lib/zefir`); another one gets a systemd drop-in that makes it writable. |
| `--cp URL`, `--ca-sha256 HEX`, `--name NAME`, `--tags A,B`, `--force` | Agent enrollment, as for `zefir-agent enroll`. |
| `--token TOKEN` | The enrollment token; prefer `ZEFIR_ENROLL_TOKEN` (arguments are visible to other local users). `ZEFIR_TOKEN`, the API token of the other commands, is never used. |
| `--migrate all\|none\|NAMES` | Containers to migrate, by container name or `project/service`, comma-separated (default `none`). |
| `--nginx-port PORT` | Port nginx keeps serving the sites that are not migrated on, behind Caddy (default 8080, not 80 or 443): on the `zefir-edge` network's gateway for a host nginx, inside the container for an nginx container. |
| `--yes`, `-y` | Apply without asking. |
| `--dry-run` | Print every change instead of making it. |
| `--no-tui` | Never start the full-screen interface. |

Without `--yes` (and without `--dry-run`) it exits with status 1 after the
summary, having changed nothing: `nothing was changed: pass --yes to apply
this plan, or --dry-run to preview it`. Migrating on an agent node also
needs the Control Plane's API: `--url` (or `ZEFIR_URL`) and an admin API
token in `ZEFIR_TOKEN`.

## What it changes

Every step is idempotent: re-running upgrades the unit and keeps existing
configuration files, the master key and an enrolled identity.

1. The `zefir` system user (no login shell, home in the data directory).
2. `/etc/zefir` (`0755`) and the data directory (`0750`, owned by `zefir`).
3. The systemd unit, replaced only when it differs (see
   [systemd units](#systemd-units)).
4. `/run/zefir` (`0750`, `zefir`) and `/run/zefir/caddy` (`0750`,
   `root:zefir`: only root and `zefir` reach the Admin API socket, see
   [security](security.md#caddy-admin-api)), `/etc/tmpfiles.d/zefir.conf`
   (recreates both, plus `/run/zefir/caddy/control` on all-in-one, at boot),
   the `zefir-edge` network (labeled `dev.zefir.managed=true`) and, when ports
   80 and 443 are free, the Caddy edge container `zefir-caddy` (`caddy:2.11`,
   `caddy run --resume`, restarted unless stopped, labeled
   `dev.zefir.infra=caddy`, volumes `zefir-caddy-data` and
   `zefir-caddy-config`, Admin API on `/run/zefir/caddy/caddy-admin.sock`
   with mode `0666` and no TCP listener, as in
   [networking](networking.md#admin-api-exposure)). An existing
   `zefir-caddy` is kept when it is current. One created by an older
   installer (`caddy:2`, no `--resume`) is recreated: the pinned image is
   pulled first (a failed download leaves the old container running), then
   the container is removed and started again with the arguments above. Its
   routes survive: Caddy autosaves every configuration change in the
   `zefir-caddy-config` volume, and the new container resumes from it. An
   outdated container that is stopped or not labeled `dev.zefir.infra=caddy`
   is kept with a note (remove it and re-run the installer). When nginx holds
   80/443, Caddy is started only through a migration of at least one
   container: nginx hands the ports over, then the migration starts Caddy.
   Without one, or when anything else holds 80 or 443, `zefir install` stops
   before changing anything, because neither the Control Plane nor an agent
   runs without Caddy (see [troubleshooting](#ports-80443-are-in-use)).
5. All-in-one: `zefir-control keygen --out /etc/zefir/master.key` (back it
   up) and, when absent, `/etc/zefir/zefir.toml` (`0640`, `root:zefir`):

   ```toml
   listen = "127.0.0.1:8443"
   data_dir = "/var/lib/zefir"
   master_key_file = "/etc/zefir/master.key"

   [auth]                       # with --domain
   public_url = "https://cp.example.com"

   [proxy]                      # with --domain
   socket = "/run/zefir/caddy/control/http.sock"

   [dashboard]                  # with --domain
   publish = true

   [caddy]
   admin_socket = "/run/zefir/caddy/caddy-admin.sock"
   acme_email = "ops@example.com"

   [grpc]                       # with --domain
   listen = "0.0.0.0:8444"
   server_names = ["cp.example.com"]
   ```

   An existing `zefir.toml` is kept as it is; the summary says which
   settings publish the dashboard when they are missing (see
   [dashboard](dashboard.md#access-on-a-domain)).

   Agent: `zefir-agent enroll` (token through the environment) unless the
   node is enrolled (`<data_dir>/tls/node.pem`, or `--force`), then
   `/etc/zefir/agent.toml` when absent (`data_dir`, the enrolled
   `node_name`, `control_plane.url`, `caddy.acme_email`).
6. `systemctl daemon-reload`, `enable` and `restart` of the service.
7. The [migration](migration.md), when one was chosen.

### systemd units

| Unit | Mode | `ExecStart` |
|---|---|---|
| `/etc/systemd/system/zefir-control.service` (`deploy/systemd/zefir-control.service`) | all-in-one | `zefir-control --config /etc/zefir/zefir.toml serve --with-agent` |
| `/etc/systemd/system/zefir-agent.service` (`deploy/systemd/zefir-agent.service`) | agent | `zefir-agent run --config /etc/zefir/agent.toml` |

Both run as `zefir` with the `docker` group, restart on failure and are
sandboxed (`NoNewPrivileges`, `ProtectSystem=strict` with only the data
directory and `/run/zefir` writable, no capabilities; see
[security](security.md#node-installer)). A non-default data directory gets
`<unit>.service.d/data-dir.conf` with its `ReadWritePaths`.

Both modes also install the self-updater ([updates](updates.md)):
`/etc/systemd/system/zefir-updater.path` (enabled and started), which starts
the root oneshot `/etc/systemd/system/zefir-updater.service`
(`zefir update apply-staged`) when a service requests an update, plus
`/var/lib/zefir/update` (`0770 root:zefir`) and `/var/lib/zefir-updater`
(`2750 root:zefir`).

```bash
systemctl status zefir-control        # or zefir-agent
journalctl -u zefir-control -f
```

## DNS check

All-in-one with a domain, before changing anything, the installer resolves
the domain (A and AAAA records, through the system resolver) and compares the
addresses with this server's own:

| Result | Outcome |
|---|---|
| No address | Fails: `<domain> does not resolve: create an A record pointing to this server, then run the installer again (or pass --skip-dns-check)`. A dry run only warns. |
| One address is this server's | Passes. |
| Only other addresses | Warns and continues: fine behind 1:1 NAT (most clouds, where the public address is not on an interface), otherwise DNS points elsewhere and the certificate will fail. |
| An AAAA record, but no global IPv6 address here | Warns: Let's Encrypt prefers IPv6, so validation would likely fail. Remove the record or configure IPv6. |

No third-party service is asked for the server's public address.

## What the installer waits for

All-in-one (not in a dry run), after the last step, at most 90 seconds
each:

| Wait | On timeout |
|---|---|
| `http://127.0.0.1:8443/healthz` answers | **Error**: `zefir-control is installed but did not answer on http://127.0.0.1:8443/healthz within 90 s: check \`journalctl -u zefir-control\`` |
| The setup token in `<data_dir>/setup-token` (mode `0600`), while no user exists | `Setup token:  not written yet: sudo cat /var/lib/zefir/setup-token` |
| With a domain: `https://<domain>/healthz` with a valid certificate, requested through Caddy on `127.0.0.1:443` | `The certificate is not issued yet (<error>). Caddy keeps retrying on its own.` |

When a user already exists, the message says `An administrator exists: sign
in on the dashboard.` instead of a token.

## Enrollment tokens

An agent joins with a one-time enrollment token, created by an admin:

| Where | How |
|---|---|
| CLI | `zefir nodes token create [--name N] [--tag T]… [--ttl 15m]` |
| Control Plane host | `zefir-control node token create [--name N] [--tag T]… [--ttl-mins 15]` |
| Dashboard | **Fleet** → **Enroll a node** |
| API | `POST /api/v1/nodes/enroll-tokens` |

Each prints the token (once), the fleet CA's SHA-256 fingerprint and an
install command. The command is `curl … /install.sh | … sh -s -- …` when
`auth.public_url` is an `https://` URL, otherwise a bare `zefir-agent enroll
…` for a node with the agent already installed. The token is single-use and
expires (15 minutes by default). Details:
[multi-server](multi-server.md#enrollment).

## Uninstall

There is no uninstall command. To remove Zefir by hand, as root:

```bash
# A remote node: revoke it on the Control Plane first
zefir nodes revoke edge-1

# Stop and remove the service (zefir-control on all-in-one, zefir-agent on a node)
systemctl disable --now zefir-control
rm -f /etc/systemd/system/zefir-control.service
rm -rf /etc/systemd/system/zefir-control.service.d
# The self-updater
systemctl disable --now zefir-updater.path
rm -f /etc/systemd/system/zefir-updater.path /etc/systemd/system/zefir-updater.service
systemctl daemon-reload

# The runtime directories (the Caddy Admin API and dashboard sockets) and
# their boot-time entry
rm -f /etc/tmpfiles.d/zefir.conf
rm -rf /run/zefir

# Zefir's containers (services and Caddy) and the edge network
docker ps -a --filter label=dev.zefir.managed=true
docker rm -f zefir-caddy <service containers…>
docker network rm zefir-edge

# Binaries, configuration, data (cp.db, agent.db, backups, the setup-token
# file) and the user
rm -f /usr/local/bin/zefir /usr/local/bin/zefir-control /usr/local/bin/zefir-agent
rm -f /usr/local/bin/zefir*.previous
rm -rf /etc/zefir /var/lib/zefir /var/lib/zefir-updater
userdel zefir
```

Keep a copy of `/var/lib/zefir` and `/etc/zefir/master.key` if you may want
the data back: `cp.db` is unreadable without the master key. Volumes
(including `zefir-caddy-data`, which holds the certificates) are never
removed by Zefir; remove them with `docker volume rm` if you want to. After a
[migration](migration.md), run `zefir migrate rollback` before uninstalling
if the old containers and nginx should serve again. Docker, when `install.sh`
installed it, stays: remove it with your package manager if nothing else uses
it. Remove the domain's DNS record if it should not point to the server any
more.

## Troubleshooting

| Symptom | Cause | Fix |
|---|---|---|
| `curl: (22) The requested URL returned error: 404` and nothing else happens | No published release has `install.sh` at that URL (`releases/latest` ignores drafts), or `--version`/`ZEFIR_RELEASE_URL` names one that does not exist (`cannot download …/SHA256SUMS`) | Check the [releases page](https://github.com/LuiferEduardoo/zefir/releases); otherwise [build from source](#from-source). |
| `[FAIL] port 80 held by …`, or `Caddy cannot be started, …` | Something holds 80/443 (or 8443/8444) | [Ports in use](#ports-80443-are-in-use). |
| `<domain> does not resolve: create an A record …` | No DNS record yet, or not propagated | Create the A record, wait, run again. `--skip-dns-check` only for split DNS. |
| `did not answer on http://127.0.0.1:8443/healthz within 90 s` | `zefir-control` crashed, or waits for Caddy | `journalctl -u zefir-control -e` (`zefir-agent` on a node). A Caddy warning there: next row. |
| `cannot reach the Caddy Admin API, retrying` in the journal | `zefir-caddy` missing or stopped | ["cannot reach the Caddy Admin API"](#cannot-reach-the-caddy-admin-api). |
| `The certificate is not issued yet (…)` | DNS, firewall or Let's Encrypt limits | [Certificate not issued](#certificate-not-issued). |
| A deployment fails with `unauthorized` (or `denied`) pulling an image | No registry credential for a private image | `zefir registries add <host> --username <user>` with a token that can read packages (`read:packages` for `ghcr.io`), then deploy again. A migrated container is restored instead. |
| The dashboard shows **Page not found** after clicking a service (from deployments, health, shedding, a node or a project page) | v0.1.0 built those links as `/projects/projects/…` | Upgrade to a release after v0.1.0, or open `/projects/<project>/services/<service>` directly. |
| The setup page says `Invalid setup token` | The token changed (the service restarted) or was already used | `sudo cat /var/lib/zefir/setup-token`; no file means an administrator exists: sign in. |

### Ports 80/443 are in use

Caddy, which the Control Plane and every agent need to start, publishes ports
80 and 443. When something else holds them, `zefir install` stops before
changing anything (the terminal interface refuses the summary; a dry run
reports it the same way), naming what holds each port (`Caddy cannot be
started, and the Control Plane does not run without it: port 80 is held by
…`). See who:

```bash
ss -ltnp '( sport = :80 or sport = :443 or sport = :8443 or sport = :8444 )'
docker ps --format '{{.Names}} {{.Ports}}'   # a docker-proxy above is a container
```

Then either stop or reconfigure that server, or, when it is nginx in front of
Docker containers, [migrate](#server-with-nginx-and-docker-apps) them:
nginx hands 80/443 over to Caddy and keeps the sites it still serves behind
it on `--nginx-port`. A migration cannot free a port held by anything other
than nginx, and ports 8443/8444 (all-in-one) must be free.

### "cannot reach the Caddy Admin API"

The Control Plane (or `zefir-agent`) talks to Caddy through
`/run/zefir/caddy/caddy-admin.sock`. When it cannot reach it at startup it
waits: `journalctl -u zefir-control` (or `-u zefir-agent`) shows `cannot
reach the Caddy Admin API, retrying: is the \`zefir-caddy\` container
running?` with the attempt number, retried after 1 s and then up to every
30 s ([networking](networking.md#managed-configuration)). The service starts
as soon as Caddy answers; while it waits, the dashboard and the API do not
answer, so the installer's `/healthz` wait can time out. Check:

```bash
docker ps -a --filter name=zefir-caddy     # exists and is "Up"?
docker logs zefir-caddy                    # why it stopped, if it did
ls -l /run/zefir/caddy/                    # caddy-admin.sock present?
ss -ltnp '( sport = :80 or sport = :443 )' # who holds the web ports
```

No `zefir-caddy` container means it was never started, usually because
ports 80/443 were held by another server when an older installer (v0.1.0)
ran: free them (above) and run `zefir install` again, which starts Caddy and
keeps the rest. A stopped one starts with `docker start zefir-caddy`.

### Certificate not issued

Caddy keeps retrying on its own; the installer never retries (Let's Encrypt
allows 5 failed validations per hour per hostname).

| Check | How |
|---|---|
| The A/AAAA record points to this server | `getent ahosts cp.example.com` |
| Ports 80/443 open in the cloud firewall or security group | From another machine: `curl -I http://cp.example.com/` |
| No AAAA record without working IPv6 | Remove it, or configure IPv6 |
| What Caddy says | `docker logs zefir-caddy 2>&1 \| grep -i -e acme -e error` |

Meanwhile, use the [SSH tunnel](#4-create-the-first-administrator).

## Known limitations

- **`install.sh` only checks `SHA256SUMS`.** That catches corruption and a
  mirror serving other files, not a compromised release; the build
  provenance attestations must be checked by hand with `gh attestation
  verify` ([release assets](#release-assets)). The Docker installation runs
  Docker's unpinned convenience script.
- **Limited real-host validation.** The installer is tested with fakes,
  staged installs and Docker integration tests, plus manual runs on a VPS;
  the migration of a host nginx has seen the least real-world use. Preview
  with `--dry-run` first.
- **The TUI summary does not scroll.** A long summary is cut at the bottom
  of the terminal; use a taller terminal, or `--no-tui` (without `--yes`)
  to print the whole summary without changing anything.
- **The first administrator is created in the browser.** The installer
  prints the one-time setup token instead of creating a user; see
  [create the first administrator](#4-create-the-first-administrator).
- **The migration's API token.** An all-in-one migration creates the admin
  API token `zefir-migration` (7 days) and stores it in
  `<data_dir>/migration/api-token` (`0600`, root) for `zefir migrate
  rollback`/`finalize`. Revoke it once you no longer need it (a later
  `zefir migrate` command that needs the API creates a new one):

  ```bash
  TOKEN=$(sudo cat /var/lib/zefir/migration/api-token)
  curl -s -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8443/api/v1/tokens   # find the zefir-migration id
  curl -X DELETE -H "Authorization: Bearer $TOKEN" http://127.0.0.1:8443/api/v1/tokens/<id>
  sudo rm /var/lib/zefir/migration/api-token
  ```

  Or delete it in the dashboard (**Settings** → API tokens) and remove the
  file.

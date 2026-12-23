# Installation

`zefir install` sets up Zefir on a Linux server with systemd and Docker, as a
hardened systemd service, in one of two modes:

| Mode | Runs | Use it for |
|---|---|---|
| `all-in-one` | `zefir-control serve --with-agent` (`zefir-control.service`): the API, the dashboard and the embedded agent | A single server, or the first server of a fleet |
| `agent` | `zefir-agent run` (`zefir-agent.service`), enrolled with an existing Control Plane | Every other server of a fleet ([multi-server](multi-server.md)) |

Run it as root. With a terminal it is a full-screen installer; with flags
(and `--yes`) it runs unattended. **Nothing on the host changes before the
summary is confirmed** (or `--yes` is given); `--dry-run` prints every change
instead of making it.

> The release workflow exists but has not published a release yet (see
> [known limitations](#known-limitations)): until then, build the binaries
> [from source](#from-source) and run `zefir install`.

## Quick path

**A single server** (all-in-one). Before you start: a server with systemd
(Ubuntu 22.04/24.04 or Debian 12/13 are tested), an A record of the domain
pointing to it, and ports 80 and 443 open to the Internet (also in the cloud
provider's firewall or security group):

```bash
# Unattended:
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
  | sudo sh -s -- --domain cp.example.com --acme-email ops@example.com

# Or interactive (it asks for the domain and the email):
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh | sudo sh

# Then open the https://cp.example.com/ link it prints and paste the setup
# token it prints to create the first administrator.
```

From binaries built from source, the same installation is:

```bash
sudo zefir install                       # interactive
sudo zefir install --mode all-in-one --domain cp.example.com \
  --acme-email ops@example.com --yes
```

**Another server joining the fleet** (agent): on the Control Plane create an
enrollment token, then run the command it prints on the new server:

```bash
zefir nodes token create --name edge-1 --tag prod
# on the new server, as root:
curl -fsSL https://zefir.example.com/install.sh \
  | ZEFIR_ENROLL_TOKEN=zfe_… sh -s -- --cp https://cp.example.com:8444 --ca-sha256 3b1f…
```

## Getting the binaries

`zefir install` installs services, not binaries: the binary of the chosen
mode must already be at `/usr/local/bin/zefir-control` (all-in-one) or
`/usr/local/bin/zefir-agent` (agent); the checks screen fails otherwise.

### From a release: `install.sh`

`deploy/install.sh` (POSIX `sh`, attached to every release and served by
every Control Plane at `GET /install.sh`, see
[multi-server](multi-server.md#install-script)) checks the distribution,
installs Docker when it is missing, downloads the binaries and verifies each
one against the release's `SHA256SUMS` before installing anything:

```bash
# A new server, unattended (cloud-init, CI):
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
  | sudo sh -s -- --domain cp.example.com --acme-email ops@example.com

# The same, asking for the domain and the email on the terminal:
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh | sudo sh
```

**Mode.** With `--cp` or `ZEFIR_ENROLL_TOKEN` it installs an **agent** (the
command a Control Plane prints for a new node); otherwise **all-in-one**.
`--mode all-in-one|agent` forces one.

| Mode and input | What happens |
|---|---|
| all-in-one with `--domain` (or `ZEFIR_DOMAIN`) or `--no-domain` | Installs `zefir`, `zefir-control` and `zefir-agent`, then runs `zefir install --mode all-in-one --domain … [--acme-email …] --yes`: the [DNS check](#dns-check), the installation, the wait and the final message with the dashboard's address and the setup token. |
| all-in-one without a domain, with a terminal | The same binaries, then the [interactive installer](#the-interactive-installer), which asks for the domain. Piped (`curl … \| sudo sh`), it reads the terminal through `/dev/tty`. |
| all-in-one without a domain and without any terminal | Fails before changing anything, printing the command to run with `--domain` (or `--no-domain`). |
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
| `--migrate all\|none\|NAMES` | | Passed to `zefir install` (default: nothing is migrated). |
| `--mode all-in-one\|agent` | | Forces the mode. |
| `--install-docker`, `--no-install-docker` | `ZEFIR_INSTALL_DOCKER=auto\|1\|0` | Install Docker when it is missing (default), or fail instead. |
| `--cp`, `--ca-sha256`, `--token`, `--name`, `--tags`, `--force` | `ZEFIR_ENROLL_TOKEN` | Agent enrollment ([multi-server](multi-server.md#install-script)). |
| `--version V` | `ZEFIR_VERSION` | The release to install (default: the script's own). |
| `--dry-run` | | Download and verify, then print what would change. |
| | `ZEFIR_RELEASE_URL`, `ZEFIR_TARGET` | A mirror; another target ([release assets](#release-assets)). |

**`sudo` and variables.** `sudo` resets the environment, so
`ZEFIR_DOMAIN=… curl … | sudo sh` loses the variable. Give it after `sudo`,
or use the flags:

```bash
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
  | sudo ZEFIR_DOMAIN=cp.example.com ZEFIR_ACME_EMAIL=ops@example.com sh
```

**Distributions.** systemd and root are required. Tested (tier 1): Ubuntu
22.04 and 24.04, Debian 12 and 13. Best effort (tier 2): Rocky Linux and
AlmaLinux 9, Fedora. Any other distribution (read from `/etc/os-release`) gets
a warning and the installation continues: the binaries are static, but
Docker's installation and the services are only tested on the ones above.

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
```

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
| Installation | Each step as it runs, its output, then the migration; all-in-one, the [wait for the Control Plane](#after-installing-all-in-one) and the final message with the dashboard's address and the setup token. |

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
| `--nginx-port PORT` | Port nginx keeps serving the sites that are not migrated on, behind Caddy (default 8080): on the `zefir-edge` network's gateway for a host nginx, inside the container for an nginx container. |
| `--yes`, `-y` | Apply without asking. |
| `--dry-run` | Print every change instead of making it. |
| `--no-tui` | Never start the full-screen interface. |

Without `--yes` it exits with status 1 after the summary, having changed
nothing. Migrating on an agent node also needs the Control Plane's API:
`--url` (or `ZEFIR_URL`) and an admin API token in `ZEFIR_TOKEN`.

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
| No address | Fails: create an A record pointing to this server, then run the installer again (or `--skip-dns-check`). A dry run only warns. |
| One address is this server's | Passes. |
| Only other addresses | Warns and continues: fine behind 1:1 NAT (most clouds, where the public address is not on an interface), otherwise DNS points elsewhere and the certificate will fail. |
| An AAAA record, but no global IPv6 address here | Warns: Let's Encrypt prefers IPv6, so validation would likely fail. |

No third-party service is asked for the server's public address.

## After installing (all-in-one)

The installer waits, at most 90 seconds each, for:

1. `http://127.0.0.1:8443/healthz` to answer (a failure ends the installer
   with an error: check `journalctl -u zefir-control`);
2. the one-time setup token, written by the Control Plane to
   `<data_dir>/setup-token` (mode `0600`) while no user exists;
3. with a domain, `https://<domain>/healthz` with a valid certificate,
   requested from this server through Caddy on `127.0.0.1:443` (so it does
   not depend on the router looping back to the public address).

Then it prints:

```text
Zefir is running.

  Dashboard:    https://cp.example.com/
  Setup token:  Jq3…

Open the dashboard and paste the setup token to create the first administrator.
The token works once and changes if zefir-control restarts before you use it
(read it again with: sudo cat /var/lib/zefir/setup-token).
```

1. **Create the first administrator** on the dashboard's setup page with that
   token, or on the command line:

   ```bash
   sudo -u zefir zefir-control --config /etc/zefir/zefir.toml user create --username admin
   ```

   The token file is removed once a user exists; a re-run then says that an
   administrator exists.

2. **If the certificate is not issued yet**, the message says so: Caddy keeps
   retrying on its own (the installer never retries, Let's Encrypt limits
   failed validations to 5 per hour per hostname). The usual causes are DNS
   not pointing to the server yet (or not propagated), and ports 80/443
   closed by a cloud firewall or security group. See what Caddy reports with
   `docker logs zefir-caddy`. Meanwhile, and always with `--no-domain`, the
   dashboard is reachable through an SSH tunnel:

   ```bash
   ssh -N -L 8443:127.0.0.1:8443 root@server   # then http://127.0.0.1:8443/
   ```

3. **Add servers** with enrollment tokens (below).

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
rm -rf /etc/zefir /var/lib/zefir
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

### Ports 80/443 are in use

Caddy, which the Control Plane and every agent need to start, publishes ports
80 and 443. When something else holds them, `zefir install` stops before
changing anything (the terminal interface refuses the summary; a dry run
reports it the same way), naming what holds each port:

```text
Caddy cannot be started, and the Control Plane does not run without it: port 80 is held by nginx on the host; port 443 is held by nginx on the host. Free ports 80 and 443 (stop or reconfigure what holds them) and run `zefir install` again, or migrate nginx's containers with `--migrate all` (or `--migrate <container>,…`; the migration screen of the terminal interface) so nginx hands ports 80/443 over to Caddy. Nothing was changed.
```

See what holds them with `ss -ltnp '( sport = :80 or sport = :443 )'` (a
`docker-proxy` there is a container: `docker ps --format '{{.Names}} {{.Ports}}'`).
Then either stop or reconfigure that server, or, when it is nginx in front of
Docker containers, [migrate](migration.md) them (`--migrate all`, or the
names): nginx hands 80/443 over to Caddy and keeps the sites it still serves
behind it on `--nginx-port`. A migration cannot free a port held by anything
other than nginx.

### "cannot reach the Caddy Admin API"

The Control Plane (or `zefir-agent`) talks to Caddy through
`/run/zefir/caddy/caddy-admin.sock`. When it cannot reach it at startup it
waits: `journalctl -u zefir-control` (or `-u zefir-agent`) shows the warning
`cannot reach the Caddy Admin API, retrying` with the attempt number, retried
after 1 s and then up to every 30 s ([networking](networking.md#managed-configuration)),
and the service starts as soon as Caddy answers. While it waits, the dashboard
and the API do not answer. Check the edge container and the socket:

```bash
docker ps -a --filter name=zefir-caddy     # exists and is "Up"?
docker logs zefir-caddy                    # why it stopped, if it did
ls -l /run/zefir/caddy/                    # caddy-admin.sock, 0750 root:zefir
ss -ltnp '( sport = :80 or sport = :443 )' # who holds the web ports
```

No `zefir-caddy` container means it was never started, usually because
ports 80/443 were held by another server when an older installer ran: free
them (above) and run `zefir install` again, which starts Caddy and keeps the
rest. A stopped one starts with `docker start zefir-caddy`.

## Known limitations

- **No published release yet.** The release workflow
  (`.github/workflows/release.yml`) has not been rehearsed: until the first
  release, the one-line install has nothing to download; build from source.
- **`install.sh` only checks `SHA256SUMS`.** That catches corruption and a
  mirror serving other files, not a compromised release; the build
  provenance attestations must be checked by hand with `gh attestation
  verify` ([release assets](#release-assets)). The Docker installation runs
  Docker's unpinned convenience script.
- **Not validated on a real host.** The installer is tested with fakes,
  staged installs and Docker integration tests, but has never run as real
  root on a VM (systemd, ports 80/443, a host nginx).
- **The TUI summary does not scroll.** A long summary is cut at the bottom
  of the terminal; use a taller terminal, or `--no-tui` (without `--yes`)
  to print the whole summary without changing anything.
- **The first administrator is created in the browser.** The installer
  prints the one-time setup token instead of creating a user; see
  [after installing](#after-installing-all-in-one).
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

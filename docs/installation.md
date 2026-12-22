# Installation

> Draft (plan 0002, unit 26). Unit 28 completes it with the migration
> executor (`docs/migration.md`) and the final quick start.

`zefir install` sets up Zefir on a Linux server with systemd and Docker, in
one of two modes:

| Mode | Runs | Use it for |
|---|---|---|
| `all-in-one` | `zefir-control serve --with-agent` (`zefir-control.service`): the API, the dashboard and the embedded agent | A single server, or the first server of a fleet |
| `agent` | `zefir-agent run` (`zefir-agent.service`), enrolled with an existing Control Plane | Every other server of a fleet ([multi-server](multi-server.md)) |

Run it as root. With a terminal it is a full-screen installer; with flags
(and `--yes`) it runs unattended. **Nothing on the host changes before the
summary is confirmed** (or `--yes` is given); `--dry-run` prints every change
instead of making it.

## Getting the binaries

`zefir install` installs services, not binaries: the binary of the chosen
mode must already be at `/usr/local/bin/zefir-control` (all-in-one) or
`/usr/local/bin/zefir-agent` (agent); the checks screen fails otherwise.

- **From a release**: `install.sh` (served by every Control Plane at
  `GET /install.sh`, see [multi-server](multi-server.md#install-script))
  downloads and verifies the binaries. When its standard input is a
  terminal it installs `zefir`, `zefir-control` and `zefir-agent` (each
  checked against the release's `SHA256SUMS`) and hands over to
  `zefir install`, passing `--cp`, `--ca-sha256`, `--name`, `--tags` and
  `--force` along (with `--cp`, as `--mode agent`) and the token through
  `ZEFIR_ENROLL_TOKEN`. Piped (`curl … | sh`) it runs its own
  non-interactive agent installation; `ZEFIR_INTERACTIVE=0` forces that,
  `ZEFIR_INTERACTIVE=1` forces the hand-over.

  ```bash
  curl -fsSLO https://cp.example.com/install.sh && sudo sh install.sh
  ```
- **From source**: `cargo build --release -p zefir-cli -p zefir-control -p zefir-agent`,
  then copy `zefir-control` and `zefir-agent` to `/usr/local/bin`.

## The interactive installer

```bash
sudo zefir install
```

| Screen | What it does |
|---|---|
| Welcome | Choose all-in-one or agent. |
| System checks | Architecture (`x86_64`, `aarch64`), root, systemd, Docker reachable, ports 80 and 443 (and 8443, 8444 all-in-one) free or held by nginx, free disk in the data directory (fails below 1 GiB, warns below 5 GiB), the binary of the mode, and where nginx runs. A failed check blocks the installation; `r` checks again. |
| Configuration | All-in-one: domain (the Control Plane's public name, dialed by agents), ACME email, data directory. Agent: Control Plane URL, enrollment token (masked), CA fingerprint, node name, ACME email, data directory. Invalid values are reported on their field. |
| Migration | Shown when Docker runs containers Zefir does not manage: each candidate with its image, service name, domains, port, volumes, secret-looking variables, classification (`ready`, `needs_review`, `unsupported`) and every finding with the exact nginx directive. Answer **Migrate all**, **Choose services** (space ticks a candidate; unsupported ones cannot be ticked) or **Skip**. |
| Summary | Every change, in order, with the exact command or file; what is kept (existing configuration, key, identity, Caddy container); the migration and, for a partial one, what to review in the sites nginx keeps. Enter applies it. |
| Installation | Each step as it runs, its output, then the migration. |

On exit it prints the equivalent non-interactive command, so the same
installation can be repeated (the token is never printed: the command reads
it from `ZEFIR_ENROLL_TOKEN`).

Keys: arrows and Tab move, Enter continues, Esc goes back, `q` or Ctrl+C
quits (except while the installation runs).

## Without a terminal

Every screen has a flag; without a terminal (or with `--yes` or `--no-tui`)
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
| `--domain HOST` | All-in-one: the Control Plane's public name; enables the `[grpc]` listener for agents with this server name. |
| `--acme-email EMAIL` | Let's Encrypt account email (`caddy.acme_email`). |
| `--data-dir DIR` | Data directory (default `/var/lib/zefir`); another one gets a systemd drop-in that makes it writable. |
| `--cp URL`, `--ca-sha256 HEX`, `--name NAME`, `--tags A,B`, `--force` | Agent enrollment, as for `zefir-agent enroll`. |
| `--token TOKEN` | The enrollment token; prefer `ZEFIR_ENROLL_TOKEN` (arguments are visible to other local users). `ZEFIR_TOKEN`, the API token of the other commands, is never used. |
| `--migrate all\|none\|NAMES` | Containers to migrate, by container name or `project/service` (default `none`). |
| `--nginx-port PORT` | Port nginx keeps serving the sites that are not migrated on, behind Caddy (default 8080; decision 6 of plan 0002): on the `zefir-edge` network's gateway for a host nginx, inside the container for an nginx container. |
| `--yes`, `-y` | Apply without asking. |
| `--dry-run` | Print every change instead of making it. |
| `--no-tui` | Never start the full-screen interface. |

Without `--yes` it exits with status 1 after the summary, having changed
nothing.

## What it changes

Like `install.sh`, every step is idempotent: re-running upgrades the unit,
keeps existing configuration files, the master key and an enrolled identity.

1. The `zefir` system user (no login shell, home in the data directory).
2. `/etc/zefir` (`0755`) and the data directory (`0750`, owned by `zefir`).
3. The systemd unit, replaced only when it differs:
   `deploy/systemd/zefir-control.service` or `zefir-agent.service` (both run
   as `zefir` with the `docker` group, sandboxed; see
   [security](security.md)).
4. `/run/zefir` (`0750`, `zefir`) and `/run/zefir/caddy`, the `zefir-edge`
   network (labeled `dev.zefir.managed=true`) and, when ports 80 and 443 are
   free, the Caddy edge container `zefir-caddy` (`caddy:2`, restarted unless
   stopped, labeled `dev.zefir.infra=caddy`, Admin API on
   `/run/zefir/caddy/caddy-admin.sock` with mode `0666` and no TCP listener,
   as in [networking](networking.md#admin-api-exposure)). An existing
   `zefir-caddy` is kept. When nginx holds 80/443, Caddy is not started:
   the migration hands the ports over.
5. All-in-one: `zefir-control keygen --out /etc/zefir/master.key` (back it
   up) and, when absent, `/etc/zefir/zefir.toml` (`0640`, `root:zefir`):

   ```toml
   listen = "127.0.0.1:8443"
   data_dir = "/var/lib/zefir"
   master_key_file = "/etc/zefir/master.key"

   [caddy]
   admin_socket = "/run/zefir/caddy/caddy-admin.sock"
   acme_email = "ops@example.com"

   [grpc]                       # with --domain
   listen = "0.0.0.0:8444"
   server_names = ["cp.example.com"]
   ```

   Agent: `zefir-agent enroll` (token through the environment) unless the
   node is enrolled, then `/etc/zefir/agent.toml` when absent (`data_dir`,
   the enrolled `node_name`, `control_plane.url`, `caddy.acme_email`).
6. `systemctl daemon-reload`, `enable` and `restart` of the service.

After an all-in-one installation, create the first administrator
(`sudo -u zefir zefir-control --config /etc/zefir/zefir.toml user create
--username admin`) and open the dashboard through an SSH tunnel to
`127.0.0.1:8443` (the installer does not publish the dashboard on the
domain yet).

## Migration from Docker + nginx

When it finds containers Zefir does not manage, the installer plans their
migration (read-only): it reads nginx's configuration with `nginx -T` on the
host, or `docker exec <container> nginx -T` when nginx runs in a container
whose image is `nginx`, `nginx-unprivileged` or `openresty` (any registry,
namespace, tag or digest), and matches each site to the container its
`proxy_pass` reaches. The planning rules are described in
[plan 0002](plans/0002-multi-server.md#migration-from-docker--nginx).

The confirmed choice is handed to the migration executor after the
installation steps: it backs everything up, hands ports 80/443 from nginx to
Caddy, migrates each selected service and restores any that fails; see
[migration](migration.md). Its checks run before the summary can be
confirmed (a refused check names why, and nothing changes); the summary
states the downtime of `stop-first` services and the port hand-over.
`zefir migrate rollback` undoes a migration, `zefir migrate finalize`
removes the old containers. On an agent node, `--url` (or `ZEFIR_URL`) and
`ZEFIR_TOKEN` (an admin API token) are required to migrate.

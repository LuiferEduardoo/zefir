# Configuration

`zefir-control` reads a TOML file (`--config FILE`, `ZEFIR_CONFIG`, or
`/etc/zefir/zefir.toml` when it exists), then applies `ZEFIR_*` environment
variables, which win.

```toml
listen = "127.0.0.1:8443"
data_dir = "/var/lib/zefir"
master_key_file = "/etc/zefir/master.key"
naming_prefix = "zefir"

[caddy]
admin_socket = "/run/zefir/caddy/caddy-admin.sock"
acme_email = "ops@example.com"

[deploy]
pull_policy = "always"
readiness_timeout_secs = 120
probe_interval_ms = 1000
drain_delay_secs = 2
retained_releases = 5

node_name = "local"

[monitoring]
disk_mounts = ["/", "/var/lib/docker"]
auto_restart = false

[alerts]
cooldown_secs = 300

[heartbeat]
url = "https://hc-ping.com/your-check-uuid"
interval_secs = 30

[auth]
session_idle_secs = 28800
session_ttl_secs = 604800
cookie_secure = true
public_url = "https://zefir.example.com"

[tls]
cert_file = "/etc/zefir/tls/cert.pem"
key_file = "/etc/zefir/tls/key.pem"

[proxy]                 # proxy-only listener for Caddy (optional)
socket = "/run/zefir/caddy/control/http.sock"

[dashboard]             # publish on auth.public_url's host (optional)
publish = true

[grpc]                  # remote agents (optional)
listen = "0.0.0.0:8444"
server_names = ["cp.example.com"]

[shedding]
enabled = true
cooldown_secs = 120
stagger_secs = 30

[shedding.expendable]   # tier 3
memory_percent = 85
cpu_percent = 95
sustain_secs = 60

[shedding.normal]       # tier 2
memory_percent = 95
cpu_percent = 100
sustain_secs = 30

[shedding.recovery]
memory_percent = 65
cpu_percent = 80
sustain_secs = 300
```

| Option | Environment | Default | Description |
|---|---|---|---|
| `listen` | `ZEFIR_LISTEN` | `127.0.0.1:8443` | API and dashboard address. A non-loopback address requires [TLS](#tls) (or `tls.allow_plain_http`). |
| `data_dir` | `ZEFIR_DATA_DIR` | `/var/lib/zefir` | Holds `cp.db` and `agent.db`. |
| `master_key_file` | `ZEFIR_MASTER_KEY_FILE` | `/etc/zefir/master.key` | Base64 32-byte key, mode `0600` (refused otherwise). |
| — | `ZEFIR_MASTER_KEY` | — | The key itself (base64); takes precedence over the file. |
| `naming_prefix` | `ZEFIR_NAMING_PREFIX` | `zefir` | Prefix of Docker resources and Caddy route ids. |
| `caddy.admin_socket` | `ZEFIR_CADDY_ADMIN_SOCKET` | `/run/zefir/caddy/caddy-admin.sock` | Caddy Admin API Unix socket (recommended). Its directory is never bind-mounted into a service (see [security](security.md#volumes-and-bind-mounts)). |
| `caddy.admin_url` | `ZEFIR_CADDY_ADMIN_URL` | — | TCP Admin API; **loopback `http://` only**, exclusive with the socket. |
| `caddy.acme_email` | `ZEFIR_ACME_EMAIL` | — | Let's Encrypt account email. |
| `caddy.acme_ca` | `ZEFIR_ACME_CA` | Let's Encrypt | ACME directory URL. |
| `caddy.internal_tls` | — | `false` | Use Caddy's internal CA (private networks, tests). |
| `deploy.pull_policy` | `ZEFIR_PULL_POLICY` | `always` | `always`, `if-missing` or `never`. Images built on the server (`zefir-build/…`) are never pulled. |
| `deploy.readiness_timeout_secs` | `ZEFIR_READINESS_TIMEOUT_SECS` | `120` | Time a candidate has to pass its readiness probes. |
| `deploy.probe_interval_ms` | — | `1000` | Time between readiness probes. |
| `deploy.drain_delay_secs` | — | `2` | Delay between cutover and stopping the old container. |
| `deploy.retained_releases` | `ZEFIR_RETAINED_RELEASES` | `5` | Deployed releases kept per service (rollback targets; images never pruned). |
| `node_name` | `ZEFIR_NODE_NAME` | `local` | This node's name in metrics, heartbeats and alerts (a slug). With `--with-agent` it names the local node's `nodes` row (renamed at startup when it changes); it must not be the name of an enrolled remote node. |

### Monitoring

See [monitoring](monitoring.md) for how these are used.

| Option | Environment | Default | Description |
|---|---|---|---|
| `monitoring.proc_root` | `ZEFIR_PROC_ROOT` | `/proc` | Where the host's `/proc` is mounted (`/host/proc` in a container). |
| `monitoring.disk_mounts` | `ZEFIR_DISK_MOUNTS` (comma-separated) | `["/"]` | Mount points measured and alerted on. |
| `monitoring.sample_interval_secs` | — | `5` | Time between metric samples. |
| `monitoring.ring_buffer_secs` | — | `3600` | Raw samples kept in memory. |
| `monitoring.rollup_retention_days` | — | `7` | 1-minute rollups kept in `agent.db`. |
| `monitoring.cleanup_interval_secs` | — | `3600` | Time between rollup cleanups. |
| `monitoring.disk_threshold_percent` | — | `85` | Disk usage that raises an alert. |
| `monitoring.disk_clear_percent` | — | `80` | Usage at which it resolves (must be lower). |
| `monitoring.auto_restart` | `ZEFIR_AUTO_RESTART` | `false` | Restart services that become unhealthy. |
| `monitoring.restart_backoff_secs` | — | `30` | First wait between automatic restarts (doubles). |
| `monitoring.restart_backoff_max_secs` | — | `600` | Longest wait between automatic restarts. |
| `monitoring.crash_loop_restarts` | — | `5` | Crashes within the window that make a crash loop. |
| `monitoring.crash_loop_window_secs` | — | `600` | Crash-loop window. |
| `monitoring.heartbeat_interval_secs` | — | `5` | Agent → Control Plane heartbeat interval. |
| `monitoring.heartbeat_missed` | — | `3` | Missed heartbeats before `heartbeat_lost`. |
| `alerts.cooldown_secs` | — | `300` | Minimum time between two notified firings of the same alert. |
| `alerts.rate_limit` | — | `10` | Notifications per alert fingerprint per window. |
| `alerts.rate_window_secs` | — | `3600` | Rate-limit window. |
| `alerts.timeout_secs` | — | `10` | Timeout of one notification request. |
| `alerts.telegram_api` | — | `https://api.telegram.org` | Telegram Bot API base (self-hosted Bot API servers). |
| `heartbeat.url` | `ZEFIR_HEARTBEAT_URL` | — | External dead man's switch; disabled when unset. Treated as a secret (never logged); `https://` only (or loopback `http://`). |
| `heartbeat.method` | `ZEFIR_HEARTBEAT_METHOD` | `get` | `get`, or `post` with the body `zefir <node_name>`. |
| `heartbeat.interval_secs` | `ZEFIR_HEARTBEAT_INTERVAL_SECS` | `30` | Time between pings (at least 5). |
| `heartbeat.jitter_secs` | — | `5` | Random shift of each ping (at most half the interval). |
| `heartbeat.timeout_secs` | — | `10` | Timeout of one ping. |

### Priority Shedding

The node's default [shedding](shedding.md) policy. `PUT /api/v1/shedding/policy`
overrides it (persisted in `agent.db`, kept across restarts) until
`DELETE /api/v1/shedding/policy` reverts to this configuration. Each of the
`expendable`, `normal` and `recovery` tables needs all three of its keys.

| Option | Environment | Default | Description |
|---|---|---|---|
| `shedding.enabled` | `ZEFIR_SHEDDING_ENABLED` | `true` | Act on pressure (pressure is measured either way). |
| `shedding.expendable.memory_percent` | `ZEFIR_SHEDDING_EXPENDABLE_MEMORY_PERCENT` | `85` | Memory usage that, sustained, stops tier 3 (expendable) services. |
| `shedding.expendable.cpu_percent` | — | `95` | CPU usage that, sustained, stops tier 3 services (`100` disables). |
| `shedding.expendable.sustain_secs` | — | `60` | How long the tier 3 trigger must hold. |
| `shedding.normal.memory_percent` | `ZEFIR_SHEDDING_NORMAL_MEMORY_PERCENT` | `95` | Memory usage that, sustained while tier 3 is shed, stops tier 2 (normal) services. |
| `shedding.normal.cpu_percent` | — | `100` | CPU level for tier 2 (`100`: CPU never stops tier 2). |
| `shedding.normal.sustain_secs` | — | `30` | How long the tier 2 trigger must hold. |
| `shedding.recovery.memory_percent` | `ZEFIR_SHEDDING_RECOVERY_MEMORY_PERCENT` | `65` | Memory usage below which the node is calm (must be below both triggers). |
| `shedding.recovery.cpu_percent` | — | `80` | CPU usage below which the node is calm (must be below both triggers). |
| `shedding.recovery.sustain_secs` | — | `300` | How long the calm must hold before (and between) restores. |
| `shedding.cooldown_secs` | `ZEFIR_SHEDDING_COOLDOWN_SECS` | `120` | Minimum time between two state changes (no flapping). |
| `shedding.stagger_secs` | — | `30` | Minimum time between two restores. |

Validation: levels are percentages in `(0, 100]` with `recovery < expendable <=
normal` for memory and for CPU; durations are between 1 s and 24 h.

### Dashboard sessions

How [dashboard sessions](security.md#users-and-sessions) behave. Users themselves
are not configuration: see [first run](api.md#auth-endpoints).

| Option | Environment | Default | Description |
|---|---|---|---|
| `auth.session_idle_secs` | `ZEFIR_AUTH_SESSION_IDLE_SECS` | `28800` (8 h) | A session expires after this long without a request. |
| `auth.session_ttl_secs` | `ZEFIR_AUTH_SESSION_TTL_SECS` | `604800` (7 days) | A session expires this long after login, whatever its activity. |
| `auth.cookie_secure` | `ZEFIR_AUTH_COOKIE_SECURE` | `true` | Send the cookie only over HTTPS (`Secure`, named `__Host-zefir_session`). Browsers accept it on `http://localhost` too; set `false` (cookie `zefir_session`) only for plain HTTP over a trusted network. |
| `auth.public_url` | `ZEFIR_AUTH_PUBLIC_URL` | — | The dashboard's URL (`https://host[:port]`, no path). Cookie-authenticated requests sending an `Origin` must come from it; without it, the `Origin` must match the `Host` header. An `https://` URL is also where the enrollment install command downloads [`install.sh`](multi-server.md#install-script). |

### TLS

HTTPS on `listen`; see [transport security](security.md#transport).

| Option | Environment | Default | Description |
|---|---|---|---|
| `tls.cert_file` | `ZEFIR_TLS_CERT_FILE` | — | PEM certificate chain, leaf first. With `key_file`, the listener serves HTTPS only. Read at start (restart after renewal). |
| `tls.key_file` | `ZEFIR_TLS_KEY_FILE` | — | PEM private key of the certificate (PKCS#8, PKCS#1 or SEC1), mode `0600`. Set both files or neither; an empty variable unsets the file. |
| `tls.allow_plain_http` | `ZEFIR_TLS_ALLOW_PLAIN_HTTP` | `false` | Allow plain HTTP on a non-loopback `listen` (refused otherwise), for a TLS-terminating proxy on a trusted network. |

With TLS, keep `auth.cookie_secure = true` and set `auth.public_url` to the
`https://` URL of the dashboard.

### Proxy listener

A second listener for the API and the dashboard, reachable only by Caddy, which
publishes them on a domain with automatic HTTPS (see
[transport security](security.md#transport)).

| Option | Environment | Default | Description |
|---|---|---|---|
| `proxy.socket` | `ZEFIR_PROXY_SOCKET` | — | Absolute path of a Unix socket, created mode `0600` at start (a stale socket file is replaced; any other file there is an error). Use `/run/zefir/caddy/control/http.sock` (what `zefir install --domain` writes): the systemd unit creates `/run/zefir/caddy/control` for it, and the Caddy container sees it as `/run/zefir/control/http.sock`. An empty variable disables it. |

On this listener only, the client address (login throttling, sessions, audit
log) is the last `X-Forwarded-For` entry, which Caddy sets from the TCP peer;
on `listen` the header is never trusted. Same routes as `listen`.

### Dashboard

Publishing the dashboard and the API on a domain through this node's Caddy (see
[dashboard](dashboard.md#access-on-a-domain)). `zefir install --domain <domain>`
writes `auth.public_url = "https://<domain>"`, `proxy.socket` and
`dashboard.publish = true` ([installation](installation.md#what-it-changes)).

| Option | Environment | Default | Description |
|---|---|---|---|
| `dashboard.publish` | `ZEFIR_DASHBOARD_PUBLISH` | `false` | Keep the Caddy route `zefir-dashboard` for the host of `auth.public_url`. Needs `auth.public_url = "https://<domain>"` (no path, no port other than 443, not an IP address) and `proxy.socket`; refused at startup otherwise, and while a service uses that host as a domain. |
| `dashboard.upstream` | `ZEFIR_DASHBOARD_UPSTREAM` | `unix//run/zefir/control/http.sock` | Where Caddy dials the Control Plane: `proxy.socket` as seen inside the Caddy container (which mounts `/run/zefir/caddy` at `/run/zefir`). |

### gRPC

The listener [remote agents](multi-server.md) connect to, over mutual TLS
(rustls, TLS 1.3 only, HTTP/2 keepalive pings every 30 s). Without a `[grpc]`
section (and no `ZEFIR_GRPC_*` variable) there is no such listener, node
enrollment is disabled (`503`) and the Control Plane behaves as an all-in-one
install. Any `ZEFIR_GRPC_*` variable enables it. There is no plaintext mode.

The server certificate comes from the internal CA (generated in `cp.db` on
first use, key sealed with the master key) for `server_names`: issued at every
start, valid 30 days and renewed in memory at two thirds of its lifetime, with
no restart. Set `cert_file` and `key_file` (both) to present your own
certificate instead; operator files are read at start (restart after renewing
them). Node certificates issued by the internal CA are always accepted.

| Option | Environment | Default | Description |
|---|---|---|---|
| `grpc.listen` | `ZEFIR_GRPC_LISTEN` | `0.0.0.0:8444` | Address of the gRPC listener. Expose it to the nodes only. |
| `grpc.server_names` | `ZEFIR_GRPC_SERVER_NAMES` (comma-separated) | — | DNS names or IP addresses agents dial: the subject alternative names of the self-issued server certificate. The first one forms the `grpc_url` of the enrollment install command (`https://<name>:<listen port>`). Required without `cert_file`. |
| `grpc.cert_file` | `ZEFIR_GRPC_CERT_FILE` | — | PEM certificate chain of the Control Plane, leaf first, instead of the self-issued one; its subject alternative name must match the host in the agents' `control_plane.url`. Requires `key_file`. |
| `grpc.key_file` | `ZEFIR_GRPC_KEY_FILE` | — | PEM private key of that certificate, mode `0600` (refused if group or others have any permission). |
| `grpc.client_ca_file` | `ZEFIR_GRPC_CLIENT_CA_FILE` | — (the internal CA only) | PEM certificate of an extra CA whose client certificates complete the handshake (manual PKI). A node is then identified by its certificate's SHA-256 fingerprint ([`node add`](#commands)). |

### Updates

The [self-update](updates.md). The mode (`automatic`, `notify`, `off`) and the
maintenance window are not configuration: they are set in the dashboard
(Settings → Updates) or with `zefir update settings`, and stored in `cp.db`.
This section controls the outbound check and the files shared with the
privileged updater.

| Option | Environment | Default | Description |
|---|---|---|---|
| `updates.check` | `ZEFIR_UPDATES_CHECK` | `true` | Ask the GitHub Releases API for new releases. `false` makes no outbound call at all (air-gapped hosts); applying a release is then impossible from Zefir. |
| `updates.check_interval_mins` | — | `360` | Minutes between two automatic checks (at least 15; unauthenticated GitHub API calls are limited to 60 per hour and address). |
| `updates.api_url` | — | `https://api.github.com/repos/LuiferEduardoo/zefir` | The repository releases are read from (`https://` only). |
| `updates.request_file` | — | `/var/lib/zefir/update/request` | Where the update request is written; must match `zefir-updater.path`. |
| `updates.status_file` | — | `/var/lib/zefir-updater/status.json` | The updater's status, read back. |
| `updates.trigger_unit` | — | `/etc/systemd/system/zefir-updater.path` | The updater is considered installed when this file exists. |

### GitHub sources and builds

[GitHub sources](github.md): Apps are connected from the dashboard (Settings →
Git sources) and stored sealed in `cp.db`; these sections only say where
GitHub is and how builds run. Builds need the embedded agent
(`serve --with-agent`) and `auth.public_url` (GitHub calls it back).

```toml
[github]
web_url = "https://github.com"
api_url = "https://api.github.com"

[builds]
enabled = true
builder = "buildkit"
timeout_mins = 30
max_source_mib = 512
log_max_kib = 1024
cache_max_gib = 5
# keep_images = 5            # default: deploy.retained_releases
# memory_mib = 2048          # builder = "classic" only
# cpus = 1.5                 # builder = "classic" only
# work_dir = "/var/lib/zefir/builds"
```

| Option | Environment | Default | Description |
|---|---|---|---|
| `github.web_url` | — | `https://github.com` | GitHub's web site (manifest and installation pages; `https://` only). GitHub Enterprise Server URLs are accepted but untested. |
| `github.api_url` | — | `https://api.github.com` | GitHub's REST API (`https://` only). |
| `builds.enabled` | `ZEFIR_BUILDS_ENABLED` | `true` | GitHub sources and builds; `false` answers `503` on their endpoints. |
| `builds.builder` | — | `buildkit` | `buildkit` (modern Dockerfiles, build secrets; Docker does not apply CPU and memory limits to BuildKit builds) or `classic` (the legacy builder: applies `memory_mib` and `cpus`, no BuildKit features, no build secrets). |
| `builds.timeout_mins` | — | `30` | The longest a build may run (1-1440); it is then cancelled and fails. |
| `builds.max_source_mib` | — | `512` | The largest source archive and build context. |
| `builds.log_max_kib` | — | `1024` | The tail of each build log kept in `cp.db`. |
| `builds.cache_max_gib` | — | `5` | Docker's build cache is pruned down to this size after each build. |
| `builds.keep_images` | — | `deploy.retained_releases` | Built images kept per service; older ones are removed unless a retained release or a container uses them. |
| `builds.memory_mib` | — | `0` (none) | Memory limit of a build; `builder = "classic"` only (refused with BuildKit, which would ignore it). |
| `builds.cpus` | — | `0` (none) | CPUs of a build (`1.5`); `builder = "classic"` only. |
| `builds.work_dir` | — | `<data_dir>/builds` | Where each build's private (`0700`) scratch directory is created and removed. |

Notification channels (Telegram, Discord, Slack) are not configuration: they are
created through the [API](api.md#alert-channels) and stored sealed in `cp.db`.

Logging: `ZEFIR_LOG` takes a `tracing` filter (default `info`, for example
`zefir_agent=debug,info`), and `ZEFIR_LOG_FORMAT=json` switches to JSON lines. Logs
go to stderr.

## Commands

```bash
zefir-control keygen --out /etc/zefir/master.key     # once; back it up
zefir-control token create --name ci --scope deploy  # prints the token once
zefir-control user create --username admin [--role read|deploy|admin]  # prompts for the password
zefir-control node token create [--name edge-1] [--tag prod] [--ttl-mins 15]  # enroll a node
zefir-control node revoke --name edge-1               # refuse a node from now on
zefir-control node add --name edge-1 --cert edge-1.pem [--tag prod]  # a remote node (manual PKI)
zefir-control serve --with-agent                      # all-in-one mode
```

`node token create` needs `[grpc]`: it creates the internal CA if needed and
prints a one-time enrollment token with its expiry, the CA's SHA-256
fingerprint, the gRPC URL and the install command, and audits
`enroll_token.create` (never the token). `node revoke` marks a remote node
revoked and audits `node.revoke`; a running `serve` closes its session at the
node's next heartbeat (the API closes it at once). See
[multi-server](multi-server.md#enrollment).

`node add` registers a remote node by its client certificate (manual PKI, see
[multi-server](multi-server.md)): it stores the certificate's SHA-256
fingerprint and expiry, prints the node id and audits `node.add`. Remote nodes
registered on the command line join the fleet when `serve` starts; enrolled
nodes join it at once.

`serve` without `--with-agent` and without remote nodes runs the API only;
deploys and start/stop answer `503`. With `[grpc]`, every registered remote node
that is not revoked joins the fleet at startup, and routes without a node target
the only node. With `--with-agent` the process talks to the
local Docker daemon and Caddy, and on startup recovers deployments interrupted by a
previous crash before it accepts requests, then starts the monitoring loops
(metrics, health checks, crash-loop detection, heartbeats). On `SIGTERM`/`Ctrl-C`
it stops accepting requests, ends live event streams, stops the loops (persisting
the current minute's rollups) and waits for running deployments to finish.

## Remote agent

```bash
zefir-agent enroll --cp https://cp.example.com:8444 --token zfe_… --ca-sha256 3b1f… \
  [--name edge-1] [--tags prod,eu] [--force] [--config /etc/zefir/agent.toml]
zefir-agent run [--config /etc/zefir/agent.toml]
```

`zefir-agent run` reads `--config` (`ZEFIR_CONFIG`, default
`/etc/zefir/agent.toml`; the file must exist), then applies `ZEFIR_*`
variables. `zefir-agent enroll` reads the same file when it exists (for
`data_dir` and the TLS file paths) and the defaults otherwise; the token may
come from `ZEFIR_ENROLL_TOKEN` instead of `--token` (command-line arguments are
visible to other local users). It writes the CA, the node certificate and its
key (mode `0600`) to the `control_plane.*_file` paths and the node's identity
to `agent.db`, and refuses to replace an existing identity or certificate
without `--force`. See [multi-server](multi-server.md#3-enroll-the-node) for
the setup; the [install script](multi-server.md#install-script) runs `enroll`
and writes a minimal `/etc/zefir/agent.toml` (`data_dir`, `node_name`,
`control_plane.url`) when there is none.

```toml
data_dir = "/var/lib/zefir"
node_name = "edge-1"

[control_plane]
url = "https://cp.example.com:8444"

[caddy]
acme_email = "ops@example.com"
```

| Option | Environment | Default | Description |
|---|---|---|---|
| `data_dir` | `ZEFIR_DATA_DIR` | `/var/lib/zefir` | Holds `agent.db`, the node key `node.key` (created on first start, mode `0600`; it seals the secrets cached on the node) and the default TLS files under `tls/`. |
| `control_plane.url` | `ZEFIR_CONTROL_PLANE_URL` | the enrolled URL | The Control Plane's `[grpc]` listener: `https://host[:port]`, port `8444` when omitted. Required unless the node was enrolled (`zefir-agent enroll` stores the URL in `agent.db`); when set, it wins. |
| `control_plane.ca_file` | — | `<data_dir>/tls/ca.pem` | The fleet CA, the only trust anchor for the Control Plane's certificate. |
| `control_plane.cert_file` | — | `<data_dir>/tls/node.pem` | This node's client certificate, issued by the fleet CA. An enrolled node renews it at two thirds of its lifetime and replaces the file (and `key_file`) in place. |
| `control_plane.key_file` | — | `<data_dir>/tls/node.key` | Its private key, mode `0600` (refused otherwise). |

The node-scoped options are the Control Plane's: `naming_prefix`, `node_name`,
`[caddy]`, `[deploy]`, `[monitoring]` and `[shedding]`, with the same variables
and defaults (tables above). `node_name` names the node in its own metrics and
alerts; the Control Plane identifies it only by its certificate. Unknown keys
are refused.

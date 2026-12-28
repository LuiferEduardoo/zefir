# Multi-server

One Control Plane can manage Docker and Caddy on several servers. Each remote
server runs `zefir-agent`, which keeps a single gRPC stream open to the Control
Plane over **mutual TLS** and manages its node from its own database
(`agent.db`), so it keeps working while the Control Plane is down.

Nodes join through **enrollment** (the default): the Control Plane runs an
internal certificate authority, an administrator creates a one-time token, and
the new node trades it for a certificate. Operators who run their own CA can
register nodes by certificate instead ([manual PKI](#manual-pki)). Services
run where their [placement](#placement) puts them; every node's metrics,
health and shedding have their own routes ([per-node routes](#per-node-routes)).

```text
   remote node                                  Control Plane
 ┌──────────────────────┐   mTLS, TLS 1.3   ┌──────────────────────────┐
 │ zefir-agent run      │ ────────────────▶ │ [grpc] listen  :8444     │
 │  Docker · Caddy      │  HTTP/2 keepalive │ AgentService.Connect     │
 │  agent.db, node.key  │ ◀──────────────── │ nodes (cert fingerprint) │
 └──────────────────────┘ commands, queries └──────────────────────────┘
```

## How a node is identified

- The Control Plane accepts client certificates issued by its internal CA (and,
  with manual PKI, by `[grpc] client_ca_file`); any other certificate fails the
  TLS handshake. A client certificate is optional at the TLS layer so `Enroll`
  works without one; `Connect` and `RenewCertificate` require one.
- The node's identity is the **SHA-256 fingerprint** of its client certificate
  (lowercase hex of the DER bytes), looked up in `cp.db` (`nodes`): its current
  certificate, or its previous one until that expires. A connection without a
  client certificate is refused (`UNAUTHENTICATED`), and so is a certificate
  that is not registered or expired, or whose node is revoked
  (`PERMISSION_DENIED`). What the agent says about itself (`node_name`,
  `Hello`) is never used to identify it.
- The agent trusts only the CA it pinned at enrollment (no system roots): the
  Control Plane's certificate must chain to it and name the host of
  `control_plane.url`.
- TLS 1.3 only, rustls with aws-lc-rs. The key exchange is hybrid
  post-quantum (`X25519MLKEM768`, with classical X25519 as a fallback);
  certificates are still signed with ECDSA P-256 (see
  [security](security.md#agents-grpc)). Both ends send HTTP/2 keepalive pings
  every 30 s (20 s timeout), so a half-open connection is dropped and the agent
  reconnects with backoff (1 s doubling to 60 s).

## Enrollment

### 1. Enable the gRPC listener

An all-in-one installed with a domain (the one-line install, or `zefir install
--domain zefir.example.com`) already has it, with that domain as its server
name, and `auth.public_url = "https://zefir.example.com"`: the install command
of every token then downloads `install.sh` from the dashboard's domain
(`curl -fsSL https://zefir.example.com/install.sh | … --cp
https://zefir.example.com:8444 …`). Otherwise, in `/etc/zefir/zefir.toml` (see
[configuration](configuration.md#grpc)):

```toml
[grpc]
listen = "0.0.0.0:8444"
server_names = ["cp.example.com"]   # the DNS names or IPs agents dial
```

On start, `serve` loads the internal CA from `cp.db` (generating it the first
time; its key is sealed with the master key) and issues the listener's server
certificate from it for `server_names`: 30 days, reissued at every start and
renewed in memory at two thirds of its lifetime, without a restart. The
certificate chain it presents ends with the CA certificate, whose SHA-256
fingerprint agents pin. Open port 8444 to the nodes only (a firewall rule or a
private network). The API listener (`listen`) and the gRPC listener are
separate; the Caddy Admin API and the Docker socket are never exposed by
either.

### 2. Create an enrollment token

With the [CLI](cli.md#several-nodes) (`admin` scope):

```bash
zefir nodes token create --name edge-1 --tag prod --ttl 15m
```

or with the API (see [API](api.md#nodes)):

```bash
curl -X POST https://zefir.example.com/api/v1/nodes/enroll-tokens \
  -H "Authorization: Bearer $ZEFIR_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name": "edge-1", "tags": ["prod"]}'
```

or from the dashboard's **Fleet** page (**Enroll a node**, see
[dashboard](dashboard.md)), which shows the install command once with a copy
button, or on the Control Plane host:

```bash
zefir-control node token create --name edge-1 --tag prod
token: zfe_…
expires_at: 1767225600000
ca_sha256: 3b1f…
grpc_url: https://cp.example.com:8444
install: curl -fsSL https://zefir.example.com/install.sh | ZEFIR_ENROLL_TOKEN=zfe_… sh -s -- --cp https://cp.example.com:8444 --ca-sha256 3b1f…
```

The install command runs the [install script](#install-script) served by the
Control Plane at `GET /install.sh`, from `auth.public_url` (an `https://` URL,
see [configuration](configuration.md#dashboard-sessions)). Without an
`https://` `auth.public_url` it is the bare `zefir-agent enroll --cp … --token
… --ca-sha256 …`, for a node where the agent is already installed; without
`grpc.server_names` there is no command (`null`), and the CLI and the
dashboard show one with a placeholder `--cp` address.

The token is shown **once**: only its SHA-256 is stored. It expires after 15
minutes by default (`ttl_secs` / `--ttl-mins`, 1 minute to 24 hours) and
enrolls one node. `name` and `tags` are optional: what the token sets wins,
and the agent may only choose what the token leaves unset (`--name`,
`--tags`). A name already taken by a node is refused. Unused tokens can be
withdrawn (`zefir nodes token delete ID`, `DELETE /nodes/enroll-tokens/{id}`);
expired ones are purged hourly.

### 3. Enroll the node

On the new server, as root, run the `install` command: the
[install script](#install-script) installs the agent, runs `zefir-agent
enroll` and starts the `zefir-agent` service. With the binaries in place,
`sudo zefir install --mode agent --cp … --ca-sha256 …` does the same, with
system checks and the Caddy edge container (see
[installation](installation.md)). To enroll by hand instead (the agent
already installed, with its configuration if it has one):

```bash
export ZEFIR_ENROLL_TOKEN=zfe_…   # arguments are visible to other local users
zefir-agent enroll --cp https://cp.example.com:8444 --ca-sha256 3b1f… \
  [--name edge-1] [--tags prod,eu] [--config /etc/zefir/agent.toml] [--force]
```

The agent:

1. pins the CA by its `--ca-sha256` fingerprint (64 hex digits, colons
   allowed). On this first contact it trusts nothing else (no system roots, no
   trust on first use): the server's certificate chain must contain a
   certificate with that fingerprint, and the server certificate must chain to
   it and name the host of `--cp`. Otherwise the TLS handshake is aborted and
   the token is **never sent**;
2. generates its ECDSA P-256 key pair locally (the private key never leaves
   the node) and a certificate signing request;
3. calls `AgentService.Enroll` with the token, the CSR, the optional name and
   tags and its version;
4. checks that the CA certificate in the answer has the pinned fingerprint,
   then writes `ca.pem`, `node.pem` and `node.key` (mode `0600`, directory
   `0700`) under `<data_dir>/tls` (or the paths of `[control_plane]`) and
   stores its identity (node id, Control Plane URL, CA fingerprint) in
   `agent.db`;
5. prints the node id, name, certificate fingerprint and expiry.

The configuration file is optional here: without it the defaults and the
`ZEFIR_*` variables apply (`data_dir = /var/lib/zefir`). A node that is
already enrolled (an identity in `agent.db`) or has a certificate file is
refused unless `--force` is given; `--force` replaces the identity and the TLS
files but keeps `agent.db`'s cached state, and the old node stays on the
Control Plane until you revoke it. After enrolling, `control_plane.url` may be
left out of `agent.toml`: the agent uses the URL it enrolled with.

The Control Plane:

1. refuses an unknown, expired or used token with one generic error
   (`PERMISSION_DENIED` "invalid enrollment token"), recording the exact reason
   in the audit log (`node.enroll_refused`); after 5 such failures from one
   address, attempts wait 1 s, doubling up to 15 minutes
   (`RESOURCE_EXHAUSTED`);
2. checks the requested name and tags against the token (`INVALID_ARGUMENT`)
   and the agent's major version (`FAILED_PRECONDITION`);
3. signs the CSR with the internal CA: common name = node name, SAN
   `urn:zefir:node:<id>`, client authentication only, 30 days (a malformed CSR
   is `INVALID_ARGUMENT` and does not consume the token);
4. records the node with its certificate and marks the token used in one
   transaction (a taken name is `ALREADY_EXISTS`; the token stays usable);
5. adds the node to the fleet at once, audits `node.enroll` and answers with
   the node id, its certificate and the CA certificate.

The node can `Connect` right away (`zefir-agent run`, [below](#run-the-agent));
it shows up `online` while its session is open (heartbeats every 5 s) and
`offline` once it closes or stays silent for 30 s.

### Renewal

`zefir-agent run` renews an enrolled node's certificate by itself. It checks
hourly (and at start) and, from two thirds of the certificate's lifetime on
(day 20 of 30), generates a **fresh** key pair and CSR and calls
`AgentService.RenewCertificate`, authenticated by its current certificate. The
Control Plane issues a new 30-day certificate, makes it current and keeps the
previous one valid until it expires; the renewal is audited
(`node.renew_certificate`).

The agent then replaces `node.key` and `node.pem` atomically (each written to
`<file>.new`, mode `0600`, synced, then renamed; an interrupted replacement is
completed or discarded at the next start) and reloads its TLS configuration:
the next connection presents the new certificate, without a restart, while the
open session keeps its connection. A failed renewal is retried after 1 minute,
doubling up to 1 hour, and the current certificate stays in use meanwhile, so
a node that cannot reach the Control Plane has 10 days to recover. Once the
certificate has expired the Control Plane refuses the renewal: enroll the node
again with a new token and `--force`, and revoke the old node.

Nodes registered with the [manual PKI](#manual-pki) (no identity in
`agent.db`) are not renewed automatically.

### Revocation

```bash
curl -X DELETE https://zefir.example.com/api/v1/nodes/edge-1 -H "Authorization: Bearer $ZEFIR_TOKEN"
# or, on the Control Plane host
zefir-control node revoke --name edge-1
```

The node is marked `revoked` (terminal): it leaves the fleet, its open session
is closed at once (by the API; by the command line, at the node's next
heartbeat, within 5 s) and every later connection or renewal is refused. The
name stays taken by the revoked node. The local node cannot be revoked.

## Placement

A service's `placement` ([API](api.md#services)) picks its nodes:

| Placement | Nodes |
|---|---|
| none | The default node: the local node with `serve --with-agent`, otherwise the only node. With several remote nodes and no local node, operations answer `409` "set a placement". |
| `node:edge-1` | That node. |
| `tags:prod,arm64` | Every node carrying **all** of these tags. |

Revoked nodes are never selected, and a placement that selects no node is an
error (`409`), never a silent no-op. Tags are set at enrollment or replaced
with `PUT /api/v1/nodes/{node}/tags`.

Every remote node caches the services placed on it (definition and secrets,
re-sealed with its node key) in `agent.db`, so it keeps running them while the
Control Plane is away. The Control Plane sends the complete set:

- right after each `Welcome` (every reconnect);
- when a service placed on the node is created, changed or deleted, when one of
  its secrets (or a secret of its project) is set or deleted, and when the
  node's tags change.

Registry credentials (see [deployments](deployments.md#private-registries))
are **not** part of that cache: the matching one travels inside each `Deploy`
command (`Deploy.registry_auth`, plaintext inside the mTLS stream), is used for
that deployment's pull and is never written to `agent.db`. A node working
without the Control Plane never pulls (only a deploy or rollback does, and both
come from the Control Plane), so it loses nothing by not keeping it.

A node that stops matching a placement (the placement or the node's tags
changed) gets a `Remove` for the service: its containers and route go away. A
node that is offline at that moment catches up on its next session: the
complete set it receives after `Welcome` no longer lists the service, so the
agent removes the service's containers and route itself and forgets it. The
same happens to a service deleted while the node was away. The agent only
removes services it had in its cached desired state, through their Zefir
labels, so containers Zefir does not manage are never touched; a service with
a deployment still running on the node is kept, and a removal that fails is
retried with the next complete set. A node that starts matching runs the
service after its next deploy.

### Rollouts

A deploy, rollback or deploy webhook is a **rollout**: one deployment on every
node the placement selects, all of the same release, running in parallel.

- The deploy lock is per service **and node**: a rollout is refused (`409`,
  naming the node) while a deployment of the service still runs on one of its
  reachable nodes, and its deployments are recorded together or not at all.
- A node without a session when the rollout is queued gets a deployment that
  fails at once with `node offline` (it takes no lock); the other nodes
  proceed. So does a node whose session drops before its deploy command could
  be sent (nothing ran there): its deployment fails with `node offline` and
  releases the node's lock. A node that loses its session after the command
  was sent keeps its deployment running and reports the outcome through its
  outbox when it reconnects. The rollout's status (`GET /api/v1/rollouts/{id}`) is `running`
  until every deployment finished, then `succeeded`, `partial` (some nodes
  failed) or `failed`.
- A remote node reports each deployment's progress through its outbox, so a
  deployment that finishes while the Control Plane is down is recorded when the
  node reconnects.
- [Backups](backups.md) run on the node that holds the database and go from
  there straight to their destination; only the job's progress crosses the
  Control Plane, through the outbox. An agent older than this feature does not
  announce the `backups` capability and is never sent such a command: update it
  first.
- `targets` (`{"nodes": [...], "tags": [...]}`) in a webhook, deploy or
  rollback body narrows a rollout to some of the placed nodes; it never widens
  it, so a leaked webhook secret cannot place the service elsewhere.
- Each failed deployment raises its own deploy alert, naming its node
  ([monitoring](monitoring.md#alerts)).

A service published on several nodes needs DNS round-robin or a load balancer
in front of them; ACME HTTP-01 only succeeds on the node its domain points to.

### Sharing a hostname

Each node has its own Caddy, which knows only the services of that node. If two
services [shared a hostname](networking.md#sharing-a-hostname-by-path) from
different nodes, DNS would choose the node and some paths would reach the wrong
service. So they must have the same placement (none is the same as naming the
default node); saving another one is refused with `409`. The placements are
compared, not the nodes they select today. To move them: remove the hostname from
all but one, move each service, and add it again.

### Domains with a path

An agent that can route a domain with a path (`shop.example/api`) announces the
`path-routing` capability. Those domains travel apart from the whole hostnames,
in the protocol (`ServiceDefinition.path_domains`) and in the desired state the
agent stores, so an older agent ignores them: it does not serve the path, and
never routes the whole hostname instead.

While a node of the service is connected with an older agent, saving, deploying
and rolling back a service with such a domain answer `409`: update the agent
first. For a node that is offline the change is accepted, and the Control Plane
logs it if the node comes back with an old agent.

## Per-node routes

`GET /api/v1/nodes` lists the fleet (status, agent version, tags, certificate
expiry, last seen, whether the Control Plane reaches the node now, heartbeat)
and `GET /api/v1/nodes/{node}` one node with the services placed on it. Each
node has its own:

- host metrics (`/nodes/{node}/metrics`) and health (`/nodes/{node}/health`);
- [Priority Shedding](shedding.md) (`/nodes/{node}/shedding/…`): every node
  sheds on its own, with its own policy.

The node-less routes (`/metrics/host`, `/health`, `/shedding/…`) keep working
on a single-node install: they go to the local node with `serve --with-agent`,
otherwise to the only node. With several remote nodes and no local one they
answer `400` "specify a node".

Service routes follow the placement and take `?node=<name>` to address one of
the service's nodes:

```bash
# Logs of every node, merged; each line names its node
curl -N "https://zefir.example.com/api/v1/projects/shop/services/api/logs?follow=true" \
  -H "Authorization: Bearer $ZEFIR_TOKEN"
# Restart the container on one node only
curl -X POST "https://zefir.example.com/api/v1/projects/shop/services/api/restart?node=edge-2" \
  -H "Authorization: Bearer $ZEFIR_TOKEN"
```

- `start`, `stop`, `restart`: every node, or one. A service has one
  running/stopped intent for all its nodes, so stopping one node of a running
  multi-node service is refused (`409`); restarting one, or starting one whose
  container died, is fine.
- `metrics`, `health`: one node; a service on several nodes needs `?node=`.
- `logs`: one node, or every node merged (an offline node is reported by a
  `[zefir]` line instead of failing the stream).

`GET` of a service lists `instances`: each node's view of it (`running` with
its health, `unmonitored`, `shed`, `offline` or `unknown`). See the
[API](api.md#services).

From a terminal, the [CLI](cli.md#several-nodes) does the same with `--node`
and follows a rollout on every node:

```bash
zefir nodes list                                  # the fleet
zefir nodes tags set edge-2 eu arm64              # services placed by tag follow
zefir logs -f shop/api                            # merged, each line prefixed [node]
zefir restart shop/api --node edge-2
zefir shedding status --node edge-2
zefir deploy shop/api -i ghcr.io/acme/api:1.6.0 --target tag=eu --follow
zefir nodes revoke edge-3
```

## Manual PKI

If you run your own certificate authority (the *fleet CA*), issue each node's
client certificate yourself and register it by its certificate. Set
`[grpc] client_ca_file` to that CA; certificates of the internal CA keep
working. Manually configured agents trust only their `ca_file`, so give the
listener a server certificate from your CA too (`cert_file`, `key_file`, step
2). Agents enrolled with `--ca-sha256` pin the internal CA instead and need
the self-issued certificate: a listener serves enrolled agents or manually
configured ones, depending on which server certificate it presents.

### 1. The fleet CA

Keep the CA key off the servers if you can (an offline machine); only
`ca.pem` is distributed.

```bash
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 3650 \
  -subj "/CN=zefir fleet CA" \
  -addext basicConstraints=critical,CA:TRUE \
  -addext keyUsage=critical,keyCertSign,cRLSign \
  -keyout ca.key -out ca.pem
chmod 600 ca.key
```

### 2. The Control Plane's certificate (optional)

Its subject alternative name is the host agents dial (`control_plane.url`): a
DNS name or an IP address.

```bash
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -subj "/CN=cp.example.com" -keyout server.key -out server.csr
openssl x509 -req -in server.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 365 \
  -extfile <(printf 'subjectAltName=DNS:cp.example.com\nextendedKeyUsage=serverAuth\n') \
  -out server.pem
install -d -m 700 /etc/zefir/grpc
install -m 600 server.key /etc/zefir/grpc/server.key
install -m 644 server.pem ca.pem /etc/zefir/grpc/
```

Then add to `/etc/zefir/zefir.toml` (see [configuration](configuration.md#grpc)):

```toml
[grpc]
listen = "0.0.0.0:8444"
cert_file = "/etc/zefir/grpc/server.pem"      # omit both to let the internal
key_file = "/etc/zefir/grpc/server.key"       # CA issue it (server_names)
client_ca_file = "/etc/zefir/grpc/ca.pem"
```

### 3. A node's certificate

Generate the key **on the node**, so it never leaves it, and sign its request
with the CA:

```bash
# On the node
install -d -m 700 /var/lib/zefir/tls
openssl req -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes \
  -subj "/CN=edge-1" -keyout /var/lib/zefir/tls/node.key -out edge-1.csr
chmod 600 /var/lib/zefir/tls/node.key

# Where the CA key lives
openssl x509 -req -in edge-1.csr -CA ca.pem -CAkey ca.key -CAcreateserial -days 365 \
  -extfile <(printf 'subjectAltName=DNS:edge-1\nextendedKeyUsage=clientAuth\n') \
  -out edge-1.pem

# Back on the node
install -m 644 edge-1.pem /var/lib/zefir/tls/node.pem
install -m 644 ca.pem /var/lib/zefir/tls/ca.pem
```

Private keys must not be readable by group or others: both binaries refuse a
key file with any group or other permission (`chmod 600`).

### 4. Register the node

On the Control Plane host, with `edge-1.pem` (the certificate, not the key):

```bash
zefir-control node add --name edge-1 --cert edge-1.pem --tag prod
systemctl restart zefir-control
```

`node add` records the node (`pending`) with the certificate's fingerprint and
expiry, prints its id and writes `node.add` to the audit log. Remote nodes join
the fleet when `serve` starts, so restart it after adding one from the command
line. A node name is unique, and so is a certificate.

## Updates

Nodes update themselves after their Control Plane, one at a time, through
the `UpdateAgent` command and their own `zefir-updater` units; an agent never
runs a version newer than its Control Plane. Nodes installed before 0.2 need
`install.sh` run once more. See [updates](updates.md#several-nodes).

## Install script

`deploy/install.sh` (served at `GET /install.sh`, unauthenticated: it holds no
secret) installs the agent on a Linux server with systemd. It is POSIX `sh`
and runs as root. With `--cp` or `ZEFIR_ENROLL_TOKEN` it installs an agent;
without either it installs an all-in-one Control Plane (the one-line install
of [installation](installation.md#from-a-release-installsh)):

```bash
curl -fsSL https://zefir.example.com/install.sh \
  | ZEFIR_ENROLL_TOKEN=zfe_… sh -s -- --cp https://cp.example.com:8444 --ca-sha256 3b1f… \
    [--name edge-1] [--tags prod,eu] [--force] [--version 0.1.0] [--dry-run]
```

It:

1. checks its arguments, that it runs as root and systemd; with `--cp` and a
   node that is not yet enrolled, the token (`ZEFIR_ENROLL_TOKEN`, or
   `--token`) and `--ca-sha256` must be set; identifies the distribution
   (others than the tested ones are warned) and installs Docker when it is
   missing, unless `--no-install-docker` (see
   [installation](installation.md#from-a-release-installsh));
2. detects the architecture (`x86_64` or `aarch64`; the binaries are static
   `musl` builds, so the C library of the host does not matter), downloads the
   release binary and the release's `SHA256SUMS`, and verifies the binary's
   SHA-256. A missing or mismatching checksum aborts before anything is
   changed;
3. creates the `zefir` system user (no login shell, home `/var/lib/zefir`),
   `/etc/zefir` and `/var/lib/zefir` (`0750`, owned by `zefir`);
4. installs `/usr/local/bin/zefir-agent`, `/usr/local/bin/zefir` (the
   self-updater) and `/etc/systemd/system/zefir-agent.service`
   (`deploy/systemd/zefir-agent.service`), each replaced atomically and only
   when it changed, plus the self-updater's units and directories
   ([updates](updates.md));
5. with `--cp`, runs `zefir-agent enroll` (the token passed through the
   environment, never on a command line) and hands `/var/lib/zefir` to
   `zefir`; a node that is already enrolled (`/var/lib/zefir/tls/node.pem`)
   is skipped unless `--force`;
6. writes `/etc/zefir/agent.toml` (`0640`, `root:zefir`: `data_dir`, the
   enrolled `node_name` and `control_plane.url`) only when it does not exist;
7. runs `systemctl daemon-reload`, `systemctl enable zefir-agent` and
   `systemctl enable --now zefir-updater.path`, then
   restarts the service when the binary or the unit changed or the node was
   just enrolled, and starts it otherwise.

With a terminal on standard input (`sh install.sh`, not piped), the script
instead downloads and verifies `zefir`, `zefir-control` and `zefir-agent`,
installs the three binaries and hands over to the interactive installer
`zefir install` with the same options and the token in
`ZEFIR_ENROLL_TOKEN` ([installation](installation.md)); steps 3 to 7 are
then the installer's. `ZEFIR_INTERACTIVE=0` keeps the non-interactive path,
`1` forces the hand-over.

Re-running it is safe: it upgrades the binary and the unit, keeps
`agent.toml` and the node's identity. With `--mode agent` and no `--cp` it
installs the binary and the unit and stops there (nothing is enrolled or
started). `--dry-run`
downloads and verifies the release, then prints what it would change.

| Variable | Meaning |
|---|---|
| `ZEFIR_ENROLL_TOKEN` | The enrollment token. |
| `ZEFIR_VERSION` | The release to install (`--version`); default: the Control Plane's own version. |
| `ZEFIR_RELEASE_URL` | Base URL of the releases (`https://`, or `file://` for a local copy), for a mirror. Default: `https://github.com/LuiferEduardoo/zefir/releases/download`. Plain `http://` is refused. |
| `ZEFIR_TARGET` | The release target instead of `<arch>-unknown-linux-musl` (for example a mirror's own build). |
| `ZEFIR_INTERACTIVE` | `auto` (default): hand over to `zefir install` when stdin is a terminal (never in a dry run or a staged install); `0`: never; `1`: always. |
| `ZEFIR_INSTALL_DOCKER` | `auto` or `1` (default): install Docker when it is missing; `0`: fail instead (`--no-install-docker`). |
| `ZEFIR_OS_RELEASE`, `ZEFIR_TTY` | The os-release file and the terminal device the script reads (defaults `/etc/os-release`, `/dev/tty`; for tests). |
| `DESTDIR` | Stages every file under this directory and prints the system commands (Docker installation, user, ownership, enrollment, `systemctl`) instead of running them (tests, packaging). |

A release `<version>` publishes, under `<base>/v<version>/`:

```text
zefir-agent-<version>-x86_64-unknown-linux-musl
zefir-agent-<version>-aarch64-unknown-linux-musl
zefir-<version>-<target>           # the CLI, for the interactive hand-over
zefir-control-<version>-<target>   # the Control Plane, idem
install.sh                         # this script
SHA256SUMS                         # `sha256sum` output for every file above
```

The script's whole body runs in a `main` function called on its last line,
so a download cut short while piping it into `sh` runs nothing.

The checksums come from the same place as the binaries: they detect a corrupt
or truncated download and a mirror serving other files, not a compromised
release (see [security](security.md#node-installer)).

The unit runs `zefir-agent run --config /etc/zefir/agent.toml` as `zefir`
with the `docker` group, restarts it on failure and sandboxes it:
`NoNewPrivileges`, `ProtectSystem=strict` with only `/var/lib/zefir` and
`/run/zefir` writable (`StateDirectory`/`RuntimeDirectory`, the latter kept
across restarts for the Caddy Admin API socket), no capabilities, private
`/tmp` and devices, read-only kernel tunables and control groups, and
`AF_UNIX`/`AF_INET`/`AF_INET6`/`AF_NETLINK` sockets only. Caddy is not
installed by the non-interactive script: run it as on any node
([networking](networking.md#admin-api-exposure)), or use
[`zefir install`](installation.md), which starts the `zefir-caddy` container. The agent connects to the
Admin API socket as `zefir`, so give the socket mode `0666`
(`-e 'CADDY_ADMIN=unix//run/zefir/caddy-admin.sock|0666'` with
`-v /run/zefir/caddy:/run/zefir`, and `caddy.admin_socket =
"/run/zefir/caddy/caddy-admin.sock"` in `agent.toml`): systemd keeps
`/run/zefir` at mode `0750`, owned by `zefir`, so only root and `zefir` can
reach it.

## Run the agent

`/etc/zefir/agent.toml` on the node:

```toml
data_dir = "/var/lib/zefir"            # agent.db, node.key, tls/
node_name = "edge-1"                   # alerts and metrics on this node

[control_plane]
url = "https://cp.example.com:8444"    # optional once enrolled
# ca_file = "/var/lib/zefir/tls/ca.pem"     (defaults under <data_dir>/tls)
# cert_file = "/var/lib/zefir/tls/node.pem"
# key_file = "/var/lib/zefir/tls/node.key"

[caddy]
acme_email = "ops@example.com"
```

The node-scoped keys are those of the Control Plane's `zefir.toml`:
`naming_prefix`, `node_name`, `[caddy]`, `[deploy]`, `[monitoring]` and
`[shedding]`, with the same `ZEFIR_*` variables (see
[configuration](configuration.md#remote-agent)).

```bash
zefir-agent run --config /etc/zefir/agent.toml
```

The agent needs Docker and Caddy on the node (like `serve --with-agent`). On
start it:

1. completes an interrupted certificate replacement, loads its TLS files (and
   logs its certificate's fingerprint);
2. opens `agent.db` and creates the node key `node.key` (mode `0600`) on first
   start: it seals the secrets cached for this node. An enrolled node checks
   that `ca.pem` is the CA it pinned at enrollment and, without
   `control_plane.url`, dials the URL it enrolled with;
3. starts the monitor and the shedder on the cached desired state;
4. recovers deployments a previous run left unfinished;
5. connects to the Control Plane, flushes its outbox and serves commands,
   reconnecting with backoff whenever the stream drops;
6. for an enrolled node, starts the [renewal](#renewal) loop.

When the Control Plane is unreachable the node keeps serving its routes,
probing, restarting crashed containers and shedding; events and deployment
results wait in the outbox and are sent after the next `Welcome`.

The node shows up `online` in `cp.db` while its session is open (heartbeats
every 5 s), `offline` once it closes or stays silent for 30 s.

## Renewing manual certificates

Issue a new certificate (same steps), then record it as the node's current one
and keep the old one valid until it expires:

```sql
UPDATE nodes SET prev_cert_fingerprint = cert_fingerprint,
                 prev_cert_not_after = cert_not_after,
                 cert_fingerprint = '<new sha256>', cert_not_after = <ms>
 WHERE name = 'edge-1';
```

(`openssl x509 -in node.pem -outform der | sha256sum` gives the fingerprint.)
Replace `node.pem`/`node.key` on the node and restart the agent. Revoke manual
nodes like enrolled ones ([revocation](#revocation)).

Back up `cp.db` and the master key as usual: together they restore the
internal CA. A manual fleet CA key is yours to keep.

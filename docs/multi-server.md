# Multi-server

One Control Plane can manage Docker and Caddy on several servers. Each remote
server runs `zefir-agent`, which keeps a single gRPC stream open to the Control
Plane over **mutual TLS** and manages its node from its own database
(`agent.db`), so it keeps working while the Control Plane is down.

Nodes join through **enrollment** (the default): the Control Plane runs an
internal certificate authority, an administrator creates a one-time token, and
the new node trades it for a certificate. Operators who run their own CA can
register nodes by certificate instead ([manual PKI](#manual-pki)). Routes
without a node target the default node (the local node, otherwise the only
node); placement across nodes is not available yet.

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
- TLS 1.3 only, rustls with aws-lc-rs. Both ends send HTTP/2 keepalive pings
  every 30 s (20 s timeout), so a half-open connection is dropped and the agent
  reconnects with backoff (1 s doubling to 60 s).

## Enrollment

### 1. Enable the gRPC listener

In `/etc/zefir/zefir.toml` (see [configuration](configuration.md#grpc)):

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

From the dashboard's API (`admin` scope, see [API](api.md#nodes)):

```bash
curl -X POST https://zefir.example.com/api/v1/nodes/enroll-tokens \
  -H "Authorization: Bearer $ZEFIR_TOKEN" -H 'Content-Type: application/json' \
  -d '{"name": "edge-1", "tags": ["prod"]}'
```

or on the Control Plane host:

```bash
zefir-control node token create --name edge-1 --tag prod
token: zfe_…
expires_at: 1767225600000
ca_sha256: 3b1f…
grpc_url: https://cp.example.com:8444
install: zefir-agent enroll --cp https://cp.example.com:8444 --token zfe_… --ca-sha256 3b1f…
```

The token is shown **once**: only its SHA-256 is stored. It expires after 15
minutes by default (`ttl_secs` / `--ttl-mins`, 1 minute to 24 hours) and
enrolls one node. `name` and `tags` are optional: what the token sets wins,
and the agent may only choose what the token leaves unset (`--name`,
`--tags`). A name already taken by a node is refused. Unused tokens can be
withdrawn (`DELETE /nodes/enroll-tokens/{id}`); expired ones are purged
hourly.

### 3. Enroll the node

On the new server, run the `install` command. The agent generates its ECDSA
P-256 key pair locally (the private key never leaves the node), pins the CA by
the `--ca-sha256` fingerprint (no trust on first use) and calls
`AgentService.Enroll` with the token and a certificate signing request. The
Control Plane:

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

The node can `Connect` right away; it shows up `online` while its session is
open (heartbeats every 5 s) and `offline` once it closes or stays silent for
30 s.

> The agent side of this step (`zefir-agent enroll`, its key generation and
> automatic renewal) ships with the next unit of M6b. Until then, enroll with
> the [manual PKI](#manual-pki) or call `Enroll` from your own tooling.

### Renewal

A node renews its certificate with `AgentService.RenewCertificate`,
authenticated by its current certificate, sending a fresh CSR: the Control
Plane issues a new 30-day certificate, makes it current and keeps the previous
one valid until it expires, so the node can switch without losing its session.
Renewals are audited (`node.renew_certificate`). The agent renews at two thirds
of the lifetime (next unit).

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

## Run the agent

`/etc/zefir/agent.toml` on the node:

```toml
data_dir = "/var/lib/zefir"            # agent.db, node.key, tls/
node_name = "edge-1"                   # alerts and metrics on this node

[control_plane]
url = "https://cp.example.com:8444"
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

1. loads its TLS files (and logs its certificate's fingerprint);
2. opens `agent.db` and creates the node key `node.key` (mode `0600`) on first
   start: it seals the secrets cached for this node;
3. starts the monitor and the shedder on the cached desired state;
4. recovers deployments a previous run left unfinished;
5. connects to the Control Plane, flushes its outbox and serves commands,
   reconnecting with backoff whenever the stream drops.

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

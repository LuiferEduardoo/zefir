# Multi-server

One Control Plane can manage Docker and Caddy on several servers. Each remote
server runs `zefir-agent`, which keeps a single gRPC stream open to the Control
Plane over **mutual TLS** and manages its node from its own database
(`agent.db`), so it keeps working while the Control Plane is down.

This page covers the current setup: **manual PKI**. You run a small certificate
authority (the *fleet CA*), issue the Control Plane's server certificate and one
client certificate per node, and register each node by its certificate.
Enrollment tokens, an internal CA and automatic renewal come later (M6b); until
then routes without a node target the default node (the local node, otherwise
the only node), and placement across nodes is not available yet.

```text
   remote node                                  Control Plane
 ┌──────────────────────┐   mTLS, TLS 1.3   ┌──────────────────────────┐
 │ zefir-agent run      │ ────────────────▶ │ [grpc] listen  :8444     │
 │  Docker · Caddy      │  HTTP/2 keepalive │ AgentService.Connect     │
 │  agent.db, node.key  │ ◀──────────────── │ nodes (cert fingerprint) │
 └──────────────────────┘ commands, queries └──────────────────────────┘
```

## How a node is identified

- The Control Plane accepts only client certificates issued by the fleet CA
  (`[grpc] client_ca_file`); any other certificate fails the TLS handshake.
- The node's identity is the **SHA-256 fingerprint** of its client certificate
  (lowercase hex of the DER bytes), looked up in `cp.db` (`nodes`). A connection
  without a client certificate is refused (`UNAUTHENTICATED`), and so is a
  certificate that is not registered or whose node is revoked
  (`PERMISSION_DENIED`). What the agent says about itself (`node_name`, `Hello`)
  is never used to identify it.
- The agent trusts only the fleet CA (no system roots): the Control Plane's
  certificate must chain to it and name the host of `control_plane.url`.
- TLS 1.3 only, rustls with aws-lc-rs. Both ends send HTTP/2 keepalive pings
  every 30 s (20 s timeout), so a half-open connection is dropped and the agent
  reconnects with backoff (1 s doubling to 60 s).

## 1. The fleet CA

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

## 2. The Control Plane's certificate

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
cert_file = "/etc/zefir/grpc/server.pem"
key_file = "/etc/zefir/grpc/server.key"
client_ca_file = "/etc/zefir/grpc/ca.pem"
```

Open port 8444 to the nodes only (a firewall rule or a private network). The
API listener (`listen`) and the gRPC listener are separate; the Caddy Admin
API and the Docker socket are never exposed by either.

## 3. A node's certificate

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

## 4. Register the node

On the Control Plane host, with `edge-1.pem` (the certificate, not the key):

```bash
zefir-control node add --name edge-1 --cert edge-1.pem --tag prod
systemctl restart zefir-control
```

`node add` records the node (`pending`) with the certificate's fingerprint and
expiry, prints its id and writes `node.add` to the audit log. Remote nodes join
the fleet when `serve` starts, so restart it after adding one. A node name is
unique, and so is a certificate.

## 5. Run the agent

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

## Renewing and revoking (manual)

- **Renewal**: issue a new certificate (same steps), then record it as the
  node's current one and keep the old one valid until it expires:

  ```sql
  UPDATE nodes SET prev_cert_fingerprint = cert_fingerprint,
                   prev_cert_not_after = cert_not_after,
                   cert_fingerprint = '<new sha256>', cert_not_after = <ms>
   WHERE name = 'edge-1';
  ```

  (`openssl x509 -in node.pem -outform der | sha256sum` gives the
  fingerprint.) Replace `node.pem`/`node.key` on the node and restart the
  agent. Automatic renewal comes with the internal CA (M6b).
- **Revocation**: `UPDATE nodes SET status = 'revoked' WHERE name = 'edge-1';`
  Every new connection of the node is refused from then on; restart the
  Control Plane to close a session that is already open (the node also leaves
  the fleet). `DELETE /nodes/{node}`, which closes the stream at once, comes
  with M6b.

Back up `cp.db` and the master key as usual; the fleet CA key is yours to keep.

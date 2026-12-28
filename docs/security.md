# Security model

This page describes how Zefir protects the things that can take over a server:
secrets, the deploy webhook, API credentials, the Caddy Admin API and the Docker
socket. Report vulnerabilities privately to the maintainers rather than in public
issues.

## Secrets

| Aspect | Design |
|---|---|
| Algorithm | XChaCha20-Poly1305 (authenticated encryption), `zefir_adapters::crypto` |
| Key | One 32-byte **master key**, from `ZEFIR_MASTER_KEY` (base64) or a file (default `/etc/zefir/master.key`). The file must not be readable by group or others: anything but `0600`/`0400` is refused. Create it with `zefir-control keygen`. |
| Nonce | 24 random bytes per value (a fresh nonce for every write, safe with random nonces thanks to XChaCha's extended nonce). |
| Associated data | `zefir:secret:v1:<scope>/<id>:<KEY>`: the ciphertext is bound to its project or service **and** key, so a value copied to another row (or another service) fails authentication instead of leaking. |
| Key rotation | Every sealed value stores the id of the key that sealed it (first 8 bytes of a SHA-256 over the key). The cipher seals with its primary key and can open with retired keys, which is the building block for rotation (re-sealing tooling is future work). |
| At rest | `secrets` rows hold only `key_id`, `nonce`, `ciphertext`. |
| In memory | Plaintext lives in `SecretValue`, zeroed on drop, whose `Debug` prints `<redacted>`. `EnvVars` and `ContainerSpec` print variable **names** only. |
| Decryption | Only by the agent, while building the environment of a candidate or migration container. The Control Plane hands the agent sealed values. |
| API | Write-only: `PUT` sets a value, `GET` lists keys with `"value": "********"`. Values are never logged. |

Losing the master key makes every secret unrecoverable: back it up separately from
the database. Anyone with the key **and** `cp.db` can decrypt the secrets.

Container environment variables are visible to anyone who can run `docker inspect`
on the host; protect access to the Docker socket accordingly.

### Catalog-generated secrets

Templates of the [service catalog](catalog.md) never contain a secret: their
passwords and keys are generated at instantiation from the operating system's
random generator (`getrandom`, rejection sampling over the template's
alphabet) and sealed like any other secret, as service secrets plus, for each
database, its full connection URL as a project secret. The plaintext is
returned **once**, in the `201` response of
`POST /templates/{id}/instantiate` (`admin` scope, `Cache-Control: no-store`),
like an API token at creation; the audit entry `template.instantiate` records
neither the body nor the response, and nothing logs the values
(`GeneratedSecret` prints `<redacted>`). There is deliberately no endpoint that
reveals a stored secret later: see [catalog](catalog.md#generated-secrets-are-shown-once).
Templates refuse plain variables that look like secrets, URLs with
credentials outside sealed variables, the Docker socket, privileged
containers and host paths (see [catalog rules](catalog.md#rules)).

### Imported Compose files

A [Compose file](compose.md) is untrusted input. Importing one opens no file, follows no
URL and runs nothing on the Control Plane, and it needs the `admin` role.

- Credentials are followed through `${…}`: what they are put into is sealed, and using one
  outside of a variable stops the import. No answer, error, log line or audit entry
  contains the value of a secret, and errors about the file never quote it.
- `Cache-Control: no-store`, nothing is stored before the import, and the texts are wiped
  from memory after use.
- The bind-mount policy applies as always (the Docker socket is refused for everyone), and
  each allowed path also needs its own confirmation: the policy protects the server, not
  the personal data in `/home` or `/root`.
- The import accepts only what was previewed. The digest is an HMAC with a random key that
  exists only in memory, so that it cannot be used to test guesses of a password.
- YAML aliases are counted before they are copied, and size, depth and the text produced by
  variables are limited.

## Registry credentials

Credentials of private container registries (`zefir registries add`, see
[deployments](deployments.md#private-registries)) follow the secret design with
these differences:

| Aspect | Design |
|---|---|
| At rest | `registry_credentials` rows hold the host, the username and the sealed password only (`key_id`, `nonce`, `ciphertext`). Associated data: `zefir:registry:v1:<host>:<username>`, so a ciphertext moved to another host or user fails to open. |
| API | `admin` scope for every route, reads included. Write-only: no response carries the password; changes are audited (`registry.set`, `registry.delete`) without the body. |
| Decryption | By the **Control Plane**, once per rollout, for the registry of the image being deployed only (a registry is matched by the image reference's host; images without one are Docker Hub). |
| In transit | To the embedded agent: in memory. To a remote agent: inside the `Deploy` command (`registry_auth`), only over the mTLS stream. |
| On the agent | Never stored: not in `agent.db`, not in the desired state, not in the applied-command record. It is used for that deployment's pull (the agent checks again that its host is the image's registry) and dropped. `RegistryAuth` and the protocol message print `<redacted>`/the length only. |
| Docker | Passed to the Engine API as the pull's `X-Registry-Auth`; Docker does not store it. `~/.docker/config.json` is never read by the agent. |

A credential should be a read-only token (for `ghcr.io`, a token with
`read:packages` only), so a leak cannot push images.

## Database backups

[Backups](backups.md) follow the same design: the dump tools get the database
password from the service's sealed secret through the environment of the
`docker exec`, never on a command line, and errors are redacted. The secret key of
an S3 destination travels inside the backup command (over mTLS to a remote agent)
and is held in memory for that job only: `agent.db` records jobs without it. In
`cp.db` it is sealed with associated data naming the destination's id, endpoint,
bucket and access key id, so it can only ever be sent to the server it was entered
for: changing any of them asks for it again. No response returns it. The
dumps themselves are **not encrypted by Zefir**: they are readable by root on the
node and by whoever can read the bucket.

## Deploy webhook

`POST /api/v1/hooks/deploy/{project}/{service}` deploys code, so it is authenticated
by an HMAC rather than a long-lived token:

- **Per-service secret**: 256 random bits, generated by the server
  (`POST …/webhook-secret`), shown once, stored sealed with the master key (HMAC
  verification needs the plaintext, so it cannot be hashed). Calling the endpoint
  again rotates it.
- **Signature**: `X-Zefir-Signature: sha256=hex(HMAC-SHA256(secret, "<timestamp>.<raw body>"))`,
  compared in **constant time**.
- **Freshness**: `X-Zefir-Timestamp` (Unix seconds) must be within **5 minutes** of
  the server clock, in either direction.
- **Replay protection**: an accepted signature is recorded in `webhook_nonces`; the
  same signed request is rejected while it is inside the window, and the window
  rejects it afterwards. The signature is verified **before** a nonce is recorded,
  so unauthenticated callers cannot fill the table; expired nonces are purged.
- **No oracle**: unknown projects or services, services without a secret, malformed
  headers, bad signatures, expired timestamps and replays all answer the same
  `401 {"error": "unauthorized"}`. The reason is only logged.
- **Payload**: only an image reference is accepted. Pinning a digest
  (`…@sha256:…`) is recommended so a moved tag cannot change what is deployed.

## API tokens

- Tokens are `zft_` + 256 random bits (base64url). The prefix makes leaked tokens
  easy to spot in logs and secret scanners.
- Only `SHA-256(token)` is stored (`api_tokens.token_hash`); a fast hash is
  appropriate because tokens have full entropy (no dictionary to attack). The
  plaintext is printed once by `zefir-control token create`.
- Tokens can expire (`--ttl-days`); `last_used_at` is recorded on every use.
- `Authorization: Bearer <token>` is required on every API endpoint except
  `/healthz` and the webhook.
- Tokens are **scoped** (`read` < `deploy` < `admin`, see
  [API scopes](api.md#scopes)): give CI a `deploy` token and monitoring scripts a
  `read` token, so a leaked token cannot change secrets or the catalog, or
  create other tokens. Every route declares its minimum
  scope in the router, and writes default to `admin`. A missing scope is `403`.
- Tokens and session cookies must never cross a network in clear text: see
  [transport](#transport).

## Transport

The API and dashboard listener (`listen`, `127.0.0.1:8443` by default) speaks plain
HTTP unless `[tls]` is configured. Bearer tokens and session cookies travel in
headers, so:

- **Loopback (default)**: plain HTTP is fine; nothing leaves the host. Expose the
  API through a Caddy route with a domain (automatic HTTPS) or an SSH tunnel.
- **Built-in HTTPS**: set `tls.cert_file` and `tls.key_file` (PEM; see
  [configuration](configuration.md#tls)). The listener then accepts TLS only
  (rustls, TLS 1.2 and 1.3, HTTP/1.1 and HTTP/2 over ALPN). The files are read at
  start: restart the Control Plane after renewing the certificate. Zefir does not
  generate certificates: use one from your ACME client, an internal CA, or a
  self-signed one for testing (below). Keep the key readable only by the Zefir
  user (mode `0600`).
- **Non-loopback without TLS is refused** at startup. Behind a TLS-terminating
  proxy on a trusted network (for example the Control Plane in a container behind
  a reverse proxy), set `tls.allow_plain_http = true`; the server then logs a
  warning on every start.
- **Proxy listener (Caddy)**: `[proxy] socket` adds a second, plain-HTTP
  listener on a Unix socket for Zefir's own Caddy, which terminates TLS on the
  dashboard's domain ([configuration](configuration.md#proxy-listener)). It is
  not a TCP port: app containers on `zefir-edge` cannot reach it, and the
  Control Plane is not bound to the bridge address. The socket is created mode
  `0600` (the Control Plane's user, and root, which Caddy runs as in its
  container) in `/run/zefir/caddy/control`, which only the Caddy container
  mounts. On this listener only, the client address is the **last**
  `X-Forwarded-For` entry: Caddy sets it from the TCP peer and, without
  `trusted_proxies`, ignores the client's own `X-Forwarded-*` headers, so the
  login throttle and the audit log see real client addresses. On `listen` the
  header is never trusted (otherwise any local client could pick the address
  the throttle keys on). Whoever can connect to the socket can choose the
  address, hence the mode.

A self-signed certificate for testing (clients must trust `cert.pem`):

```bash
openssl req -x509 -newkey ec -pkeyopt ec_paramgen_curve:P-256 -nodes -days 365 \
  -subj /CN=zefir.example.com -addext subjectAltName=DNS:zefir.example.com \
  -keyout /etc/zefir/tls/key.pem -out /etc/zefir/tls/cert.pem
chmod 600 /etc/zefir/tls/key.pem
```

### Agents (gRPC)

Remote agents connect to a separate listener, `[grpc]` (`0.0.0.0:8444` when
configured; absent otherwise), see [multi-server](multi-server.md):

- **Mutual TLS only**, no plaintext mode: rustls with aws-lc-rs, TLS 1.3 only,
  HTTP/2 over ALPN `h2`. Client certificates must chain to the internal CA (or
  to `grpc.client_ca_file`, manual PKI) or the handshake fails. A client
  certificate is optional at the TLS layer (`Enroll` has none), but `Connect`
  and `RenewCertificate` require one: without it the call is refused with
  `UNAUTHENTICATED`.
- **Hybrid post-quantum key exchange**: both ends prefer `X25519MLKEM768`
  (X25519 combined with ML-KEM-768, FIPS 203), the first group of rustls'
  aws-lc-rs default provider, so a recorded session cannot be decrypted later
  by a quantum computer unless both X25519 and ML-KEM-768 are broken
  ("harvest now, decrypt later"). X25519, P-384 and P-256 remain as fallbacks
  for a peer without ML-KEM. The adapter tests pin this: a handshake between
  the configurations of an agent and the Control Plane must negotiate
  `X25519MLKEM768`. **Authentication is still classical**: certificates are
  signed with ECDSA P-256 (see below), which protects against an active
  attacker today but not against a future quantum one; post-quantum
  signatures are planned in [plan 0003](plans/0003-post-quantum-signatures.md).
- **Server certificate**: unless `grpc.cert_file`/`key_file` are set, the
  internal CA issues it for `grpc.server_names` at every start (30 days, a
  fresh key held in memory only) and renews it in memory at two thirds of its
  lifetime; the presented chain ends with the CA certificate agents pin.
- **Identity from the certificate only**: the SHA-256 fingerprint of the
  client's leaf certificate is looked up in `nodes` (the current certificate,
  or the previous one until it expires). Unknown or expired certificates and
  revoked nodes get `PERMISSION_DENIED`; refusals are logged with the peer
  address and the fingerprint. The agent's `Hello` and `node_name` are never
  trusted for identity.
- **Revocation** (`DELETE /api/v1/nodes/{node}`, `zefir-control node revoke`)
  is terminal: the open session is closed at once (from another process, at
  the node's next heartbeat) and every later connection or renewal is refused.
- **Agents pin the CA**: no system roots, and the Control Plane's certificate
  must name the dialed host.
- **Bounded handshakes**: at most 64 in progress, 10 s each, off the accept
  loop, so a silent client cannot block others. HTTP/2 keepalive pings (30 s,
  20 s timeout) on both ends drop half-open connections.
- **Key files**: every private key (`grpc.key_file`, the node's `key_file`)
  must not be readable by group or others, or the process refuses to start
  (`chmod 600`). Errors never print key material. The node key that seals the
  secrets cached on a node (`<data_dir>/node.key`) is created with mode `0600`.
- Secrets travel in plaintext **only** inside this mTLS stream and are
  re-sealed with the node key before the agent stores them.

### Internal CA and enrollment

See [multi-server](multi-server.md#enrollment) for the flow.

- **Internal CA** (`zefir_adapters::pki`): ECDSA P-256 (classical, not
  post-quantum; see [plan 0003](plans/0003-post-quantum-signatures.md)), self-signed, valid 10
  years, may sign end-entity certificates only (path length 0). Generated on
  first use and stored in `cp.db` (`pki`, a single row): the certificate in
  clear, the private key **sealed with the master key** (XChaCha20-Poly1305,
  associated data `zefir:pki:ca-key`, with its `key_id`). A backup of `cp.db`
  plus the master key restores the CA; a wrong master key or a tampered row is
  refused, never replaced by a new CA.
- **Node certificates**: issued from a CSR whose signature is verified (proof
  of possession); only its **public key** is used, and only ECDSA P-256 keys
  are accepted. The subject comes from the Control Plane: common name = node
  name, SAN `urn:zefir:node:<id>`, client authentication only, not a CA, a
  random 128-bit serial. 30-day lifetime (start backdated 5 minutes for clock
  skew), renewed at two thirds, never beyond the CA's expiry. The node's
  private key is generated on the node and never leaves it.
- **Enrollment tokens**: only the **SHA-256** of a token is stored
  (`enroll_tokens.token_hash`, 32 bytes), never the token. A token lives 15
  minutes by default (1 minute to 24 hours) and enrolls **one** node: it is
  marked used in the same transaction that inserts the node, by a conditional
  update that also re-checks expiry, so concurrent redemptions enroll a single
  node. The token's name and tags win over what the agent asks for. Tokens
  are `zfe_` + 256 random bits, created by `admin` principals
  (`POST /api/v1/nodes/enroll-tokens`) or on the server's command line, and
  shown once with the internal CA's SHA-256 fingerprint, which the agent pins
  (no trust on first use). Unused expired tokens are purged hourly; redeemed
  ones are kept as the record of who enrolled each node.
- **Redemption** (`Enroll`, no client certificate): an unknown, expired or
  used token gets one generic answer (`PERMISSION_DENIED`), so a caller learns
  nothing about tokens; the audit log keeps the exact reason. Those failures
  are throttled per client address with the login throttle (5 free attempts,
  then 1 s doubling to 15 minutes, `RESOURCE_EXHAUSTED`); throttled attempts
  are logged but not audited, so the audit log cannot be flooded. A bad CSR, a
  name or tags the token does not allow, or a taken name does not consume the
  token. The token travels only inside TLS, is zeroed after use and never
  logged (`Debug` of the request redacts it).
- **First contact pinned to the CA** (`zefir-agent enroll`): the agent
  trusts only the `--ca-sha256` fingerprint. Its TLS verifier requires a
  certificate with that fingerprint in the server's chain and verifies the
  server certificate against it alone (signature, validity, host name); any
  other server fails the handshake, so the token is never sent to it. The CA
  certificate in the answer is checked against the pin again before it is
  written. The token can be passed in `ZEFIR_ENROLL_TOKEN` (arguments are
  visible to other local users), is zeroed on drop and never logged or echoed
  in errors. An already enrolled node is not overwritten without `--force`.
- **Renewal** (`RenewCertificate`, authenticated by the node's current or
  previous certificate): a new 30-day certificate from a fresh CSR becomes
  current and the old one stays valid until it expires. The agent renews at
  two thirds of the lifetime with a **new key pair** each time, replaces its
  key and certificate files atomically (written to a temporary file with mode
  `0600`, synced, renamed) and reloads its TLS configuration without a
  restart; failures are retried with backoff while the current certificate
  keeps working.
- **Node files**: `<data_dir>/tls` is created with mode `0700` and `ca.pem`,
  `node.pem` and `node.key` with mode `0600`. At start an enrolled agent
  refuses a `ca.pem` that is not the CA it pinned.
- `Debug` output of the CA, of issued server keys and of node CSRs never
  prints a private key; errors never carry key material.

`auth.cookie_secure` (default `true`) marks the session cookie `Secure` with the
`__Host-` prefix, so browsers only send it over HTTPS, or to `http://localhost`.
Keep it on with built-in TLS (a warning is logged otherwise) and behind an HTTPS
proxy; turning it off is only meant for plain HTTP over a trusted network, where
the dashboard would otherwise be unable to sign in. Set `auth.public_url` to the
`https://` URL browsers use, so the `Origin` check matches it.

## Users and sessions

The dashboard signs users in with a password and a server-side session.

- **Roles**: each user is a viewer (`read`), an operator (`deploy`: also backs up, deploys,
  builds, rolls back, starts, stops and restarts) or an administrator (`admin`).
  The role is the [scope](api.md#scopes) of their sessions, checked by the server
  on every request; the dashboard only hides what would be refused. It is global:
  every viewer sees **every** project, including service logs, build logs, the
  names of environment variables and secrets (never their values), node metrics
  and alerts. Do not give an account to someone who may only know about some of
  the projects.
- **Changing a role** applies from the user's next request, without signing them
  out, and also limits the API tokens they own: a CI token stops deploying when
  its owner becomes a viewer. Tokens created with `zefir-control token create`
  have no owner and are only limited by their scopes. A live event or log stream
  that is already open is not interrupted (every role may read it).
- **An administrator always remains**: nobody changes their own role or deletes
  themselves, and the last administrator can be neither demoted nor deleted.
- **Passwords**: 12-1024 characters, hashed with **Argon2id** (19 MiB, 2
  iterations, 1 lane; PHC strings with a random salt), never logged or returned.
  Hashing runs off the async executor, at most 4 at once, so a burst of logins
  cannot exhaust memory. A login naming an unknown user still verifies a dummy
  hash, so response times do not reveal which usernames exist.
- **First user**: while no user exists, `serve` generates a random one-time
  setup token (256 bits) and writes it to `<data_dir>/setup-token`: atomically
  (temporary file, then rename), mode `0600`, owned by the service user, so
  only root and `zefir` can read it. It is **never logged** (the journal is
  readable by `adm` and `systemd-journal` members; the log line only names the
  file). Every start replaces it with a new token; creating a user (setup,
  `zefir-control user create`, or a start with a user present) removes the
  file. `POST /auth/setup` needs the token (constant-time comparison) and only
  works once; it is public, but useless without the token. `zefir-control user
  create` is the command-line alternative.
- **Session cookie**: 256 random bits; only its SHA-256 is stored (`sessions`), with
  a separate public id for listings. `HttpOnly` (unreadable by scripts),
  `SameSite=Strict` (not sent on cross-site requests), `Path=/` and, by default,
  `Secure` with the `__Host-` prefix (HTTPS only, not settable by subdomains).
- **Expiry**: idle (`auth.session_idle_secs`, 8 h) and absolute
  (`auth.session_ttl_secs`, 7 days); expired sessions are refused, deleted when
  presented and purged hourly. Logout and `DELETE /auth/sessions/{id}` revoke a
  session server-side.
- **CSRF**: cookie-authenticated `POST`/`PUT`/`PATCH`/`DELETE` requests must send the
  session's random CSRF token in `X-CSRF-Token` (compared in constant time) and,
  when the browser sends an `Origin`, come from the server's own origin
  (`auth.public_url`, or the `Host` header). Login and setup only accept JSON and
  check the `Origin` too. Bearer-token requests carry no ambient credentials and
  need no CSRF token; when an `Authorization` header is present the cookie is
  ignored.
- **Login throttling**: after 5 consecutive failures for a username or a client
  address, attempts are refused with `429` and `Retry-After` (1 s, doubling per
  failure, at most 15 minutes) without checking the password. The counters live
  in memory (a restart clears them). The client address is the TCP peer on
  `listen`, and the `X-Forwarded-For` set by Zefir's Caddy on the
  [proxy listener](#transport); behind another reverse proxy every client
  shares the proxy's address. Anyone who knows a username can keep it locked
  (up to 15 minutes at a time): on a dashboard published on a domain, choose
  an administrator name that is not obvious (not `admin`).

## Audit log

`audit_log` in `cp.db` is append-only (the API has no way to edit or delete
entries) and readable by `admin` principals at `GET /api/v1/audit`
([API](api.md#audit-log)). An entry records **who** (actor kind, id and name),
**what** (`action`, `target` path), **from where** (`ip`, the TCP peer) and the
**outcome** (HTTP `status`). It never contains request bodies, passwords, secret
values, tokens, cookies or CSRF tokens. The claimed username of a failed login is
kept (at most 64 characters) to spot guessing; it can be a password typed in the
wrong field, so keep access to the audit log to administrators.

| Recorded | Actor | Action |
|---|---|---|
| Every `POST`/`PUT`/`PATCH`/`DELETE` of an authenticated session or token, including ones refused for a missing scope (`403`) | `user` or `token` | `<resource>.<verb>`, for example `project.create`, `service.update`, `service.deploy`, `service.rollback`, `secret.set`, `webhook_secret.rotate`, `alert_channel.create`, `shedding.pause`, `user.update` (a role change), `user.delete`, `user.password_change`, `token.create`, `enroll_token.create`, `enroll_token.delete`, `node.revoke`, `session.revoke`, `auth.logout` |
| Successful and failed logins | `user`, or `anonymous` named after the claimed username | `auth.login`, `auth.login_failed` (`429` when throttled) |
| First-run setup attempts | `user` or `anonymous` | `auth.setup` |
| Accepted deploy webhooks | `webhook` (service id, `project/service`) | `service.deploy`, with the deployment id |
| `zefir-control user create` / `token create` | `system` | `user.create` / `token.create`, with the name and the role or scopes |
| `zefir-control node token create` / `node revoke` / `node add` | `system` | `enroll_token.create` (token id, name, tags, expiry) / `node.revoke` / `node.add` |
| Enrollments (`Enroll`) | `anonymous` named after the node, with its id | `node.enroll` (node id, name, tags, token id, certificate fingerprint, agent version), `node.enroll_refused` (`reason`: `unknown_token`, `expired_token`, `used_token`, `name_required`, `name_mismatch`, `tags_mismatch`, `name_taken`; the token id when known) |
| Certificate renewals (`RenewCertificate`) | `anonymous` named after the node, with its id | `node.renew_certificate` (new and previous fingerprints) |

Requests rejected before authentication (`401`, failed CSRF checks) and rejected
webhooks are only logged, so unauthenticated clients cannot fill the table. A
storage failure while recording is logged and does not fail the request.

## Notification channels and heartbeats

Telegram bot tokens and Discord/Slack webhook URLs are bearer credentials: anyone
holding one can post as Zefir.

- Channel configurations are sealed with the master key (XChaCha20-Poly1305, associated
  data `zefir:alert-channel:v1:<channel id>`), like secrets. The API never returns
  them; listings show a summary (`chat -100…`, `webhook on hooks.slack.com`).
- Delivery errors are built without the request URL (which contains the token) and
  response bodies are truncated, so neither reaches logs nor API errors.
- Webhook URLs must be `https://` (`http://` only on loopback).
- Alert messages never contain secret values or environment values.
- The external heartbeat URL (`heartbeat.url`) usually embeds a token: it is never
  logged, and an invalid URL is rejected without echoing it.

## Dashboard on a domain

The one-line install and `zefir install --domain` publish the dashboard and the
API on `https://<domain>/` ([dashboard](dashboard.md#access-on-a-domain)):

- **Reachability.** Caddy serves the domain on 80 (redirect only) and 443, with
  a Let's Encrypt certificate and `Strict-Transport-Security: max-age=31536000`
  (browsers then refuse plain HTTP for a year). Caddy reaches the Control Plane
  through the proxy socket only; app containers on `zefir-edge` cannot, and
  the loopback listener stays loopback.
- **Public paths** (no session or token): `GET /healthz`, `GET /install.sh`
  (holds no secret), `POST /api/v1/hooks/deploy/{project}/{service}` (HMAC and
  replay protection), `GET /api/v1/auth/status`, `POST /api/v1/auth/setup`,
  `POST /api/v1/auth/login` and the dashboard's static files. Everything else
  needs a session (with CSRF and `Origin` checks against `auth.public_url`) or
  a bearer token.
- **First access.** From the first start until the first administrator is
  created, the setup page is public but useless without the 256-bit setup
  token (`0600` file, never logged). The installer prints the token on the
  operator's terminal; run by cloud-init, it also lands in cloud-init's output
  log (`/var/log/cloud-init-output.log`, readable by root and `adm`). Create
  the administrator right after installing; a restart of `zefir-control`
  replaces the token.
- **Brute force.** Logins are throttled per username and per client address
  ([users and sessions](#users-and-sessions)); there is no global API rate
  limit.
- **Port 8444.** With a domain the gRPC listener for agents is opened on all
  interfaces (mutual TLS, enrollment throttled): restrict it to the nodes with
  a firewall. Ports Docker publishes, 80/443 included, bypass `ufw`'s default
  rules; the installer configures no firewall.

## Services that share a hostname

A [domain with a path](networking.md#sharing-a-hostname-by-path) chooses which
service answers. It protects nothing:

- **It is not access control.** Applications do not all read a path the way Caddy
  does (`/api/..%5cadmin`, `/api;v=1`), so do not put a service on a path, or
  another one on the bare hostname, to hide part of it. Each service must check
  who calls it.
- **They share an origin.** For a browser, everything on `shop.example` is one
  site: a script served under `/blog` can read the cookies (except `HttpOnly`)
  and the `localStorage` of the shop, and send requests as its user. Share a
  hostname only between services that trust each other; use another hostname
  otherwise.

No service can take a path of the dashboard's host.

## Node installer

`deploy/install.sh` ([multi-server](multi-server.md#install-script)) runs as
root on a new node, so:

- The one-line install pipes it from GitHub's release page
  (`releases/latest/download/install.sh`) into `sudo sh`: its trust is GitHub
  and TLS. The script runs from a function called on its last line, so a
  download cut short runs nothing. When Docker is missing it runs Docker's
  convenience script (`https://get.docker.com`, unpinned) as root, or Docker's
  `dnf` repository on the RHEL family; install Docker yourself and pass
  `--no-install-docker` to avoid it. Without a domain and with a terminal, it
  reads the answers from `/dev/tty`.
- It is served by the Control Plane at `GET /install.sh` without
  authentication and contains no secret. The install command fetches it from
  `auth.public_url` only when that is an `https://` URL; its trust is that
  URL's TLS certificate (the web PKI), not the pinned fleet CA. Read it first
  (`curl -fsSL …/install.sh | less`) if in doubt.
- It downloads only over `https://` (`curl --proto =https`, redirects
  included; `http://` mirrors are refused) and verifies every binary's SHA-256
  against the release's `SHA256SUMS` before installing anything: a missing or
  mismatching checksum aborts with nothing changed. Files are replaced
  atomically.
- The enrollment token reaches the script and `zefir-agent enroll` through
  `ZEFIR_ENROLL_TOKEN`, never as an argument (arguments are visible to every
  local user); it stays in the operator's shell history, but it is single-use
  and expires (15 minutes by default). The script never prints it.
- The agent runs as the unprivileged `zefir` user under a sandboxed systemd
  unit (`NoNewPrivileges`, `ProtectSystem=strict` with only `/var/lib/zefir`
  and `/run/zefir` writable, no capabilities, private `/tmp` and devices,
  restricted address families). It is in the `docker` group to reach the
  Docker socket, which is **root-equivalent** on the host: the sandbox limits
  mistakes in the agent itself, not what the Docker API allows. The
  configuration is `0640 root:zefir`, the TLS directory `0700` and its files
  `0600`, owned by `zefir`.

`zefir install` ([installation](installation.md)) follows the same rules:

- Discovery is read-only (Docker listing and inspection, `/proc`, `nginx -T`
  on the host or through `docker exec`); nothing changes before the summary
  is confirmed or `--yes` is given.
- The enrollment token comes from `ZEFIR_ENROLL_TOKEN` (or `--token` typed on
  the command line), is masked in the form, redacted in every summary and
  `Debug` output, never written to a file, and reaches `zefir-agent enroll`
  only through its environment.
- `zefir-control.service` runs the Control Plane as `zefir` under the same
  sandbox as the agent; the master key is `0600`, owned by `zefir`.
- The Caddy container publishes only 80/443; its Admin API is a Unix socket
  (mode `0666`) inside `/run/zefir`, which is `0750` and owned by `zefir`, so
  only root and `zefir` reach it, and no service can mount it (bind policy).

## Self-update

[Updates](updates.md) keep the services' sandbox intact: `zefir-control` and
`zefir-agent` never get write access to `/usr/local/bin` or a way to restart
themselves. The privileged work is done by `zefir-updater.service`, a root
`oneshot` unit started by `zefir-updater.path` when a request file appears:

- **One narrow ability.** The unprivileged services can only write
  `/var/lib/zefir/update/request` (directory `0770 root:zefir`). The file
  holds a version and nothing else; the updater opens its directory and then
  the file with `O_NOFOLLOW` (the `zefir` user owns `/var/lib/zefir` and
  could swap either for a symlink: both are refused) and `O_NONBLOCK` (a FIFO
  cannot block it), requires a regular file
  of at most 32 bytes, deletes it, and accepts only `MAJOR.MINOR.PATCH`
  (ASCII digits, no leading zeros, at most 9 digits each). The version is
  only used in a fixed `https://github.com/LuiferEduardoo/zefir/...` URL and
  in file names; it never reaches a shell. A compromised service can at most
  ask for a newer published release.
- **Nothing staged by the service is trusted.** The updater downloads
  `SHA256SUMS` and the binaries itself (rustls, `https://` only, redirects only
  to `https://`), into `/var/lib/zefir-updater/staging` (`0700 root`),
  verifies every checksum and runs each binary's `--version` before touching
  `/usr/local/bin`. It never downgrades: it refuses a version that is not
  newer than its own.
- **No writes into the services' directories.** Its status goes to
  `/var/lib/zefir-updater/status.json` (directory `2750 root:zefir`, file
  `0640`): root never writes where the `zefir` user could plant a symlink.
- **Atomic installs and rollback.** Binaries are written next to the target,
  `fsync`ed and renamed over it; the replaced ones are kept as
  `<name>.previous` and restored automatically when the restarted services do
  not become healthy.
- **Sandbox of the updater.** `ProtectSystem=strict` with only
  `/usr/local/bin`, `/var/lib/zefir-updater` and `/var/lib/zefir/update`
  writable, `NoNewPrivileges`, `PrivateTmp`, `ProtectHome`, kernel
  protections, and only `AF_UNIX`/`AF_INET`/`AF_INET6` sockets. It keeps
  root's capabilities (it replaces root-owned files and asks systemd to
  restart units); reducing them is a follow-up.
- **Residual risk.** The release is trusted through `SHA256SUMS` from the same
  GitHub release over TLS, like `install.sh`: whoever can publish a release on
  the repository can publish binaries that verify. The build provenance
  attestations are not verified by the updater (`gh attestation verify` by
  hand). The default mode, `notify`, leaves the decision to a human;
  automatic updates are opt-in.

## Caddy Admin API

The Admin API can rewrite all routing (and therefore intercept all traffic), so it
must only be reachable by the agent:

- **Default**: a Unix socket in a host directory mounted into the Caddy container,
  with no TCP admin listener (`caddy.admin_socket`, see
  [networking](networking.md#admin-api-exposure)). Containers on `zefir-edge`
  cannot reach a Unix socket on the host.
- A TCP `caddy.admin_url` is accepted only for `http://` loopback addresses
  (`127.0.0.1`, `[::1]`, `localhost`); `zefir-control` refuses to start otherwise.
- Never configure Caddy's admin listener on `0.0.0.0` in production: inside a
  container on `zefir-edge`, every public service could reach it.
- **Local users**: Caddy creates the socket as root inside its container, so it
  must be world-writable (`|0666`) for the `zefir` user to connect. The
  directory is the gate: [`zefir install`](installation.md#what-it-changes)
  creates `/run/zefir/caddy` with mode `0750`, owned by `root:zefir` (inside
  `/run/zefir`, `0750 zefir:zefir`), so only root and `zefir` can reach the
  socket, and the Control Plane's proxy socket in `/run/zefir/caddy/control`.
  Because `/run` is a tmpfs and Docker would recreate a missing bind-mount
  source as `root` with mode `0755` when it restarts Caddy at boot (before
  Zefir's service starts), the installer also writes
  `/etc/tmpfiles.d/zefir.conf`, which recreates these directories with the
  same modes early in the boot. Installs made before this change had
  `/run/zefir/caddy` at `0755`: re-run `zefir install` to fix it.
- The Caddy image is pinned to a minor version (`caddy:2.11`), bumped with
  Zefir releases; the integration tests run against the same image.

## Docker

- Only the agent talks to the Docker socket.
- Every resource Zefir creates is labeled `dev.zefir.managed=true`; the Docker
  adapter refuses to stop, remove or reconfigure anything without that label.
- Service containers never publish host ports. Internal services (databases) only
  join their project network.
- Service bind mounts follow the [bind-mount policy](#volumes-and-bind-mounts):
  the Docker socket and the Caddy Admin API socket are never mounted into a
  workload. Named volumes Zefir creates are labeled `dev.zefir.managed=true`;
  no volume is ever removed.
- Image pruning only removes references Zefir recorded in its own releases (never
  the last `K` releases of any service, never images in use, never forced) and
  dangling images labeled `dev.zefir.managed=true`.

## GitHub sources and builds

[GitHub sources](github.md) let Zefir build images from repositories on the
server.

- **App credentials**: the GitHub App's private key, webhook secret and client
  secret are sealed with the master key (XChaCha20-Poly1305, associated data
  binding each to its App and purpose), never returned by the API and never
  logged. The App only gets read access to contents and metadata.
- **Installation tokens** are requested with a 9-minute RS256 JWT, kept in
  memory for at most 55 minutes, and only ever sent in an `Authorization`
  header to the configured API: never in a URL, a process argument, a file or
  a log. Source archives are downloaded with them (no `git` on the host); the
  redirect to `codeload.github.com` drops the header (it carries its own
  short-lived token).
- **Webhook**: `X-Hub-Signature-256` (HMAC-SHA256 of the raw body with the
  App's webhook secret, compared in constant time); each `X-GitHub-Delivery`
  id is accepted once and remembered 30 days; bodies over 5 MiB are refused.
  GitHub signs no timestamp, so a delivery older than 30 days could be
  replayed: it would rebuild an existing commit, which a push of that commit
  could do anyway.
- **Browser round trips** (App creation and installation) carry a one-time
  `state`: 256 random bits, stored as its SHA-256, valid 10 minutes, bound to
  the dashboard session that started the flow, which must still be active.
  The callbacks are public `GET`s because the `SameSite=Strict` session
  cookie is not sent on GitHub's cross-site redirect. An installation is only
  recorded once GitHub confirms, with the App's own JWT, that it belongs to
  the App. Zefir only contacts the configured `[github]` URLs and only
  redirects to its own dashboard paths.
- **Management** endpoints need the `admin` scope (creating and installing an
  App also need a dashboard session); manual builds `deploy`; build reads
  `read`. Changes are audit-logged (`github.app_connected`,
  `github.installation_added`, `github.sync`, `github.app_removed`,
  `github.push`, `service.build`).
- **Builds run untrusted code**: the repository's Dockerfile runs on the
  server inside BuildKit's containers, on Docker's default bridge network
  (outbound internet allowed), **never** with the host network or privileged
  steps (`--network=host` and `security.insecure` entitlements are not
  granted), within Docker's isolation. Anyone who can push to a connected
  branch can run code during the build and deploy it: **only connect
  repositories you trust**, and protect their branches. Docker does not apply
  CPU and memory limits to BuildKit builds started through its API; the
  timeout, one build at a time and the size caps bound them, and the classic
  builder applies hard limits (without BuildKit features).
- **Build secrets** are opened only for the build, written to `0600` files in
  the build's private (`0700`) directory and served through the BuildKit
  session (never build arguments, never stored in the image); the directory
  is removed after the build. Every secret value of the service and its
  project is replaced by `***` in build logs before they are stored, streamed
  or logged.
- **Built images** stay local (`zefir-build/…`, labeled
  `dev.zefir.managed=true`), are never pushed or pulled, and releases pin
  their image id.

## Migration from Docker + nginx

The migration ([migration](migration.md)) runs as root in `zefir install` and
`zefir migrate`, outside the agent:

- It is the one place that touches containers without Zefir's label, and only
  the ones the operator selected (stop, start, restart policy, and `finalize`'s
  removal of stopped ones, never with their volumes), nginx's container (stop,
  `docker exec` of `cat`, `nginx -t` and `nginx -s reload`, joining
  `zefir-edge`) and Zefir's own Caddy.
- nginx's files are changed in place (each changed line marked
  `# zefir-migrate:`); nothing is deleted, and every original is in the
  backup.
- The backup directory `<data-dir>/migration/` is `0700` and its files
  `0600`, root only: `docker inspect` of the migrated containers holds their
  environment, secrets included.
- Secret-looking variables are imported as service secrets through the API
  (sealed by the Control Plane); progress lines and errors never contain a
  value.
- Root's plain `docker login` credentials (`/root/.docker/config.json`) for
  the registries of the selected images are imported as [registry
  credentials](#registry-credentials) through the API when Zefir has none for
  that registry; progress lines and errors name the registry only.
- On an all-in-one server it uses its own admin API token (`zefir-migration`,
  7 days, created with `zefir-control token create` as the `zefir` user) kept
  in `<data-dir>/migration/api-token` (`0600`, root); revoke it from the
  dashboard or with `DELETE /api/v1/tokens/{id}` once the migration is
  finalized. On an agent node it uses the admin token given in `ZEFIR_TOKEN`,
  never the enrollment token.
- A host nginx moved behind Caddy listens on the `zefir-edge` network's
  gateway address (reachable from the host and containers, not from the
  internet) in plain HTTP; Caddy terminates TLS for its domains.
- Every change made through the API is in the [audit log](#audit-log); the
  host-side steps are recorded in the backup's `manifest.json`.

## Volumes and bind mounts

A bind mount gives a container the host's files, so a service that could mount
`/var/run/docker.sock` or `/` would own the node. Only `admin` tokens and users
create or change services (and so their volumes), and every bind mount must pass
the policy in `zefir_domain::BindPolicy`:

| Host path | Policy |
|---|---|
| `/` and any directory that contains a protected path (`/var`, `/var/lib`, `/etc`, …) | refused |
| `/run`, `/var/run` (the Docker socket, `/run/zefir` with the Caddy Admin API socket), `/var/lib/docker`, `/var/lib/containerd`, `/etc/docker`, `/var/lib/zefir`, `/etc/zefir`, `/proc`, `/sys`, `/dev`, `/boot`, and anything inside them | refused |
| Inside `/etc`, `/usr`, `/bin`, `/sbin`, `/lib`, `/lib32`, `/lib64`, `/libx32` | read-only only (for example `/etc/localtime`) |
| Anything else (`/srv/…`, `/opt/…`, `/home/…`, `/mnt/…`) | allowed |

- Paths are compared by component (`/etcetera` is not inside `/etc`) and must be
  absolute and normalized, so `..` cannot climb out of an allowed directory.
- The Control Plane checks the policy when a service is saved; the agent checks it
  again before creating a container, also denying the directory of its configured
  Caddy Admin API socket, and repeats the check on the path with symlinks
  resolved, so a symlink to a protected path is refused. A path the agent itself
  cannot see (for example under `/home` with the unit's `ProtectHome=yes`) is only
  checked as written.
- Bind sources must exist (Docker is told not to create them), so a typo never
  makes Docker create root-owned directories.
- A non-default Zefir data directory is not on the list: keep it outside the
  paths operators mount.
- Named volumes are global on a node and referenced by name: an admin can mount a
  volume that belongs to another project or to an unmanaged workload (this is how
  a migrated workload keeps its data). Mounting does not modify or relabel an
  existing volume, and Zefir never removes volumes.

## Threats not covered yet

- No rate limiting on the API or webhook beyond login throttling (put a reverse
  proxy in front).
- An agent session opened with a certificate stays open after that
  certificate expires: the Control Plane checks certificates when a
  connection or call starts. Renewal at two thirds and HTTP/2 reconnects keep
  this window short in practice.
- Nodes registered with the manual PKI are not renewed automatically.
- Revocation keeps the node's row: its name cannot be reused by a new node.
- The internal CA certificate (10 years) has no rotation procedure yet.
- `install.sh` checks the binaries only against `SHA256SUMS` from the same
  release, which catches corruption and a mirror serving other files but not
  a compromised release; the build provenance attestations of every asset
  are verified by hand (`gh attestation verify`, see
  [installation](installation.md#release-assets)). The self-updater has the
  same limit ([self-update](#self-update)).

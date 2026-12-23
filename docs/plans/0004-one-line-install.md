# 0004 — One-line installer

**Status: APPROVED (2026-12-22) with the decisions below. Units 1–11 implemented; unit 12 (the manual VM checklist) and the release rehearsal are pending.**

## Context

Goal: install Zefir like Coolify — one command on a fresh server, ending with a working Control Plane and a link to the dashboard:

```bash
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh | sudo sh
```

Owner decision already taken: after the install the dashboard is **served behind Zefir's Caddy on a domain with a Let's Encrypt certificate**. The domain is asked during the install (a flag or environment variable on the unattended path). Not `IP:port`, not localhost-only.

What exists today (read on 2026-12-22, commit `9d20fa0`):

- **No release is published.** No workflow builds or uploads release assets; `.github/workflows/ci.yml` only runs fmt, clippy, unit tests, Docker integration tests, `shellcheck -s sh deploy/install.sh` and the dashboard checks. Plan 0002 lists this as follow-up #120/#172.
- **`deploy/install.sh`** (POSIX `sh`, 542 lines, tested under `dash` by `crates/zefir-control/tests/install_script.rs` against a `file://` fake release with `DESTDIR`):
  - downloads `<name>-<version>-<arch>-unknown-linux-<gnu|musl>` from `<base>/v<version>/` and verifies it against `SHA256SUMS` from the same release; `<gnu|musl>` is chosen by looking for `/lib/ld-musl-*.so.1`, so a glibc host asks for a **`-gnu`** asset;
  - `DEFAULT_VERSION="0.1.0"` is kept equal to the workspace version by a test (`install_script.rs:144`); the Control Plane embeds the script (`include_str!` in `crates/zefir-control/src/http/mod.rs:71`) and serves it at `GET /install.sh`, so a node gets the agent matching its Control Plane;
  - with a terminal on stdin it installs `zefir`, `zefir-control` and `zefir-agent` and `exec`s `zefir install` (the TUI); **piped, it always installs an agent** and, without `--cp`, leaves it unenrolled and stopped;
  - it refuses to run without Docker (`grep -q '^docker:' /etc/group`) and without systemd.
- **`zefir install`** (`crates/zefir-cli/src/install/`) already has `--mode all-in-one|agent`, `--domain`, `--acme-email`, `--data-dir`, `--migrate` (default `none`), `--yes`, `--dry-run`, a non-interactive path (`batch.rs`) and a TUI (`tui.rs`, `wizard.rs`). For all-in-one, `steps::control_config` (`steps.rs:119`) writes `listen = "127.0.0.1:8443"`, `[caddy] admin_socket`/`acme_email` and, **when a domain is given, only** `[grpc] listen = "0.0.0.0:8444"` with `server_names = [<domain>]`. It writes no `[auth] public_url` and creates no route for the dashboard. Its final note tells the operator to create the first admin on the command line and to open the dashboard **through an SSH tunnel** (`steps.rs:329`).
- **Caddy** runs as the container `zefir-caddy` (`caddy:2`, a floating tag) on the `zefir-edge` network, publishing 80/443, with the Admin API on a Unix socket in the host directory `/run/zefir/caddy` mounted at `/run/zefir` (`steps::caddy_run_args`, `steps.rs:340`). The socket is created with mode **`0666`** (`CADDY_ADMIN=unix//run/zefir/caddy-admin.sock|0666`) in a directory created `0755 root` (`plan_edge`), so **any local user of the host can drive the Admin API**.
- **Caddy cannot reach the host's loopback.** The Control Plane listens on `127.0.0.1:8443`, which is the container's own loopback from Caddy's side. Plan 0002 deviation #161 hit the same wall for nginx and bound it to the `zefir-edge` gateway address. Binding the Control Plane there would expose the whole API, unencrypted, to **every app container on `zefir-edge`**, which could also spoof `X-Forwarded-For`; `zefir-control` also refuses plain HTTP on a non-loopback `listen` unless `tls.allow_plain_http` is set (`docs/security.md#transport`).
- **`CaddyGateway::set_fallback`** (`crates/zefir-adapters/src/caddy/mod.rs:170`) already writes a host-matched `reverse_proxy` route with an arbitrary `dial` and an `@id` outside the `zefir-svc-` prefix, so the agent's reconcile never removes it. The migration uses it for nginx. The gateway's `bootstrap` (`GET /config/` + `POST /load`) preserves routes. Whether routes survive a restart of the Caddy container is **not verified**: it runs `caddy run` without `--resume`, which in Caddy 2 starts from an empty config.
- **First access.** While no user exists, the Control Plane generates a 256-bit one-time setup token (`tokens::generate_secret`) held **in memory only** (`app/mod.rs:233`), regenerated on every start, and logs it with `warn!` (`main.rs:814`). The dashboard's setup page posts it to the public `POST /api/v1/auth/setup` (constant-time compare, serialized, not throttled — the token's entropy makes throttling unnecessary). Today the docs say `journalctl -u zefir-control | grep 'setup token'`.
- **Sessions.** `auth.cookie_secure` defaults to `true` (`Secure`, `__Host-` prefix); `auth.public_url`, when set, is the only accepted `Origin` for cookie-authenticated requests (`http/auth.rs:74`) and makes enrollment tokens print `curl -fsSL <public_url>/install.sh | …` (`main.rs:480`, `app/enroll.rs:119`).
- **Login throttling** (`zefir_domain::auth::LoginThrottle`, 5 free attempts then up to 15 min) is keyed by `user:<name>` and `ip:<peer>`, where the peer is the TCP `ConnectInfo` (`app/accounts.rs:47`, `http/auth.rs:119`). Behind a proxy, every client would share the proxy's address (or have none on a Unix socket).
- **Public paths** once the listener is reachable: `GET /healthz`, `GET /install.sh`, `POST /api/v1/hooks/deploy/{project}/{service}` (HMAC + replay protection), `GET /api/v1/auth/status`, `POST /api/v1/auth/setup`, `POST /api/v1/auth/login`, and the dashboard's static files (`http/mod.rs:160-173`). Everything else needs a session or a bearer token. The dashboard sends CSP, `X-Frame-Options`, `nosniff`, `Referrer-Policy`, but **no HSTS** (`docs/dashboard.md#serving-and-security-headers`).
- **Dashboard embedding is optional**: `rust-embed` reads `web/build` at compile time; without it the binary builds and serves no dashboard (`http/dashboard.rs:14`). A release built without `npm run build` first would silently ship no dashboard.
- **Build facts relevant to static binaries**: `aws-lc-rs` 1.20 / `aws-lc-sys` 0.48 (rustls and the PKI), `ring` 0.17, `libsqlite3-sys` 0.40 (bundled SQLite), `protoc-bin-vendored` 3.3 (runs on the build host), `[profile.release]` already has `lto = "thin"`, `codegen-units = 1`, `strip = "symbols"`; `rust-toolchain.toml` tracks `stable` (not pinned).
- Plan 0002's open questions "Should the installer publish the dashboard on the Control Plane's domain (#151)?" and "Should the installer create the first administrator instead of printing the command?" are answered here.

### Scope

In scope: a release workflow and its assets; `install.sh` defaulting to all-in-one when piped; Docker installation when missing; the dashboard and API served on the domain through Caddy with automatic HTTPS; first access with the setup token; docs; tests.

Out of scope: a Docker-image distribution of Zefir; non-systemd hosts (Alpine/OpenRC); automatic firewall configuration; DNS providers' APIs (DNS-01, wildcard certificates); serving the dashboard on a path of an existing domain; agents on a separate CP host (the CP host must run Caddy, i.e. be all-in-one, to publish the dashboard).

## Design

### Commands the operator types

```bash
# Interactive (asks for the domain and the ACME email through /dev/tty):
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh | sudo sh

# Unattended (cloud-init, CI):
curl -fsSL https://github.com/LuiferEduardoo/zefir/releases/latest/download/install.sh \
  | sudo sh -s -- --domain zefir.example.com --acme-email ops@example.com

# Same with environment variables. They must be given to `sh` after `sudo`:
# sudo resets the environment, so `ZEFIR_DOMAIN=… curl … | sudo sh` loses them.
curl -fsSL …/install.sh | sudo ZEFIR_DOMAIN=zefir.example.com ZEFIR_ACME_EMAIL=ops@example.com sh

# A node joining an existing Control Plane (unchanged; the command the CP prints):
curl -fsSL https://zefir.example.com/install.sh | sudo ZEFIR_ENROLL_TOKEN=zfe_… sh -s -- --cp https://zefir.example.com:8444 --ca-sha256 …
```

The script ends with:

```text
Zefir is running.

  Dashboard:    https://zefir.example.com/
  Setup token:  Jq3…(43 characters)

Open the dashboard and paste the setup token to create the first administrator.
The token works once and changes if zefir-control restarts before you use it
(read it again with: sudo cat /var/lib/zefir/setup-token).
```

### Release (`.github/workflows/release.yml`)

Triggered by a pushed tag `v*` (plus `workflow_dispatch` that builds everything and publishes nothing, to rehearse).

1. **check**: the tag equals `v<workspace version>` and `DEFAULT_VERSION` in `deploy/install.sh` (already tested equal to the workspace version). Because the script attached to release `vX` defaults to `vX`, `releases/latest/download/install.sh` installs the latest release **without resolving a version through the GitHub API**; `--version`/`ZEFIR_VERSION` still pick another.
2. **web**: `npm ci && npm run check && npm run test && npm run build` in `web/`; upload `web/build` as a workflow artifact.
3. **build** (matrix `x86_64-unknown-linux-musl`, `aarch64-unknown-linux-musl`): download `web/build`, then `cargo build --release --locked --target <t> -p zefir-cli -p zefir-control -p zefir-agent` with `ZEFIR_REQUIRE_DASHBOARD=1` (below). Then:
   - `file` must report a static executable; each binary runs `--version` and prints the tag's version (on the matching runner architecture);
   - rename to `zefir-<v>-<t>`, `zefir-control-<v>-<t>`, `zefir-agent-<v>-<t>` (the names `install.sh` downloads).
4. **publish**: generate `SHA256SUMS` (`sha256sum` format) over the six binaries and `install.sh`; create the release as a **draft**, upload all assets, then publish it, so `latest/download/…` never points at a half-uploaded release. `permissions: contents: write` only in this job; third-party actions pinned by commit SHA.

**Toolchain for musl.** Recommended: native runners per architecture (`ubuntu-24.04` and `ubuntu-24.04-arm`) with `musl-tools` and `rustup target add <t>`; no cross C toolchain is needed for `aws-lc-sys`, `ring` and bundled SQLite, and `protoc-bin-vendored` runs natively. Fallback if the arm runner is unavailable: `cargo-zigbuild` on x86_64 for both targets (aws-lc-sys supports it, but its C build is the usual point of failure — must be proven in unit 2). `cross` (Docker images) is the last resort. In both cases the first task of unit 2 is to confirm that `aws-lc-sys` 0.48 builds for both musl targets without `cmake`/`bindgen`, or to add them.

**musl and performance.** musl's allocator is slower than glibc's under many threads. Zefir's load is modest, so the plan ships plain musl and records the alternative (a global allocator such as `mimalloc`) as an open decision rather than adding a dependency now.

**Dashboard guard.** A `build.rs` in `zefir-control` fails the build when `ZEFIR_REQUIRE_DASHBOARD=1` and `web/build/index.html` is missing. Local and CI builds stay unaffected (variable unset).

**Integrity.** `SHA256SUMS` stays the minimum and is what `install.sh` verifies. Signing is an open decision (below): GitHub artifact attestations (`actions/attest-build-provenance`, keyless, verified with `gh attestation verify`), cosign keyless, or minisign with an owner-held key (the only option `install.sh` itself could verify, but only where `minisign` is installed, which is rare). Whatever is chosen, `SHA256SUMS` from the same release only proves the files match each other, not who built them.

### `install.sh`

Stays POSIX `sh`, idempotent, `DESTDIR`/`--dry-run`-testable. Changes:

- **Truncation safety**: the whole body moves into a `main` function called on the last line, so a connection cut while piping cannot run half a script.
- **Target**: always `<arch>-unknown-linux-musl` (static binaries run on glibc and musl hosts); the libc probe is removed; `ZEFIR_TARGET` still overrides.
- **Mode selection**:

  | Invocation | Mode |
  |---|---|
  | `--cp` or `ZEFIR_ENROLL_TOKEN` given | agent (today's piped behaviour, unchanged) |
  | otherwise | **all-in-one** (new default, also when piped) |
  | `--mode agent` / `--mode all-in-one` | forced |

- **New options**: `--domain` / `ZEFIR_DOMAIN`, `--acme-email` / `ZEFIR_ACME_EMAIL`, `--no-domain` (keeps today's loopback-only install, explicitly), `--install-docker` / `--no-install-docker` / `ZEFIR_INSTALL_DOCKER=auto|1|0`, `--mode`, `--migrate` (passed through; default `none`, the one-liner never migrates unless asked).
- **Interactivity**: today `[ -t 0 ]` decides. New rule (Coolify-style): when stdin is not a terminal but `/dev/tty` can be opened, the hand-over runs `zefir install … </dev/tty`, so `curl | sudo sh` still gets the TUI, which already asks for the domain and email. `ZEFIR_INTERACTIVE=0` forces the batch path.
- **No domain, no terminal**: fail before changing anything: `the domain is missing: pass --domain zefir.example.com (or ZEFIR_DOMAIN), or --no-domain to keep the dashboard on 127.0.0.1:8443`. (Open decision.)
- **Docker**: when `docker` is missing and `ZEFIR_INSTALL_DOCKER` is `auto` (default) or `1`, install it before downloading the binaries, then `systemctl enable --now docker` and check `docker info`. Method is an open decision (recommended: Docker's `get.docker.com` script for the supported distributions, which installs Docker CE and the Compose plugin; distro packages as fallback). `--no-install-docker` keeps today's error.
- **Distribution check**: read `/etc/os-release`; supported (tested) distributions proceed, others print a warning and continue only with `--force-unsupported` (list is an open decision). systemd and root stay hard requirements.
- **All-in-one hand-over**: download and verify `zefir`, `zefir-control`, `zefir-agent`, then `exec zefir install --mode all-in-one --domain … --acme-email … --yes` (batch) or the TUI with the same values pre-filled. Agent mode keeps both paths it has today.

### Serving the dashboard and API on the domain

**Listener.** The Control Plane gains a second, proxy-only listener on a **Unix socket** in a directory mounted into the Caddy container:

```toml
[proxy]
socket = "/run/zefir/caddy/control/http.sock"   # Caddy dials unix//run/zefir/control/http.sock
```

- Why a Unix socket: reachable by Caddy only (the directory is mounted into `zefir-caddy` and nowhere else), not by app containers on `zefir-edge`, no gateway-address binding, no dependency on the bridge existing before `zefir-control` starts, no `allow_plain_http`. The loopback `127.0.0.1:8443` listener stays for the CLI and SSH tunnels.
- The directory `/run/zefir/caddy/control` must exist after a reboot (`/run` is a tmpfs) and be writable by the `zefir` user: `RuntimeDirectory=zefir zefir/caddy/control` in the unit, or a `tmpfiles.d` entry. Which one works with the Caddy bind mount and ownership of the intermediate directory is checked in unit 4.
- **Client address**: on this listener only, the client IP comes from the last `X-Forwarded-For` entry, which Caddy's `reverse_proxy` sets from the TCP peer (Caddy ignores incoming `X-Forwarded-*` from clients unless `trusted_proxies` is configured — to be confirmed against the pinned Caddy version and pinned by an integration test). On `127.0.0.1:8443` the header is never trusted. The login throttle, enrollment throttle and audit log then see real client addresses.
- Same router as the loopback listener; `/healthz`, webhooks and `/install.sh` are therefore public on the domain (intended: CI webhooks and node installs need them).

**Route.** The route belongs to the Control Plane, not to a one-shot installer step, so it survives Caddy restarts and config resets:

- New setting `[dashboard] publish = true` (default `false`, so existing installs do not change). Its host is the host of `auth.public_url` (one source of truth; `publish` without an `https://` `public_url` is a configuration error).
- At start and on every reconcile tick of the embedded agent, the Control Plane upserts the route `@id = "zefir-dashboard"` (outside the `zefir-svc-` prefix) with `match: host [<domain>]`, a `headers` handler adding `Strict-Transport-Security: max-age=31536000` and `reverse_proxy` to `unix//run/zefir/control/http.sock`. It generalizes `set_fallback` (a `HostRoute` helper in the Caddy adapter) instead of adding a new port to the domain, because only the composition layer uses it.
- A service domain equal to the dashboard domain is refused (`409`) by the catalog, and so is the reverse at configuration load (startup error listing the service).
- SSE (`EventSource` for live events and logs) goes through Caddy, which flushes `text/event-stream` immediately; covered by the integration test.

**Certificates.** Caddy's automatic HTTPS issues a Let's Encrypt certificate for the route's host with `caddy.acme_email` (the current `TlsIssuer::Acme`). Nothing else exposes the Caddy Admin API or the Docker socket.

**DNS preflight** (in `zefir install`, all-in-one with a domain): resolve A and AAAA records of the domain.

| Result | Behaviour |
|---|---|
| No record | Fail: "zefir.example.com does not resolve: create an A record pointing to this server, then run the installer again", unless `--skip-dns-check`. |
| Records, one matches a local interface address | Pass. |
| Records, none match | Warn ("this server may be behind NAT, or DNS points elsewhere") and continue: cloud hosts with 1:1 NAT (e.g. EC2) never see their public IP on an interface. |
| AAAA present but the host has no global IPv6 | Warn: Let's Encrypt prefers IPv6 and validation will likely fail. |

No third-party "what is my IP" service is called (privacy; also not reliable).

**After start.** `zefir install` waits (bounded, ~90 s each, with progress) for:

1. `http://127.0.0.1:8443/healthz`;
2. the setup token file (below);
3. `https://<domain>/healthz` **resolved to 127.0.0.1** (reqwest's `resolve` override, the equivalent of `curl --resolve`), so a valid certificate is detected without depending on hairpin NAT.

If step 3 times out, the banner still prints the URL and token, plus: the certificate is not issued yet, Caddy keeps retrying, the usual causes (DNS, ports 80/443 closed in a cloud firewall), how to check (`docker logs zefir-caddy`) and the SSH-tunnel fallback. Let's Encrypt limits failed validations (5 per hour per account and hostname): the installer never retries issuance itself.

### First access

- While no user exists, the Control Plane also writes the setup token to `<data_dir>/setup-token` (mode `0600`, owner `zefir`, atomic write), and deletes it when the first user is created or the process starts with a user present. It stops logging the token value: the log line says where to read it. The journal is readable by `adm`/`systemd-journal` members, the file only by root and `zefir`.
- The installer prints the token from that file. The admin is created in the browser at `https://<domain>/`; the CLI path (`zefir-control user create`) stays documented.
- **Exposure window**: from the first start until the admin is created, the setup page is public, but useless without the 256-bit token. The token is printed to the operator's terminal (and to cloud-init's output log when run there, which is root/`adm`-readable). A restart replaces it.

### Security review

| Topic | Today | With this plan |
|---|---|---|
| API exposure | Loopback only | Public through Caddy on the domain over HTTPS (HTTP redirects to HTTPS). App containers on `zefir-edge` still cannot reach it (Unix socket). |
| Login brute force | Throttle per user and per TCP peer | Same throttle, real client IP from Caddy's `X-Forwarded-For` on the proxy listener only. A per-user lock can still be triggered by anyone knowing the username (delays up to 15 min): documented; choose a non-obvious admin name. No global API rate limit (unchanged, listed in `security.md`). |
| Cookies | `Secure`, `__Host-`, origin check | Unchanged; `auth.public_url` written by the installer makes the origin check exact. HSTS added by the Caddy route. |
| Setup token | Logged | File `0600`, not logged; public setup endpoint needs it. |
| Public paths | n/a | `/healthz`, `/install.sh`, webhooks (HMAC + nonce), `auth/status`, `auth/setup`, `auth/login`, static dashboard files. Documented. |
| gRPC `:8444` | Opened `0.0.0.0` when `--domain` is given | Unchanged by default: mTLS with the internal CA, enrollment throttled. Whether a domain should open it without an explicit `--fleet` is an open decision. |
| Caddy Admin API socket | `0666` in a `0755` directory: any local user | Directory `/run/zefir/caddy` becomes `0750 root:zefir` (the socket stays reachable for the `zefir` user and Caddy's root inside the container). Fixed in this plan. |
| Docker socket | Not exposed | Unchanged. |
| Release integrity | Not published | `SHA256SUMS`; signing per the open decision. |
| Caddy image | `caddy:2` floating | Pin a minor version (`caddy:2.x`), bumped with releases; Caddy behaviour the proxy listener relies on (`X-Forwarded-For`, SSE flushing) is tested against that version. |

## Delivery

Each line is one atomic commit that builds with `CARGO_BUILD_JOBS=4` and passes fmt, clippy and tests. Docs ship with the code they describe.

Done units are marked ✅.

**P1 — Releases**
1. ✅ `build(control)`: `build.rs` failing without `web/build/index.html` when `ZEFIR_REQUIRE_DASHBOARD=1`. Tests: none in Rust (build script); exercised by the release workflow and a CI step that builds with the variable after `npm run build`. Docs: `development.md` (release builds).
2. ✅ `ci(release)`: `.github/workflows/release.yml` (check, web, musl matrix, draft-then-publish, `workflow_dispatch` rehearsal); `Cargo.toml` release profile untouched unless the musl build needs it. Verified by a rehearsal run producing all assets. Docs: `development.md` (cutting a release), `installation.md#release-assets`.
3. ✅ `feat(deploy)`: `install.sh` always downloads the `-musl` target; truncation-safe `main`. Tests: `install_script.rs` (asset name on a glibc-looking host, `ZEFIR_TARGET` override). Docs: `installation.md`, `multi-server.md#install-script`.

**P2 — Control Plane on the domain**
4. ✅ `feat(control)`: proxy-only Unix-socket listener (`[proxy] socket`, `ZEFIR_PROXY_SOCKET`), client IP from `X-Forwarded-For` only there; unit/`RuntimeDirectory` for the socket directory. Tests: config parsing/validation; router over a `tokio` `UnixListener` (login throttle keyed by the forwarded IP; header ignored on the TCP listener; stale socket file replaced; socket mode). Docs: `configuration.md`, `security.md#transport`.
5. ✅ `feat(control)`: `[dashboard] publish`, the `zefir-dashboard` route upserted at start and on reconcile (HSTS, unix dial), service-domain collision refused. Tests: config errors (`publish` without https `public_url`); route JSON in the Caddy adapter; collision `409`; fake gateway sees the route re-asserted after a simulated config reset; Docker integration test (`#[ignore]`, `zefir-test-` Caddy with the internal issuer) serving the dashboard and an SSE stream through Caddy, and checking that a Caddy restart is healed. Docs: `dashboard.md`, `networking.md`, `configuration.md`.
6. ✅ `feat(control)`: setup token written to `<data_dir>/setup-token` (`0600`), removed after setup, no longer logged. Tests: file lifecycle (created without users, replaced on restart, removed after `setup`, absent when a user exists), log line has no token. Docs: `dashboard.md#signing-in`, `security.md#users-and-sessions`.
7. ✅ `fix(cli)`: `/run/zefir/caddy` created `0750 root:zefir`; Caddy image pinned. Tests: `steps.rs` plan assertions. Docs: `security.md#caddy-admin-api`.

**P3 — Installer**
8. ✅ `feat(cli)`: all-in-one with a domain writes `[auth] public_url`, `[proxy] socket`, `[dashboard] publish = true`; `--no-domain`; DNS preflight check (pure classification over resolved addresses and local interfaces, behind a `Resolver` seam); post-start waits (health, setup token, certificate via local resolve) and the final banner; TUI shows the same banner. Tests: options validation, `control_config` golden files (with and without domain), DNS classification table, wait loop with fakes and a manual clock, banner text, TUI `TestBackend` snapshot. Docs: `installation.md`.
9. ✅ `feat(deploy)`: `install.sh` mode selection, `--domain`/`--acme-email`/env, `/dev/tty` hand-over, headless no-domain failure, `/etc/os-release` check, Docker installation (`--install-docker`/`--no-install-docker`). Tests (`install_script.rs`, under `dash`, `DESTDIR`, stub `docker`/`systemctl`/`curl` on `PATH`): piped with no options and no tty fails with the domain message; piped with `--domain` execs `zefir install --mode all-in-one … --yes`; `--cp` keeps agent mode; env variables equal flags; Docker missing → the install method is called (stub) or refused with `--no-install-docker`; unsupported distribution warns/refuses; truncated script does nothing. Docs: `installation.md`, README.

**P4 — Validation and docs**
10. ✅ `ci`: a job that runs `install.sh` inside `debian:12` and `ubuntu:24.04` containers against a `file://` release built in the job, with `DESTDIR` and `--dry-run` (distro detection, Docker-install decision, downloads, checksum failure). A full systemd + Docker-in-Docker run is not attempted in CI.
11. ✅ `docs`: README quick start becomes the one-liner; `installation.md` (one-liner, unattended, environment and `sudo`, DNS and firewall prerequisites, first access, troubleshooting certificates, uninstall section updated for the socket directory and the setup-token file), `security.md` (public paths, proxy listener, setup token, HSTS, threats), `dashboard.md` (access on the domain), `configuration.md` (`[proxy]`, `[dashboard]`), `networking.md` (the dashboard route), `multi-server.md` (enroll commands now use the domain); plan 0002 follow-ups #120 and #151 marked resolved by this plan.
12. Manual VM checklist ([below](#manual-vm-checklist)) run before the first public release; results recorded here as deviations if anything differs. **Checklist written; not run yet** (it needs VMs, a domain and the first release rehearsal, which only the owner can provide).

## Verification

- **Static checks**: `shellcheck -s sh deploy/install.sh` (CI, unchanged), `dash -n`.
- **Script tests**: `install_script.rs` matrix above; the CP still serves the same script.
- **Rust**: unit tests per unit; Docker integration tests (`#[ignore]`, `zefir-test-` names, `dev.zefir.test=true`) for the Caddy route, SSE and restart healing with the internal issuer (no ACME in CI).
- **Release rehearsal**: `workflow_dispatch` run producing both targets; the job checks static linking, `--version`, embedded `index.html`, `SHA256SUMS`.
- **Manual (VMs, Ubuntu 24.04 and Debian 12, x86_64 and one aarch64)**: fresh VM with DNS → `curl … | sudo sh` interactive and unattended; certificate issued; banner token creates the admin; reboot → dashboard back; `docker restart zefir-caddy` → route back; DNS missing → clean failure; Docker absent → installed; re-run → idempotent; enroll a second VM with the printed command; uninstall per docs.

## Manual VM checklist

Run before the first public release, on fresh VMs (Ubuntu 24.04 x86_64, Debian 12 x86_64, and one aarch64, for example Ubuntu 24.04 on an ARM cloud instance), each with a public IPv4 address, ports 80/443 open in the provider's firewall, and a test domain per VM. Record anything that differs as a deviation.

**Release first**

- [ ] `workflow_dispatch` run of `release.yml` (the rehearsal): every job green; the `ubuntu-24.04-arm` runner is available to this repository (it is for public repositories; a private one needs a paid larger runner, otherwise fall back to `cargo-zigbuild` as the plan says); the aarch64 musl build of `aws-lc-sys` succeeds; the artifact holds six binaries, `install.sh` and `SHA256SUMS`; `file` says static; `--version` matches.
- [ ] Tag `v0.1.0`: the release is published (not left as a draft), `releases/latest/download/install.sh` answers, `gh attestation verify` passes for one binary.

**Install**

- [ ] Unattended: `curl -fsSL …/releases/latest/download/install.sh | sudo sh -s -- --domain <d> --acme-email <e>` on a VM without Docker: the distribution line says "supported", Docker is installed (`get.docker.com`), the DNS check passes, the banner prints `https://<d>/` and a token, and the certificate check passes (no "not issued yet" paragraph).
- [ ] Interactive through a pipe: `curl … | sudo sh` (no flags) opens the TUI on the terminal (`/dev/tty`), the configuration screen refuses an empty domain, and after quitting the banner is printed again in the shell.
- [ ] Environment form: `curl … | sudo ZEFIR_DOMAIN=<d> ZEFIR_ACME_EMAIL=<e> sh` behaves like the flags; `ZEFIR_DOMAIN=<d> curl … | sudo sh` (variable before `sudo`) falls back to asking (or fails without a terminal).
- [ ] Headless without a domain (`ssh -T host 'curl … | sudo sh'`): fails before changing anything, printing the command with `--domain`.
- [ ] DNS not pointing to the VM (a domain with no record): fails with "does not resolve" and changes nothing; a record pointing elsewhere warns and continues, then the banner says the certificate is not issued and how to check (`docker logs zefir-caddy`).
- [ ] The setup token from the banner creates the first administrator in the browser; `/var/lib/zefir/setup-token` is gone afterwards; a re-run says an administrator exists.
- [ ] HSTS header present on `https://<d>/`; `http://<d>/` redirects to HTTPS; `/healthz`, `/install.sh` public; `/api/v1/projects` answers `401` without a session.
- [ ] Login throttling sees the real client address (two clients, one locked, the other not; audit log addresses are the clients', not Caddy's).
- [ ] Re-run of the same command: idempotent (units "up to date", config kept, Caddy kept, no new token while an administrator exists).

**Restarts**

- [ ] `docker restart zefir-caddy`: the dashboard and a deployed service answer again within seconds (`--resume`), without waiting for the 15 s re-assertion.
- [ ] Reboot: `/run/zefir` (`0750 zefir:zefir`), `/run/zefir/caddy` (`0750 root:zefir`) and `/run/zefir/caddy/control` exist with those modes **before** Docker restarts `zefir-caddy` (tmpfiles.d), the Admin API socket is not reachable by another local user, the proxy socket is recreated by `zefir-control`, and the dashboard and services answer.
- [ ] Upgrade from a pre-0004 install (a `zefir-caddy` running `caddy:2` without `--resume` and one deployed service): `zefir install` pulls `caddy:2.11`, recreates the container, and the service's route survives (from the autosaved configuration); a `docker restart zefir-caddy` afterwards keeps it.

**Fleet and removal**

- [ ] Enroll a second VM with the command printed by `zefir nodes token create` (`curl https://<d>/install.sh | … --cp https://<d>:8444 …`): agent mode, enrolled, `zefir nodes list` shows it.
- [ ] Tier 2: Rocky Linux 9 without Docker: Docker installed from Docker's CentOS repository, install completes.
- [ ] Uninstall per `installation.md#uninstall`: nothing of Zefir is left but Docker and the volumes.

## Risks

- **Static musl build of `aws-lc-sys`.** The most likely build blocker; mitigated by native runners and an early rehearsal. Fallback `cargo-zigbuild`, then `cross`.
- **musl allocator performance** under many tokio threads (see open decisions).
- **Piping remote scripts.** `curl | sudo sh` trusts GitHub and TLS; the Docker install adds a second remote script. Truncation safety and checksums reduce but do not remove that trust; signing is open.
- **Let's Encrypt failures**: DNS not yet propagated, AAAA without IPv6, cloud firewalls closing 80/443, rate limits. The installer reports and never loops on issuance.
- **Caddy restarts losing routes.** If `caddy run` starts empty after a restart, the CP-owned re-assertion is the fix; until the reconcile tick, the dashboard (and services) answer nothing. The integration test measures the gap; `--resume` is an alternative worth evaluating in unit 5.
- **Port 8444 and Docker-published ports bypass `ufw`.** Documented; the installer does not touch firewalls.
- **`sudo` and environment variables.** Documented forms only; the error message names `--domain`.
- **`/dev/tty` hand-over** in unusual terminals (no tty under some CI runners, `ssh -T`): falls back to the batch path, which needs `--domain`.
- **One domain for dashboard, API and gRPC.** A service can never use it (refused), which is by design.
- **`rust-toolchain.toml` tracks `stable`**: releases are not bit-for-bit reproducible across time; pinning the toolchain for releases is a cheap follow-up.

## Deviations

Recorded while implementing.

| # | Plan | Implemented | Why |
|---|---|---|---|
| 1 | Unit 2: four jobs (check, web, build, publish). | Five: an `assemble` job (always runs) adds `install.sh`, writes and checks `SHA256SUMS` and keeps the whole release as a workflow artifact; `publish` (tags only) attests, drafts and publishes it. | A `workflow_dispatch` rehearsal then produces exactly the assets a tag would publish, including `SHA256SUMS`. |
| 2 | Unit 2: "verified by a rehearsal run producing all assets". | Not run yet: the workflow was checked statically with `actionlint` 1.7.12 (shellcheck included). The first `workflow_dispatch` run is the rehearsal, and the musl build of `aws-lc-sys` is proven there. | GitHub Actions cannot run locally. |
| 3 | Unit 5: the route is upserted "on every reconcile tick of the embedded agent". | The Control Plane runs its own loop (`edge::DashboardRoute`, every 15 s, also without `--with-agent`): one `GET /id/zefir-dashboard` per tick, nothing sent when the route is as wanted, `PATCH` when it differs, bootstrap then `POST` when it is missing. | The agent has no periodic reconcile tick to hook into; comparing first avoids a Caddy reload every tick (checked against the real Caddy in the integration test). |
| 4 | Unit 5: the route dials `unix//run/zefir/control/http.sock`. | Same default, configurable as `dashboard.upstream`; `dashboard.publish` also requires `[proxy] socket` and refuses an IP or a port other than 443 in `auth.public_url`. | The dial path is Caddy's view of the mount, which the Control Plane cannot derive from its own paths. |
| 5 | Unit 5: integration test with the dashboard and "an SSE stream". | The real router is served with two test probes merged in (`/test/client`, `/test/events`): the SSE probe sends one event and stays open, which isolates Caddy's flushing from authentication. | `/api/v1/events` needs a session or token; the property under test is Caddy's buffering. |
| 6 | Unit 6: the file is removed "when the first user is created or the process starts with a user present". | Also when `zefir-control user create` runs while the server is up (it removes the file through the same `SetupTokenSink`); the token itself is never logged, and the tests run the real binary to check its log. | The command-line path creates the first user in another process; without it the file would outlive the setup until the next restart. |
| 7 | Unit 7: `/run/zefir/caddy` created `0750 root:zefir`. | Also `/etc/tmpfiles.d/zefir.conf` (`/run/zefir` `0750 zefir:zefir`, `/run/zefir/caddy` `0750 root:zefir`, and `/run/zefir/caddy/control` on all-in-one), compared like the units. The socket keeps mode `0666`: the directory is the gate. | `/run` is a tmpfs: at boot Docker restarts `zefir-caddy` before Zefir's service and creates a missing bind-mount source as `root` `0755`, which would reopen the socket to every local user. The socket is created by root inside the container, so `0660` would lock the `zefir` user out (the manual command in `networking.md` said `0660`; fixed). |
| 8 | Unit 7: "Caddy image pinned". | `caddy:2.11` (2.11.9 at the time), also for `test_support::CADDY` (a test keeps them equal), and `caddy run --resume`. | `--resume` restarts Caddy from the configuration it autosaved in the `zefir-caddy-config` volume (checked by hand against 2.11.9: a route survives `docker restart`; `admin` stays from `CADDY_ADMIN`). Without it, service routes are lost on every Caddy restart (see the follow-ups). An existing `zefir-caddy` container is kept by the installer, so existing installs keep the floating tag and no `--resume` until it is recreated (see row 9). |
| 9 | Not planned: an existing `zefir-caddy` is kept. | `zefir install` recreates an outdated `zefir-caddy` (image other than `caddy:2.11`, or no `--resume`) when it is running and labeled `dev.zefir.infra=caddy`: `docker pull caddy:2.11`, then `docker rm --force zefir-caddy`, then the usual `docker run`. A stopped or unlabeled one is kept with a note. | The old container already mounted `zefir-caddy-config`, where Caddy autosaves every configuration change (Zefir never disables `persist`), so the new container resumes every route, services included; pulling first means a failed download leaves the old container running. Without it, pre-0004 installs would keep losing service routes on every Caddy restart (follow-up below). |
| 10 | Unit 8: DNS preflight "behind a `Resolver` seam". | `HostProbe::resolve` on the installer's existing read-only port; `dns::classify` is the pure classification. Batch: a `dns` line among the checks (a failure blocks like any check). TUI: resolved with the migration preflight when the summary opens; Enter is refused while the domain does not resolve. A dry run only warns. | One fake per test instead of two; the domain is only known after the configuration screen, where the summary's async preflight already lives. |
| 11 | Unit 8: post-start waits "with fakes and a manual clock". | `ready::ReadyProbe` (health, `GET /api/v1/auth/status`, the token file, the certificate) carries its own clock (`now`, `sleep`). Health not answering within 90 s ends `zefir install` with an error (exit status 1, the installation stays); a missing token or certificate only changes the message. A re-run with an administrator skips the token. The TUI prints the final message again after closing, since the alternate screen is cleared. | The token must stay readable after the interface closes; a Control Plane that never starts must fail unattended runs. |
| 12 | Unit 8: "`control_config` golden files". | Golden files in `crates/zefir-cli/tests/golden/`, also loaded by a `zefir-control` config test (`Config::from_toml`, `validate`, `dashboard_host`). An existing `zefir.toml` is kept: the summary then lists the settings that publish the dashboard. | Proves that the file the installer writes is accepted by the Control Plane and publishes the dashboard, without a crate dependency. |
| 13 | Unit 9: other distributions "continue only with `--force-unsupported`". | Approved decision 5: any distribution outside tiers 1 and 2 gets a warning and the installation continues; no `--force-unsupported` flag. | The decision supersedes the draft. |
| 14 | Unit 9: Docker through `get.docker.com`, distro packages as fallback. | `get.docker.com` for `ubuntu`, `debian`, `raspbian`, `fedora`; `dnf` with Docker's own repository for `centos`, `rocky`, `almalinux` (CentOS repository) and `rhel`; any other ID fails with the documentation link. No distro packages (`docker.io`). `--install-docker`, `--no-install-docker`, `ZEFIR_INSTALL_DOCKER=auto\|1\|0` (`auto` and `1` behave the same). | Docker documents its repositories, not the convenience script, for the RHEL family (tier 2); distro packages would give different Docker versions per distribution. |
| 15 | Unit 9: `/dev/tty` hand-over "when stdin is not a terminal". | All-in-one uses the terminal interface only when no domain is given (`--domain`/`ZEFIR_DOMAIN` or `--no-domain` mean unattended, also on a terminal); the agent path keeps today's `[ -t 0 ]` rule. `--skip-dns-check` is passed through too. Two test seams: `ZEFIR_OS_RELEASE` and `ZEFIR_TTY` (the terminal device). An all-in-one install unsets `ZEFIR_ENROLL_TOKEN` before the hand-over. | A domain on the command line is the unattended form of the plan's own examples; the seams make the distribution and "no terminal" cases deterministic in CI, where `/dev/tty` cannot be opened. The real `/dev/tty` path is on the manual checklist. |
| 16 | Unit 10: "against a `file://` release built in the job". | `.github/scripts/install-smoke.sh` builds a fake release (shell scripts and their `SHA256SUMS`) in the container; the job `install-smoke` runs it in `debian:12` and `ubuntu:24.04` with `docker run` on the runner. Also checked: the environment-variable form, the headless failure, the agent path without printing the token, and that no `curl` is needed for a `file://` mirror. Run locally in both images before committing. | Building the real binaries for a smoke test of a shell script would cost a full release build per run; the real binaries are exercised by the release rehearsal. |
| 17 | Follow-up "service routes are not re-asserted by the agent": left out. | Fixed after the plan: `zefir_agent::routes::RouteKeeper`, spawned by `NodeRuntime::spawn` (embedded and remote agents), checks the service routes at start and every 15 s with one `GET` of the managed routes (`ProxyGateway::list_routes`, new) and writes only what the domain's `routing::plan_route_repairs` finds missing or different, with the same expected route as `ServiceManager::sync_route` (live colour, `503` when stopped, shed or never deployed, none when internal). Services being deployed are skipped; repairs run under a route write lock and only if no route write or deployment touched the service since the check began. Routes outside `zefir-svc-` and managed routes of unknown services are never touched. | Lost Caddy configuration (deleted volume, `POST /load`, `docker rm`) no longer leaves services unrouted until a redeploy; it mirrors the Control Plane's dashboard route keeper. See `docs/networking.md#route-keeper`. |
| 18 | Not planned: a Caddy that cannot start. | `zefir install` stops before changing anything when Caddy cannot be started: no `zefir-caddy` exists and port 80 or 443 is held by anything but Zefir, unless nginx holds it and the selected migration (at least one container) makes nginx hand it over (`steps::edge_blocker`, checked in batch mode, dry run included, and before the TUI summary). The message names each holder and the ways out (free the ports, or `--migrate`). The `port 80/443` check stays a warning for nginx, since the migration is chosen after it. | Seen on a v0.1.0 VPS: nginx held 80/443, no migration was chosen, the installer only noted "Caddy is not started" and wrote a `zefir.toml` that publishes the dashboard through Caddy, so `zefir-control` crash-looped on "cannot reach the Caddy Admin API". Neither the Control Plane nor an agent runs without Caddy. |
| 19 | Not planned: the agent failed fast when the Caddy Admin API did not answer. | `NodeRuntime::build` waits for it (`node::bootstrap_proxy`): only `ProxyError::Unavailable` is retried, with a warning per attempt and a wait doubling from 1 s up to 30 s, without an attempt limit; any other error still ends the startup. Embedded and remote agents alike. No cancellation token: the wait happens before the binaries install their signal handlers, so `SIGTERM` keeps its default action. Tested with a mocked gateway on paused time. | Docker restarts `zefir-caddy` independently of systemd (boot ordering, a container restart), and exiting only made systemd restart the service every 5 s with an error each time; waiting in-process gives one clear, periodic warning and starts as soon as Caddy is back. It does not hide a Caddy that was never started: the installer now refuses that case (row 18), and the warning names the container to check. |

## Follow-ups found while implementing

- ~~**Service routes are not re-asserted by the agent.**~~ **Fixed after this plan** (deviation 17): every agent runs a route keeper that puts back the service routes Caddy lost. Original note: the agent bootstraps Caddy only when it starts and never re-runs `ProxyGateway::reconcile`. With `--resume` (unit 7) and the recreation of outdated containers (deviation 9) routes survive Caddy restarts; they are still lost if the `zefir-caddy-config` volume is deleted, until each service is redeployed. A periodic re-assertion must derive the desired routes from the agent's instances, maintenance and shedding state (a shed or maintenance service has a different route).
- **The release workflow has not run yet.** The first `workflow_dispatch` rehearsal must prove the aarch64 musl build (the x86_64 C dependencies, `aws-lc-sys` 0.48 and the bundled SQLite, were built locally with Ubuntu 24.04's `musl-tools` and no `cmake`/`bindgen`).

- **The enrollment command has no `sudo`.** The command a Control Plane prints (`curl … | ZEFIR_ENROLL_TOKEN=… sh -s -- --cp …`) must run in a root shell; with `sudo`, the variable must follow it (`| sudo ZEFIR_ENROLL_TOKEN=… sh`). Printing the `sudo` form is a small change in `app/enroll.rs` and its tests, left out of this plan.
- **The interactive path through `/dev/tty` is not covered by CI** (runners have no terminal; the tests stand in `/dev/null` through `ZEFIR_TTY`). It is on the manual checklist.

## Approved decisions

Approved by the owner on 2026-12-22:

1. **Signing**: GitHub artifact attestations (`actions/attest-build-provenance`) plus `SHA256SUMS`.
2. **No domain**: piped without a terminal and without `--domain`, the installer fails with the exact command to run; `--no-domain` exists for an explicit loopback-only install.
3. **Domain required**: the interactive installer requires a domain for all-in-one (no empty domain).
4. **Docker auto-install**: on by default, with an opt-out (`--no-install-docker`).
5. **Supported distributions**: tier 1 Ubuntu 22.04/24.04 and Debian 12/13, tier 2 Rocky/Alma 9 and Fedora; others are warned.
6. **gRPC `:8444`**: today's behaviour is kept: it opens when a domain is set.
7. **First admin**: the setup token, used in the browser.
8. **Allocator**: musl's default allocator, no new dependency.
9. **`install.sh` copies**: the Control Plane's embedded copy and the GitHub release copy differ only in the version.

## Open decisions for the owner (as drafted)

1. **Signing**: `SHA256SUMS` only (minimum), GitHub artifact attestations (recommended: keyless, no key to guard, verifiable with `gh`), cosign keyless, or minisign with an owner-held key (the only one `install.sh` could verify itself, if minisign is present)?
2. **No domain**: when piped without a terminal and without `--domain`, fail with the command to run (recommended), or install loopback-only like today and print the SSH-tunnel instructions? Should `--no-domain` exist at all?
3. **Domain required?** Should the interactive installer accept an empty domain (loopback-only) or insist on one?
4. **Docker auto-install**: default on (Coolify-like, recommended) or off? Method: `get.docker.com` (Docker CE, current, but an unversioned remote script) or distro packages (`docker.io`, older but signed by the distro)?
5. **Supported distributions**: tier 1 (tested) Ubuntu 22.04/24.04 and Debian 12/13; tier 2 (best effort) Rocky/Alma 9 and Fedora? Others refused or warned?
6. **gRPC `:8444` on all-in-one**: open it whenever a domain is set (today) or only with an explicit `--fleet` flag, since most one-line installs are single-server?
7. **First admin**: setup token in the browser (recommended, per the owner's flow) or have the installer create `admin` with a random password printed once?
8. **Allocator**: ship musl's default allocator, or add `mimalloc` to the three binaries?
9. **Release cadence for `install.sh`**: the Control Plane keeps serving its embedded copy (pinned to its version, for agents) while GitHub serves the latest; confirm that the two copies may differ in defaults only by version.

# 0007 — Self-update

**Status: APPROVED (2026-12-23) by the owner ("Zefir updates itself when a new release is published, like Coolify"). Units 1–10 implemented. Not run on a real systemd host or against a real release yet (see Verification).**

## Context

Today an operator upgrades Zefir by running `install.sh` again (`docs/installation.md`). The owner wants Zefir to notice a new release, show it in the dashboard, and install it on its own when allowed, on every node of the fleet.

What exists (read on 2026-12-23, commit `1af1880`):

- **Releases** (`.github/workflows/release.yml`): a tag `v<version>` publishes six static musl binaries named `<name>-<version>-<arch>-unknown-linux-musl` (`zefir`, `zefir-control`, `zefir-agent`; `x86_64` and `aarch64`), `install.sh` and `SHA256SUMS` (`sha256sum` format, every asset), each attested with `actions/attest-build-provenance` (keyless Sigstore, verifiable with `gh attestation verify`). The release is created as a draft and published with `--latest` once every asset is uploaded, so `releases/latest` never points at a half-uploaded release. Every binary prints `<name> <version>` for `--version`.
- **`deploy/install.sh`** downloads `SHA256SUMS` and each asset over HTTPS (`curl --proto '=https' --tlsv1.2`) from `https://github.com/LuiferEduardoo/zefir/releases/download/v<version>/`, refuses a missing or mismatching checksum before anything changes, and installs each binary atomically (`cp` to `<dest>.zefir-new`, `chmod`, `mv -f`). All-in-one installs all three binaries and hands over to `zefir install`; a piped agent install installs `zefir-agent` only and writes its unit itself (kept identical to `deploy/systemd/zefir-agent.service` by a test).
- **Units** (`deploy/systemd/zefir-{control,agent}.service`): `User=zefir`, `NoNewPrivileges=yes`, `ProtectSystem=strict`, `ReadWritePaths=/var/lib/zefir /run/zefir`, `CapabilityBoundingSet=` (empty). The service **cannot** write `/usr/local/bin`, cannot gain privileges and cannot restart itself through `systemctl` (no polkit rule, no capability). `StateDirectory=zefir` always creates `/var/lib/zefir`, writable by the service whatever `data_dir` says. `zefir-control` has `TimeoutStopSec=5min`: running deployments finish before it stops.
- **`zefir install`** (`crates/zefir-cli/src/install/`) plans idempotent steps (`steps::plan_steps`): directories, unit files compared by content (`HostFacts::units`), `daemon-reload`, `enable`, `restart`. Unit files come from `deploy/systemd/` through `include_str!` (`paths.rs`).
- **The fleet** (`crates/zefir-control/src/fleet/`): an agent opens one mutually authenticated `Connect` stream; `Hello.agent_version` is recorded in `nodes.agent_version`; agents of another **major** version are refused (`FAILED_PRECONDITION`). Commands (`Command.kind`, a `oneof`) are applied at most once by id. An agent that receives a `oneof` value it does not know logs "ignoring an invalid message" and never answers (`remote/session/mod.rs::dispatch`): a new command must only be sent to agents known to understand it.
- **Containers survive restarts of Zefir.** Service containers are Docker's, not children of `zefir-control`/`zefir-agent`. When an agent starts, the route keeper (`zefir_agent::routes::RouteKeeper`) only writes routes that differ from what each service should have (one `GET`, no container operation), crash detection only reads Docker events, and recovery (`Deployer::recover`, `remote::recover_interrupted`) only touches deployments the restart interrupted. The shedding state survives restarts without restarting anything (`shedding/tests.rs::state_survives_a_restart_without_restarting_anything`).
- **Plan 0004 approved decision 1**: releases are signed with GitHub artifact attestations plus `SHA256SUMS`.

### Scope

In scope: release detection on the Control Plane, update settings (mode and maintenance window) in `cp.db`, an API, a CLI (`zefir update`), the dashboard (banner and Settings → Updates), a privileged updater (systemd path + oneshot units) that downloads, verifies, installs, restarts, health-checks and rolls back, fleet-wide agent updates one node at a time, installer support, docs and tests.

Out of scope: downgrades (never), prereleases, major-version upgrades without the operator (shown, never applied automatically), mirrors other than a URL override for tests, non-systemd hosts, updating Caddy or Docker.

## Design

### Overview

```text
             GitHub Releases API (every 6 h, or "Check now")
                              │
   zefir-control ─ decides (mode, window, idle) ─ writes /var/lib/zefir/update/request ("0.3.0\n")
       │                                                    │ PathExists
       │                                      zefir-updater.path → zefir-updater.service (root, oneshot)
       │                                           re-downloads + verifies SHA256SUMS over HTTPS,
       │                                           installs atomically (keeps *.previous), restarts,
       │                                           waits for health, rolls back on failure,
       │                                           writes /var/lib/zefir-updater/status.json
       ▼
   restarted zefir-control reads status.json → audit → updates agents one node at a time
       │ UpdateAgent{version} over the mTLS stream
       ▼
   zefir-agent writes its own request file → its node's zefir-updater units do the same
```

### Detection (Control Plane)

- `GET https://api.github.com/repos/LuiferEduardoo/zefir/releases/latest` (latest **published, non-draft, non-prerelease** release, which is what `--latest` marks), with `User-Agent: zefir/<version>` and `Accept: application/vnd.github+json`, no token (60 requests/hour per IP is plenty for one call every 6 hours). Fields used: `tag_name` (`v<semver>`), `name`, `body` (release notes, truncated to 20 000 characters), `html_url`, `published_at`, `draft`, `prerelease`, `assets[].name`. A release without `SHA256SUMS` among its assets is reported but never applied.
- Every `[updates] check_interval_mins` (default 360) and on `POST /api/v1/update/check`. The result (or the error) is stored in `cp.db`. `[updates] check = false` disables every outbound call (air-gapped hosts).
- **Semver compare** (`zefir_domain::update::Version`): `MAJOR.MINOR.PATCH[-pre]`, prereleases order below their release and are never offered. **Never downgrade**: a latest release that is not newer than the running version is "up to date".
- **Major upgrades are never automatic and not applicable from Zefir** (`409`): the fleet refuses agents of another major version, so a Control Plane on `1.x` would cut every `0.x` agent off before it could update it. They are shown with a note to follow the release notes and re-run `install.sh` on each node.

### Settings (Settings → Updates)

Persisted in `cp.db` (`update_settings`, one row), audit-logged (`update.settings_set`):

| Mode | Behaviour |
|---|---|
| `notify` (default) | Detect and show; apply only on "Apply now" / `zefir update apply`. |
| `automatic` | Detect, show, and apply inside the maintenance window. |
| `off` | No checks at all (no outbound call); apply still works for a version found by a manual check. |

Maintenance window: daily `HH:MM`–`HH:MM` **UTC** (default `03:00`–`05:00`), may wrap midnight (`22:00`–`02:00`), start ≠ end. The scheduler (pure, `UpdatePolicy::decide`, injectable clock) runs every minute and requests the update when: mode `automatic`, a newer same-major release with `SHA256SUMS` is known, the window contains `now`, no deployment is queued or running, the updater is installed, no request is pending, and the version is not one that was rolled back on this host (a rolled-back version is skipped until a newer one appears or the operator applies it by hand).

### The privileged updater (decision)

Options considered:

1. Give the service write access to `/usr/local/bin` and a polkit rule to restart itself — rejected: a compromised `zefir` process (it holds the Docker socket, which is already root-equivalent, but the hardening is defence in depth against bugs in parsing code exposed to the network) could replace its own binaries persistently and outside Docker's audit trail; it also breaks `ProtectSystem=strict`.
2. A long-running root daemon listening on a socket — rejected: a privileged network/IPC surface running all the time.
3. **A systemd path unit + root oneshot service, triggered by a request file** — chosen.

`zefir-updater.path` watches `PathExists=/var/lib/zefir/update/request`; it starts `zefir-updater.service` (`Type=oneshot`, root, `ExecStart=/usr/local/bin/zefir update apply-staged`). Why this is least privilege:

- The unprivileged service gains exactly one ability: **ask** for an update to a version. It cannot choose what is installed, from where, or which commands run.
- **No command injection**: the request file holds one line, a version. The updater opens it with `O_NOFOLLOW` (a symlink is refused), requires a regular file of at most 32 bytes, deletes it, and accepts only `MAJOR.MINOR.PATCH` (ASCII digits, no leading zeros, at most 9 digits each). The version only ever becomes part of a fixed HTTPS URL on `github.com` and a file name; it is never passed to a shell.
- **Never trusts files staged by the service**: the root side downloads `SHA256SUMS` and the binaries itself, over HTTPS (rustls, `https://` only, redirects only to `https://`), into a root-only staging directory (`/var/lib/zefir-updater/staging`, `0700`), verifies every checksum, and runs `<staged binary> --version`, which must print `<name> <version>` (catches a wrong architecture or a truncated file before anything changes).
- **Never downgrades**: it refuses a version that is not newer than its own (`zefir` is replaced in the same transaction, so its version is the installed one). Rollback uses only the local `.previous` copies.
- Writable paths of the updater unit: `/usr/local/bin`, `/var/lib/zefir-updater`, `/var/lib/zefir/update` (`ProtectSystem=strict` otherwise), plus the usual sandboxing (`NoNewPrivileges`, `PrivateTmp`, `ProtectHome`, kernel protections, `RestrictAddressFamilies=AF_UNIX AF_INET AF_INET6`). It keeps root's capabilities: it must restart units through systemd and replace root-owned files (dropping the bounding set is a follow-up once verified on a real host).
- **Status** goes to `/var/lib/zefir-updater/status.json` (directory `0750 root:zefir`, file `0640`): root never writes into a directory the service controls (no symlink tricks), and the service can read the outcome.
- Request directory `/var/lib/zefir/update`: `0770 root:zefir`, created by the installers (the services create nothing there but the request file).

Apply sequence (`zefir update apply-staged`; state machine `zefir_domain::update::UpdatePhase`):

1. `requested` → read and delete the request; refuse anything invalid (`failed`, nothing changed).
2. `downloading` → `SHA256SUMS` and the binaries **present** in `/usr/local/bin` (`zefir`, `zefir-control`, `zefir-agent`) for this architecture; verify. Any failure → `failed`, nothing changed.
3. `installing` → for each binary: copy the current one to `<name>.previous` (temp file, `fsync`, rename), write the new one next to the target (`.<name>.zefir-new`, `fsync`, `chmod 0755`), `rename` over the target, `fsync` the directory. A failure → `rolling_back`.
4. `restarting` → `systemctl restart` each of `zefir-control` and `zefir-agent` that is active (the units the host runs; `TimeoutStartSec=30min` covers `TimeoutStopSec=5min` of running deployments).
5. `checking` → healthy when, within 120 s, every restarted unit is `active` with an unchanged `NRestarts` for 15 s and, for `zefir-control` with a plain-HTTP loopback `listen` (what `zefir install` writes), `GET http://<listen>/healthz` answers `200`.
6. `succeeded`, or `rolling_back` → restore every replaced binary from `.previous` (same atomic write), restart the same units, check health again → `rolled_back` (the old version runs) or `failed` (manual intervention; the journal and `status.json` say why).

### After the restart (Control Plane)

At startup the Control Plane reads `status.json`. A run it has not seen (`id`) is recorded in the audit log as the system (`update.succeeded`, `update.rolled_back`, `update.failed`) and shown in Settings → Updates. A rolled-back version is remembered as skipped for automatic mode. After a success it starts the agent rollout.

### Multi-node

- New protocol fields (backward compatible): `Hello.capabilities = 4` (`repeated string`; an agent sends `self-update` when `/etc/systemd/system/zefir-updater.path` exists), `Welcome.control_version = 3`, and `Command.update_agent = 14` (`UpdateAgent { version }`, replies `ok`).
- The Control Plane sends `UpdateAgent` only to agents that advertised `self-update` (older agents would ignore it silently, see Context) and only with **its own version**: agents never run a version newer than the Control Plane. The agent checks it too: the version must be newer than its own and not newer than `Welcome.control_version`, then it writes its node's request file and its own updater does the rest.
- One node at a time, by node name: offline nodes are skipped and reported (`offline`), agents without the capability are reported (`unsupported`: re-run `install.sh` there), agents already on the version are `up_to_date`. After sending, the Control Plane waits for the node to reconnect reporting the target version (up to 10 minutes): `updated`, otherwise `failed` and the rollout **stops** (the node's updater rolls itself back; a failing release must not reach every node). The rollout state is kept in memory and shown by `GET /update`; `POST /update/apply` with an up-to-date Control Plane restarts it for the agents that lag.
- The embedded agent of all-in-one mode is part of `zefir-control` and is updated with it.

### Running services

Updating never restarts user containers: Docker keeps them while `zefir-control`/`zefir-agent` restart, and on start the route keeper, crash detection and recovery behave as described in Context. Automatic updates wait until no deployment is queued or running; a manual apply during a deployment is refused (`409`) for the same reason (the stop would wait for it anyway). Tested: an agent rebuilt over a runtime with running containers leaves them running and their routes in place.

### Verification level (decision)

- **Implemented**: `SHA256SUMS` and binaries over HTTPS from `github.com` release assets, the same trust as `install.sh` (TLS + GitHub), plus the `--version` check.
- **Not implemented: Sigstore attestation verification.** The maintained Rust implementation, `sigstore` 0.16, describes itself as experimental; verifying a GitHub attestation bundle needs its `bundle` feature, which pulls signing, Fulcio, OAuth/OpenID Connect (`openidconnect`, `webbrowser`) and the TUF client (`tough`) into a root process, or a hand-written verifier of DSSE envelopes, Fulcio chains, Rekor inclusion proofs and the trust root. Both are out of proportion for this plan. **Residual risk**: whoever can publish a release on `LuiferEduardoo/zefir` (a stolen maintainer session or a leaked token with `contents: write`) can publish binaries whose `SHA256SUMS` match; attestations would additionally require a run of the release workflow. Mitigations: `notify` is the default (a human looks at the release first), automatic mode is opt-in, operators can verify with `gh attestation verify` before applying. Recorded as open decision 1.

### API (`docs/api.md`)

- `GET /api/v1/update` (`read`): `{current_version, latest: {version, name, notes, url, published_at, installable}|null, available, major_upgrade, checked_at, check_error, settings: {mode, window: {start, end}}, next_window_at, updater_installed, request: {version, requested_at}|null, last_run: {id, from, to, phase, error, started_at, updated_at}|null, agents: [{node, version, state, error}]}`.
- `POST /api/v1/update/check` (`admin`, audited `update.check`): checks now, answers the same object.
- `PUT /api/v1/update/settings` (`admin`, audited `update.settings_set`): `{mode, window: {start, end}}`.
- `POST /api/v1/update/apply` (`admin`, audited `update.apply`): applies the latest release (`202`), or starts the agent rollout when only agents lag; `409` when up to date, on a major upgrade, while a deployment runs or a request is pending; `503` when the updater is not installed on this host.

### CLI (`docs/cli.md`)

`zefir update status`, `zefir update check`, `zefir update apply [--yes]`, `zefir update settings [--mode automatic|notify|off] [--window HH:MM-HH:MM]`, and `zefir update apply-staged` (root only, run by `zefir-updater.service`; flags for tests: `--request`, `--state-dir`, `--bin-dir`, `--release-url`, `--control-config`).

### Dashboard (`docs/dashboard.md`)

A banner on every page when an update is available (links to Settings → Updates), and Settings → Updates: current and latest version, release notes (plain text, never rendered as HTML), "Check now", "Apply now" (confirmation), the last run, the agents, and the mode/window form. English and Spanish.

### Installers and the upgrade path from v0.1.0

- `deploy/systemd/zefir-updater.{path,service}` are installed by `zefir install` (both modes) and by `install.sh` (piped agent mode, which now also installs `zefir`, the updater's binary), with `/var/lib/zefir/update` (`0770 root:zefir`) and `/var/lib/zefir-updater` (`0750 root:zefir`); `systemctl enable --now zefir-updater.path`.
- v0.1.0 has no updater: **one manual re-run of `install.sh`** (the same command as the first install, or `zefir install` after installing the new binaries) on every node installs the units; from then on updates are automatic or one click. Documented in `installation.md#upgrading`.

## Verification level (decision)

- **Implemented**: `SHA256SUMS` and binaries over HTTPS from `github.com` release assets, the same trust as `install.sh` (TLS + GitHub), plus the `--version` check.
- **Not implemented: Sigstore attestation verification.** The maintained Rust implementation, `sigstore` 0.16, describes itself as experimental; verifying a GitHub attestation bundle needs its `bundle` feature, which pulls signing, Fulcio, OAuth/OpenID Connect (`openidconnect`, `webbrowser`) and the TUF client (`tough`) into a root process, or a hand-written verifier of DSSE envelopes, Fulcio chains, Rekor inclusion proofs and the trust root. Both are out of proportion for this plan. **Residual risk**: whoever can publish a release on `LuiferEduardoo/zefir` (a stolen maintainer session or a leaked token with `contents: write`) can publish binaries whose `SHA256SUMS` match; attestations would additionally require a run of the release workflow. Mitigations: `notify` is the default (a human looks at the release first), automatic mode is opt-in, operators can verify with `gh attestation verify` before applying. Recorded as open decision 1.

### API (`docs/api.md`)

- `GET /api/v1/update` (`read`): `{current_version, latest: {version, name, notes, url, published_at, installable}|null, available, major_upgrade, checked_at, check_error, settings: {mode, window: {start, end}}, next_window_at, updater_installed, request: {version, requested_at}|null, last_run: {id, from, to, phase, error, started_at, updated_at}|null, agents: [{node, version, state, error}]}`.
- `POST /api/v1/update/check` (`admin`, audited `update.check`): checks now, answers the same object.
- `PUT /api/v1/update/settings` (`admin`, audited `update.settings_set`): `{mode, window: {start, end}}`.
- `POST /api/v1/update/apply` (`admin`, audited `update.apply`): applies the latest release (`202`), or starts the agent rollout when only agents lag; `409` when up to date, on a major upgrade, while a deployment runs or a request is pending; `503` when the updater is not installed on this host.

### CLI (`docs/cli.md`)

`zefir update status`, `zefir update check`, `zefir update apply [--yes]`, `zefir update settings [--mode automatic|notify|off] [--window HH:MM-HH:MM]`, and `zefir update apply-staged` (root only, run by `zefir-updater.service`; flags for tests: `--request`, `--state-dir`, `--bin-dir`, `--release-url`, `--control-config`).

### Dashboard (`docs/dashboard.md`)

A banner on every page when an update is available (links to Settings → Updates), and Settings → Updates: current and latest version, release notes (plain text, never rendered as HTML), "Check now", "Apply now" (confirmation), the last run, the agents, and the mode/window form. English and Spanish.

### Installers and the upgrade path from v0.1.0

- `deploy/systemd/zefir-updater.{path,service}` are installed by `zefir install` (both modes) and by `install.sh` (piped agent mode, which now also installs `zefir`, the updater's binary), with `/var/lib/zefir/update` (`0770 root:zefir`) and `/var/lib/zefir-updater` (`0750 root:zefir`); `systemctl enable --now zefir-updater.path`.
- v0.1.0 has no updater: **one manual re-run of `install.sh`** (the same command as the first install, or `zefir install` after installing the new binaries) on every node installs the units; from then on updates are automatic or one click. Documented in `installation.md#upgrading`.

## Delivery

Each line is one atomic commit that builds with `CARGO_BUILD_JOBS=4` and passes fmt, clippy and tests. Docs ship with the code they describe.

1. ✅ `docs(plans)`: this plan.
2. ✅ `feat(domain)`: `update` module: `Version`, `UpdateMode`, `MaintenanceWindow`, `UpdatePolicy::decide`, `ReleaseInfo`, request-file parsing, `UpdatePhase`/`UpdateRun` state machine, ports `ReleaseFeed` and `UpdateRepository`. Tests: semver order and parsing, window containment and next opening with a manual clock (wrapping midnight), every decision branch, every legal and illegal transition, request validation (injection attempts).
3. ✅ `feat(adapters)`: `update` feature: GitHub Releases client (`ReleaseFeed`), `SHA256SUMS` parsing and verification, verified downloads; `SqliteUpdateRepository` and migration `0017`. Tests: the client against a local mock server (latest, draft/prerelease refusal, notes truncation, errors), checksum mismatch refusal, repository round trip.
4. ✅ `feat(cli)`: `zefir update apply-staged`. Tests with temp directories, a local mock release server, fake `systemctl` and health probes: success, checksum mismatch changes nothing, symlinked/oversized/invalid requests refused, downgrade refused, failed health rolls back, failed rollback reports `failed`. Docs: `updates.md`, `security.md`.
5. ✅ `feat(deploy)`: updater units; `zefir install` and `install.sh` install them and the directories; piped agent installs get `zefir`. Tests: `steps.rs`, `install_script.rs` (units identical to `deploy/systemd/`, directories, enable). Docs: `installation.md` (upgrading), `multi-server.md`.
6. ✅ `feat(control)`: update service: `[updates]` configuration, periodic check, scheduler, request file, status file at startup, API, audit actions. Tests: API (scopes, audit, settings validation, apply refusals, check with a fake feed), scheduler with a manual clock. Docs: `api.md`, `configuration.md`, `updates.md`.
7. ✅ `feat(control)`: agent updates over the fleet (protocol fields, agent command, sequential rollout). Tests: wire round trips, agent refuses newer-than-CP and invalid versions and writes the request, rollout order/skip/stop with fake agents. Docs: `updates.md`, `multi-server.md`.
8. ✅ `feat(cli)`: `zefir update status|check|apply|settings`. Tests against a fake API. Docs: `cli.md`.
9. ✅ `feat(web)`: banner and Settings → Updates, i18n EN/ES. Tests: vitest. Docs: `dashboard.md`, README features.
10. ✅ `docs(plans)`: progress, deviations, verification.

## Verification

- fmt, clippy (`-D warnings`) and the workspace tests before every commit; `npm run check`, `npm run test` (255 tests) and `npm run build` for unit 9. The last full workspace run: 1 157 tests passed, 0 failed (Docker integration tests stay `#[ignore]`d; none was added).
- No test performs a real network call: GitHub is a local axum server (`update_feed.rs`), the updater downloads from `file://` releases, the fleet runs over in-memory duplex pipes.
- New tests: domain (`update.rs`: semver, windows with a manual clock, scheduler, request parsing, state machine), adapters (`update_feed.rs`, `sqlite_updates.rs`, checksums, status codec, request writer), updater (`updater/tests.rs`: success, checksum mismatch, wrong `--version`, invalid/symlinked/FIFO-like/directory requests, symlinked request directory, downgrade, unhealthy → rollback, restart loop → rollback, failed rollback, fake `systemctl`), installers (`steps.rs`, `install.rs`, `install_script.rs`), Control Plane (`update_api.rs`: scopes, audit, check, settings, apply refusals, automatic window, rolled-back runs, request expiry; `update_fleet.rs`: sequential rollout, skips, stop on failure, retry after the Control Plane's own update), agent (`UpdateAgent` limits, restart leaves containers alone, wire round trips and old peers), CLI (`update status|check|apply|settings`), dashboard (banner, summary, settings form, agents table, EN/ES).
- **Not verified here**: the units on a real systemd host (`PathExists` triggering, the sandbox of `zefir-updater.service` letting `systemctl restart` through, setgid inheritance of `status.json`) — the development machine runs WSL without root; a real GitHub release (none newer than v0.1.0 exists, so the GitHub API answer is only checked against its documented shape); aarch64; the dashboard in a browser (vitest, `svelte-check` and the build only).

### Manual checklist (before relying on automatic mode)

- [ ] Fresh install from the release that ships this plan: `systemctl status zefir-updater.path` active; `/var/lib/zefir/update` `0770 root:zefir`, `/var/lib/zefir-updater` `2750 root:zefir`.
- [ ] Publish a test release one patch above; **Check now** shows it; **Apply now**: `journalctl -u zefir-updater` walks every phase, the dashboard comes back on the new version, `*.previous` exist, a running service never restarted (`docker ps` uptime).
- [ ] A broken release (e.g. a `zefir-control` that exits at once, checksums valid): the updater rolls back, the dashboard shows `rolled_back`, automatic mode does not retry it.
- [ ] Two nodes: the agent updates after the Control Plane; one node offline is reported and catches up later with **Apply now**.
- [ ] Upgrade from v0.1.0 by re-running `install.sh` on each node.

## Risks

- **A release that starts but misbehaves later** (after the 15 s settle window) is not rolled back automatically. The operator can roll back by hand (`*.previous`, documented).
- **GitHub API rate limits** behind shared egress IPs: the check fails and is retried at the next interval; the error is shown.
- **Disk space**: staging holds up to three binaries (~60 MB) plus `.previous` copies next to the targets.
- **Clock skew** only shifts the window.
- **Two Control Planes** never share a host; one updater per host.

## Follow-ups

- Verify Sigstore attestations (open decision 1) or at least pin the release workflow identity.
- Reduce the updater's capabilities (`CapabilityBoundingSet`) once `systemctl restart` is confirmed to work without them on a real host.
- Persist the agent rollout results in `cp.db`.
- A health probe for HTTPS `listen` setups (an operator-provided health URL).
- The workspace version: the docs say self-update works "from 0.2 on"; the next release must be at least 0.2.0 (or the docs adjusted).

## Open decisions for the owner

1. **Attestation verification**: accept `SHA256SUMS` over HTTPS as the update trust model (implemented), or invest in Sigstore verification (a dependency on an experimental crate, or a hand-written verifier)?
2. **Rollout on agent failure**: stop at the first failed node (implemented) or continue with the others?
3. **Major upgrades**: never from Zefir (implemented), or allowed by hand once every agent is known to be updatable?

## Deviations

Recorded while implementing.

| # | Plan | Implemented | Why |
|---|---|---|---|
| 1 | The updater opens the request with `O_NOFOLLOW`. | It opens the **directory** with `O_DIRECTORY\|O_NOFOLLOW` too, then the file with `openat` and deletes it with `unlinkat` (separate commit `fix(cli)`). | The `zefir` user owns `/var/lib/zefir` and could replace `update/` with a symlink, making root read and delete a file named `request` elsewhere. |
| 2 | Health: units active, `NRestarts` unchanged, `/healthz` for `zefir-control`. | `/healthz` only when `zefir.toml` has no `[tls]` and a loopback or unspecified `listen` (what `zefir install` writes); otherwise unit state only. | The root updater must not skip TLS verification or guess certificates. |
| 3 | `[updates]` with `check` and the interval. | Also `api_url`, `request_file`, `status_file`, `trigger_unit`. | Tests and unusual layouts; the request path must match the path unit. |
| 4 | Not planned. | A request the updater does not pick up within an hour is forgotten and its file removed. | A host without the units (or with them stopped) would otherwise block every later update. |
| 5 | Agents follow after the Control Plane's success. | Tried at every scheduler tick for 30 minutes after the success, and in automatic mode inside the window whenever agents lag. | Agents reconnect after the Control Plane's restart; a one-shot attempt at the first tick found none. Nodes offline during a rollout catch up later. |
| 6 | `GET /update` fields. | Also `status`, `check_enabled`, `skipped_version`, `agents_updating`. | The dashboard and CLI need them. |
| 7 | `/var/lib/zefir-updater` `0750 root:zefir`. | `2750` (setgid), and `zefir install` now sets a directory's ownership **before** its mode. | `status.json` is written by root: the setgid bit gives it the `zefir` group so the services can read it; a group change can clear setgid. |
| 8 | Not planned. | The agent rollout state lives in memory. | A restart of the Control Plane forgets a failed node's error; the node then shows `behind` again. Acceptable for now (follow-up). |
| 9 | `install.sh` piped agent mode installs `zefir` (as planned) — consequence. | The `install_script.rs` fixture publishes `zefir` for every target, and the CI smoke script expects the updater units. | Required by the change. |

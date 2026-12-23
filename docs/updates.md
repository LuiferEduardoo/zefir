# Updates

Zefir updates itself when a new release is published: the Control Plane notices it, shows it in the dashboard, and installs it when you allow it, then updates the agents of the fleet one node at a time. Your services keep running throughout: their containers belong to Docker, not to Zefir's processes.

This page explains how an update is applied and how to recover by hand. The design and its decisions are recorded in [plan 0007](plans/0007-self-update.md).

## Detecting releases

The Control Plane asks GitHub for the latest release of `LuiferEduardoo/zefir`
(`GET https://api.github.com/repos/LuiferEduardoo/zefir/releases/latest`: the
latest published release that is neither a draft nor a prerelease) every six
hours, and when you press **Check now** (`zefir update check`,
`POST /api/v1/update/check`). It remembers the version, the release notes and
the link, and compares the version with its own:

| Status | Meaning |
|---|---|
| `up_to_date` | No newer release (an older or equal one, or a prerelease, is never offered: Zefir never downgrades). |
| `available` | A newer release of the same major version, with `SHA256SUMS`: it can be applied. |
| `major_upgrade` | A new major version: shown, never applied from Zefir. Agents of another major version cannot talk to the Control Plane, so follow the release notes and run `install.sh` on every node. |
| `not_installable` | The release has no `SHA256SUMS`: it cannot be verified. |

`[updates] check = false` disables every outbound call
([configuration](configuration.md#updates)).

## Settings

Settings → Updates in the dashboard, or `zefir update settings`:

| Mode | Behaviour |
|---|---|
| `notify` (default) | Check and show the new release; apply it only when you press **Apply now** (`zefir update apply`). |
| `automatic` | Also apply it inside the maintenance window. |
| `off` | Never check on its own (a manual check still works). |

The **maintenance window** is a daily `HH:MM`–`HH:MM` range in **UTC**
(default `03:00`–`05:00`); it may wrap midnight (`22:00`–`02:00`). In automatic
mode, an update starts at the first scheduler pass (every minute) inside the
window when no deployment is queued or running. A version that was rolled back
on this host is not retried automatically; a newer release, or **Apply now**,
is.

Every change is in the audit log: `update.settings_set`, `update.check`,
`update.apply` (by the user or token), and `update.request`,
`update.succeeded`, `update.rolled_back`, `update.failed` (by the system).

## How an update is applied

The `zefir-control` and `zefir-agent` services run as the unprivileged `zefir` user with a hardened systemd unit (`ProtectSystem=strict`, `NoNewPrivileges=yes`, no capabilities): they cannot replace their own binaries in `/usr/local/bin` or restart themselves. A small privileged updater does it for them:

```text
zefir-control / zefir-agent ──writes──▶ /var/lib/zefir/update/request   ("0.3.0\n", nothing else)
                                                 │ PathExists=
                         zefir-updater.path ──starts──▶ zefir-updater.service (root, oneshot)
                                                 │      /usr/local/bin/zefir update apply-staged
                                                 ▼
                               /var/lib/zefir-updater/status.json  (read by the Control Plane)
```

`zefir update apply-staged` runs these phases, each recorded in `status.json`:

| Phase | What happens | On failure |
|---|---|---|
| `requested` | Reads the request without following symlinks (a regular file of at most 32 bytes), deletes it, accepts only `MAJOR.MINOR.PATCH` newer than the installed version. | `failed`, nothing changed |
| `downloading` | Downloads `SHA256SUMS` and the binaries installed in `/usr/local/bin` (`zefir`, `zefir-control`, `zefir-agent`, those present) for this architecture from `https://github.com/LuiferEduardoo/zefir/releases/download/v<version>/` into `/var/lib/zefir-updater/staging` (root only), verifies every checksum, and checks that each binary prints `<name> <version>` for `--version`. | `failed`, nothing changed |
| `installing` | For each binary: copies the installed one to `<name>.previous`, writes the new one next to it, `fsync`, and renames it over the old one (atomic: a binary is never half written). | `rolling_back` |
| `restarting` | `systemctl restart` of `zefir-control` and `zefir-agent`, those that were running. A running deployment finishes first (`TimeoutStopSec=5min`). | `rolling_back` |
| `checking` | Within 120 s every restarted unit must be active and, for `zefir-control` listening on plain HTTP on the loopback interface (what `zefir install` configures), `GET /healthz` must answer `200`; then they must stay active without automatic restarts for 15 s. | `rolling_back` |
| `succeeded` | The new version runs. The `.previous` binaries stay for a manual rollback. | |
| `rolling_back` → `rolled_back` | Restores every replaced binary from `.previous`, restarts the same units and checks them again: the old version runs. | `failed`: the journal and `status.json` say why |

It never downgrades, never installs a prerelease, and never runs anything named in the request: the version only becomes part of a fixed HTTPS URL and a file name.

### Files and directories

| Path | Owner, mode | Purpose |
|---|---|---|
| `/etc/systemd/system/zefir-updater.path` | `root`, `0644` | Starts the updater when the request file appears. |
| `/etc/systemd/system/zefir-updater.service` | `root`, `0644` | The privileged oneshot service. |
| `/var/lib/zefir/update/` | `root:zefir`, `0770` | Where the services write `request`. |
| `/var/lib/zefir-updater/` | `root:zefir`, `2750` | `status.json` (`0640`, readable by the services) and `staging/` (`0700`). |
| `/usr/local/bin/<binary>.previous` | `root`, `0755` | The binaries replaced by the last update. |

### Watching an update

```bash
journalctl -u zefir-updater -f            # progress of the running update
cat /var/lib/zefir-updater/status.json    # phase and error of the last update
systemctl status zefir-updater.path       # the trigger is active
```

### Rolling back by hand

When a release misbehaves after the 15-second check (or the automatic rollback failed), put the previous binaries back and restart:

```bash
for bin in zefir zefir-control zefir-agent; do
  [ -f /usr/local/bin/$bin.previous ] && cp /usr/local/bin/$bin.previous /usr/local/bin/$bin.zefir-new \
    && mv -f /usr/local/bin/$bin.zefir-new /usr/local/bin/$bin
done
systemctl restart zefir-control   # or zefir-agent on a node
```

### Running it by hand

`zefir update apply-staged` is meant for the unit, but it can be run as root to test a mirror or a local release:

```bash
printf '0.3.0\n' >/var/lib/zefir/update/request
zefir update apply-staged --release-url file:///srv/zefir-releases   # <base>/v0.3.0/<asset>
```

`--request`, `--state-dir`, `--bin-dir` and `--control-config` point it at other paths (tests).

## Several nodes

After the Control Plane runs the new version (its updater reported
`succeeded`), it updates the agents of the other nodes (retried every minute
for 30 minutes, while they reconnect after its restart), **one node at a time,
in name order**:

1. Offline nodes are skipped and reported (`offline`); agents without the
   updater units (installed before 0.2, or by hand) are reported
   (`unsupported`: run `install.sh` there once); agents already on the
   version are `up_to_date`.
2. To an agent that lags and advertised the `self-update` capability, the
   Control Plane sends `UpdateAgent` over the existing mutual-TLS stream with
   **its own version**: an agent never runs a version newer than its Control
   Plane. The agent checks it too (newer than itself, not newer than the
   version the Control Plane announced in `Welcome`) and writes its node's
   request file; that node's `zefir-updater` units do the rest, exactly as
   above.
3. The Control Plane waits up to 10 minutes for the node to reconnect
   reporting the new version (`updated`). If it refuses or does not come back,
   the node is `failed` and the rollout **stops**: a release that breaks one
   node must not reach the others. The failed node's updater rolls itself back.

The state of each agent is in Settings → Updates (`agents` in
`GET /api/v1/update`). **Apply now** with an up-to-date Control Plane updates
the agents that lag (nodes that were offline, for example); in automatic mode
they also catch up inside the maintenance window. The rollout is recorded in
the audit log (`update.agents`, by the system).

Older agents ignore commands they do not know, so `UpdateAgent` is only sent
to agents that advertise the capability. A new **major** version is never
rolled out: the Control Plane refuses agents of another major version.

## Services keep running

Updating restarts `zefir-control` and `zefir-agent`, never your services:
their containers belong to Docker. When an agent starts again, the route
keeper only rewrites routes that differ from what each service should have,
crash detection only reads Docker's events, and recovery only touches
deployments the restart interrupted. Automatic updates wait until no
deployment is queued or running, and **Apply now** refuses while one runs
(`zefir-control` would wait up to 5 minutes for it before stopping anyway).

## Verification

The updater verifies `SHA256SUMS` over HTTPS from the GitHub release, the same check as `install.sh`, plus the `--version` check. It does **not** verify the release's GitHub artifact attestation (Sigstore) itself: the maintained Rust implementation is experimental and would pull a large dependency tree into a root process (see the plan's open decision). You can verify a release before applying it:

```bash
gh attestation verify zefir-control-0.3.0-x86_64-unknown-linux-musl --repo LuiferEduardoo/zefir
```

See [security.md](security.md#self-update) for the privilege model and the residual risk.

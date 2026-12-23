# Updates

Zefir updates itself when a new release is published: the Control Plane notices it, shows it in the dashboard, and installs it when you allow it, then updates the agents of the fleet one node at a time. Your services keep running throughout: their containers belong to Docker, not to Zefir's processes.

This page explains how an update is applied and how to recover by hand. The design and its decisions are recorded in [plan 0007](plans/0007-self-update.md).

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

## Verification

The updater verifies `SHA256SUMS` over HTTPS from the GitHub release, the same check as `install.sh`, plus the `--version` check. It does **not** verify the release's GitHub artifact attestation (Sigstore) itself: the maintained Rust implementation is experimental and would pull a large dependency tree into a root process (see the plan's open decision). You can verify a release before applying it:

```bash
gh attestation verify zefir-control-0.3.0-x86_64-unknown-linux-musl --repo LuiferEduardoo/zefir
```

See [security.md](security.md#self-update) for the privilege model and the residual risk.

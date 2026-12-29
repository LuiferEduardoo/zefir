# Priority Shedding

A small VPS that runs out of memory does not degrade gracefully: the kernel's OOM
killer picks a victim, often the database. Priority Shedding makes that choice
deliberately and early: when memory (or CPU) pressure lasts, the agent stops the
least important services, serves `503` on their domains, and brings them back once
the node has been calm for a while.

Everything runs on the agent, from the metrics it already collects. It keeps
working when the Control Plane is down and survives agent restarts. Each node of
a fleet sheds on its own, with its own policy: the `/api/v1/shedding/…` routes
address the default node (the local node, or the only one; `400` "specify a
node" otherwise) and `/api/v1/nodes/{node}/shedding/…` any node.

## Tiers

Every service has a `tier` (set in the [service body](api.md#services), editable at
any time with `PUT …/services/{service}`):

| Tier | `tier` | Under pressure |
|---|---|---|
| 1 | `critical` | **Never** stopped. Databases, the API everything depends on. |
| 2 | `normal` (default) | Stopped only under severe, sustained pressure, after tier 3. |
| 3 | `expendable` | Stopped first. Batch jobs, previews, internal dashboards. |

Within a tier, the service using the most memory (its container's
`memory_usage_bytes`) is stopped first; ties are broken by name. Services that are
stopped by their operator, never deployed or being deployed are left alone.

## How it decides

The `HysteresisController` (`zefir_domain::shedding`) is a pure state machine fed
with every host metrics sample (`memory_percent`, `cpu_percent`, every
`monitoring.sample_interval_secs`):

```mermaid
stateDiagram-v2
    [*] --> Normal
    Normal --> SheddingT3: tier 3 trigger sustained<br/>stop every tier 3 service
    SheddingT3 --> SheddingT2: tier 2 trigger sustained<br/>stop every tier 2 service
    SheddingT3 --> Recovering: calm sustained<br/>restore one service
    SheddingT2 --> Recovering: calm sustained<br/>restore one service
    Recovering --> Recovering: calm still sustained, stagger elapsed<br/>restore the next service
    Recovering --> SheddingT3: tier 3 trigger sustained<br/>(SheddingT2 if tier 2 is still shed)
    Recovering --> Normal: nothing left to restore
```

- **Trigger** (per tier): memory **or** CPU above its level for `sustain`. A single
  sample below the level restarts the measurement.
- **Calm**: memory **and** CPU below the recovery levels for `recovery.sustain`.
  The recovery levels must be lower than every trigger, so recovery can never
  start while a trigger is exceeded.
- **Restore order**: tier 2 first, then tier 3; within a tier, the last stopped
  first (the smallest). One service per `stagger`, and calm is re-evaluated before
  each one: any sample above the recovery levels **halts** recovery until calm
  has been sustained again, and a sustained tier 3 trigger sheds again.
- **No flapping**: two state changes are always at least `cooldown` apart. This
  delays escalation to tier 2 too: with the defaults, tier 2 is stopped at the
  earliest 2 minutes after tier 3.

These rules are covered by property tests (`proptest`) under arbitrary sample
sequences: at most one transition per cooldown window, tier 1 never in a stop
plan, recovery never above a trigger, and every shed service eventually restored
once pressure stays low.

## Defaults

| Setting | Default |
|---|---|
| Tier 3 trigger | memory > 85 % or CPU > 95 %, for 60 s |
| Tier 2 trigger | memory > 95 % for 30 s (CPU `100`: never), once tier 3 is shed |
| Calm | memory < 65 % and CPU < 80 %, for 5 minutes |
| Cooldown between state changes | 2 minutes |
| Stagger between restores | 30 s |

Set the node defaults in [`[shedding]`](configuration.md#priority-shedding);
override them at runtime with `PUT /api/v1/shedding/policy` (persisted on the node,
kept across restarts) and go back to the configuration with
`DELETE /api/v1/shedding/policy`. `enabled = false` makes the controller measure
but never act.

## What shedding does to a service

**Shed**: the Caddy route switches to the maintenance handler (`503 Service
Unavailable`) first, then the container gets `SIGTERM` and, after its
`stop_grace_secs`, `SIGKILL`. The container is kept (not removed), so restoring
is a plain start.

With a [domain that has a path](networking.md#sharing-a-hostname-by-path), only
the service's own paths answer `503`; the other services of the hostname go on.

**Restored**: the container starts and the route points at it again.

The agent records each decision in `agent.db` (`shed_state`) **before** acting.
After an agent restart it resumes the same state: shed services keep their `503`
route and are stopped again if something (a reboot, a manual `docker start`)
brought them back; nothing is restarted blindly, and sustained pressure or calm
is measured again from scratch.

## Interactions

| Situation | Behavior |
|---|---|
| Health checks, auto-restart | Shed services are skipped: they are not probed, not restarted and not reported unhealthy. |
| Crash-loop detection | The stop of a shed service is expected, not a crash. |
| Metrics | Shed services are not sampled (their history stays queryable). |
| Deploy (API or webhook) of a shed service | **Refused with `409`**: it would bring back a service stopped to protect the node, or deploy something that silently does not run. Start the service or release shedding, then deploy. |
| `POST …/start` or `…/restart` of a shed service | Allowed: it leaves the shed list and is **pinned** — shedding never stops it again until the controller is back to `normal`. |
| `POST …/stop` or `DELETE` of a shed service | It leaves the shed list and is not restored. |
| Service tier changed while shed | Applies to the next decision; the service stays shed until restored. |
| `POST /api/v1/shedding/release-all` | Every shed service starts now (tier 2 first), the controller returns to `normal` and the cooldown restarts. If pressure persists, shedding resumes after a full trigger window and the cooldown. |
| `POST /api/v1/shedding/pause` | No automatic action until `resume`; shed services stay shed. Pressure is still measured. |
| Control Plane down | Shedding continues on the agent. |

`GET /api/v1/shedding/status` (or `/api/v1/nodes/{node}/shedding/status`) reports
the phase, since when, the shed services (with tier and time), pins, the last
action and the policy source; service responses carry `shed: true` while a
node the service is placed on has it shed, and a service's `instances` say
which node (`"state": "shed"`). See the [API](api.md#priority-shedding).

## Alerts and live events

When services are stopped, a `shedding` alert (warning) fires listing every shed
service: "Shedding on prod-1: services paused: shop/report, shop/batch". Escalation
to tier 2 while it is firing is deduplicated (the live event still lists the new
set). When the controller is back to `normal` (or after `release-all`) the alert
resolves: "Shedding on prod-1 ended. Restored services: …". Both are also streamed
as `shedding` events on `GET /api/v1/events`. See [monitoring](monitoring.md#alerts).

## A worked example

Defaults, a node `prod-1` with `shop/db` (critical), `shop/api` (300 MB) and
`shop/web` (500 MB) (normal), `shop/batch` (100 MB) and `shop/report` (800 MB)
(expendable):

| Time | Memory | What happens |
|---|---|---|
| 10:00:00 | 88 % | Above the tier 3 trigger; measuring. |
| 10:01:00 | 88 % | Sustained 60 s → **`shedding_t3`**: `report`, then `batch` get a `503` route and are stopped. Alert fires. |
| 10:01:20 | 96 % | Above the tier 2 trigger (sustained from 10:01:50), but the cooldown runs until 10:03:00. |
| 10:03:00 | 96 % | **`shedding_t2`**: `web`, then `api` are stopped. `db` keeps running. |
| 10:04:00 | 55 % | Calm; measuring. |
| 10:09:00 | 55 % | Calm for 5 minutes → **`recovering`**: `api` starts (tier 2, last stopped first). |
| 10:09:30 | 55 % | `web` starts. |
| 10:10:00 | 55 % | `batch` starts (tier 3). |
| 10:10:30 | 55 % | `report` starts. |
| 10:11:00 | 55 % | Cooldown since 10:09:00 elapsed → **`normal`**. Alert resolves. |

Had memory gone back above 65 % at 10:09:40, restores would have paused; above 85 %
for 60 s (and 2 minutes after 10:09:00), `batch` and `report` would be stopped
again.

## Tuning

- **Pick tiers first.** Shedding only helps if something is expendable. Mark batch
  workers, previews and internal tools `expendable`; keep `critical` for what
  everything else depends on. A node with only critical services never sheds.
- **Leave headroom between the levels.** The gap between the tier 3 trigger and the
  recovery level is the hysteresis band: too narrow (say 85 % / 80 %) and the
  restored services push memory right back above the trigger. Aim for at least the
  memory of your largest expendable service.
- **Short sustains react faster but chase spikes.** Builds, backups and cron jobs
  cause short bursts; the sustain should outlast them. CPU bursts are common, so the
  CPU triggers are high by default and tier 2 never sheds on CPU alone.
- **The cooldown bounds how fast anything changes**, escalation included. Lower it
  if tier 2 must go sooner on a tiny node; raise it if you see shed/restore cycles.
- **The stagger** should cover a service's start-up memory peak (JVMs, migrations at
  boot), so the next restore sees the real steady state.
- **Memory limits** on containers make the ranking meaningful and keep one runaway
  service from taking the node before shedding reacts.
- To test a policy safely, `PUT` it with `enabled: false`, watch
  `GET /shedding/status` and the metrics, then enable it.

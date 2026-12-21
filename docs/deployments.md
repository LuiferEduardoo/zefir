# Deployments

Zefir deploys a new image of a service with **blue-green, zero-downtime
deployments**: the new release starts next to the live one, must pass readiness
probes, and only then receives traffic through an atomic proxy switch. A release
that never becomes ready never receives a single request.

## The state machine

Every deployment is a row in `deployments` that walks this state machine (pure code
in `zefir_domain::DeployMachine`). Each transition is persisted together with a
progress event (`deployment_events`) before the next step starts.

```mermaid
stateDiagram-v2
    [*] --> Queued
    Queued --> Pulling
    Pulling --> Migrating: migrate_cmd set
    Pulling --> StartingCandidate
    Migrating --> StartingCandidate
    StartingCandidate --> Probing
    Probing --> CuttingOver
    CuttingOver --> Draining
    Draining --> Succeeded
    Queued --> RollingBack
    Pulling --> RollingBack
    Migrating --> RollingBack
    StartingCandidate --> RollingBack
    Probing --> RollingBack
    CuttingOver --> RollingBack
    RollingBack --> Failed
    Succeeded --> [*]
    Failed --> [*]
```

| State | What the agent does |
|---|---|
| `queued` | The deployment holds the service's **deploy lock**: at most one unfinished deployment per service (a partial unique index). A second request gets `409 Conflict`. |
| `pulling` | Ensures the project (and edge) networks, pulls the image (`pull_policy`, default `always`) and records its registry digest (`repository@sha256:…`). |
| `migrating` | Only if the service has a `migrate_cmd`: runs it to completion in an ephemeral container of the **new image**, with the service's environment (including secrets) and networks. A non-zero exit code aborts the deployment. |
| `starting_candidate` | Starts the new release in a container named `zefir-<project>--<service>-<id>` (distinct from the live one), on the same networks. |
| `probing` | Requires `healthy_threshold` (default **3**) consecutive successful readiness checks, one per second, within `readiness_timeout` (default **120 s**). A candidate that exits fails immediately. |
| `cutting_over` | Atomically switches the Caddy route's upstream to the candidate (`PATCH /id/<route>/handle/0/upstreams`), then records the candidate as the live instance and the release as deployed. |
| `draining` | Waits `drain_delay` (default 2 s) for requests already proxied to the old container, then stops it gracefully (`SIGTERM`, `SIGKILL` after the service's `stop_grace`, default **20 s**) and removes it. |
| `succeeded` | The new release is live. Old images are pruned (see below). |
| `rolling_back` → `failed` | See [Automatic rollback](#automatic-rollback). The error is stored on the deployment. |

Deploying always runs the service: a stopped service is started by its next
deployment. A service stopped by Priority Shedding is never deployed until the node
recovers.

### Readiness

The readiness check is the service's probe:

- **HTTP**: `GET http://<container-ip>:<port><path>` must answer `2xx` or `3xx`
  (redirects are not followed) within the probe `timeout`.
- **TCP**: a connection to `<container-ip>:<port>` must be accepted.

The port is the probe's `port`, or the service's public port. A public service
without a probe gets a TCP probe on its public port; an internal service without a
probe only needs its container to keep running. The agent probes container
addresses directly from the host, so the candidate is checked before Caddy ever
sends it traffic.

## Automatic rollback

Any failure before the cutover completes (pull error, failed migration, candidate
crash, readiness timeout, proxy error during the switch) moves the deployment to
`rolling_back`:

1. the candidate and any migration container are removed;
2. if the cutover had started, the live-instance record and the Caddy route are
   pointed back at the previous container;
3. the deployment ends `failed`.

The previous container is **never touched** before the cutover succeeds, so it keeps
serving throughout. A release that failed is never marked deployed and is not a
rollback target.

## Manual rollback

Rolling back means **deploying a previous release again**. Each deployed release
records the digest its image resolved to, and a rollback deploys that digest, so it
runs exactly the bytes that ran before even if the tag moved. Rollback targets are
the last `K` deployed releases of the service (`K = 5` by default). A rollback is an
ordinary blue-green deployment (`triggered_by = rollback`): it is probed, cut over
and drained like any other.

## Crash recovery

The live container of each service is recorded on the node (`service_instances` in
`agent.db`) at cutover, before the old container is drained. When the agent starts,
it recovers every unfinished deployment before accepting new ones:

- every container of the service other than the live one (orphaned candidates and
  migration containers) is removed;
- if traffic had already been cut over to the new release, the deployment completes
  as `succeeded`;
- otherwise the route is pointed back at the live container and the deployment ends
  `failed` (`interrupted by an agent restart`).

## Image pruning

After each successful deployment the agent removes:

- images of this service's older releases that are not among the last `K` deployed
  releases of **any** service and not used by any live container;
- dangling (untagged) images labeled `dev.zefir.managed=true`.

Only image references Zefir itself recorded in a release are ever removed, never
with force: Docker refuses to delete an image a container (of any owner) still uses.
Unrelated images on the host are never touched.

## Zero downtime and HTTP versions

Switching an upstream is a Caddy configuration change. Caddy applies it gracefully,
and the end-to-end test (`cargo test -p zefir-agent -- --ignored`) hammers the route
with concurrent HTTP/2 clients during a v1 → v2 deployment and a failed deployment,
and asserts that every single request succeeds.

Caddy 2.11 does, however, reset a few **HTTP/1.1** connections that are in flight
while *any* configuration change is applied (this was measured with the same test
using HTTP/1.1 clients; it is unrelated to the deployment itself, since reloads that
keep the same backend show it too). Browsers and HTTP/2 clients are unaffected; for
HTTP/1.1-only API clients, retrying idempotent requests on connection resets is
recommended.

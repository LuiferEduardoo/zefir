# Monitoring & alerts

Zefir watches the node and its services without Prometheus or Grafana: the agent
samples metrics, probes services and follows Docker events; the Control Plane turns
what the agent sees into alerts and sends them to Telegram, Discord or Slack.

```
            agent (runtime truth)                         Control Plane
 ┌──────────────────────────────────────────┐   ┌──────────────────────────────────┐
 │ metrics loop   /proc, statvfs, docker    │   │ MonitoringHub                    │
 │   → ring buffer (1 h) + 1-min rollups    │   │   events → alerts                │
 │   → disk alarms                          │──▶│   dedupe · cooldown · rate limit │──▶ Telegram
 │ health loop    HTTP/TCP probes           │   │   → alert history (cp.db)        │──▶ Discord
 │ crash watcher  Docker event stream       │   │   heartbeat-lost detection       │──▶ Slack
 │ heartbeat      every 5 s                 │   │   live bus → GET /api/v1/events  │
 └──────────────────────────────────────────┘   └──────────────────────────────────┘
        └── ExternalHeartbeat → Healthchecks.io / Cloudflare Worker (dead man's switch)
```

Everything runs inside `zefir-control serve --with-agent` and stops cleanly on
`SIGTERM`. The agent reports through the `ControlLink` seam (in-process today, gRPC
with remote agents in M6). All timings are [configurable](configuration.md#monitoring).

## Metrics

**Host** (every `sample_interval_secs`, default 5 s), read from `/proc` and
`statvfs` (set `monitoring.proc_root` to `/host/proc` when Zefir runs in a container
with the host's `/proc` mounted):

| Metric | Source |
|---|---|
| `cpu_percent` | `/proc/stat` delta between samples (`idle + iowait` is idle) |
| `memory_used_bytes`, `memory_total_bytes`, `memory_percent` | `/proc/meminfo`: used = `MemTotal − MemAvailable` |
| `load_1`, `load_5`, `load_15` | `/proc/loadavg` |
| `net_rx_bytes_per_sec`, `net_tx_bytes_per_sec` | `/proc/net/dev` delta, physical interfaces only (`lo`, `veth*`, `docker*`, `br-*` and other bridges are skipped so container traffic is not counted twice) |
| `disk_used_percent:<mount>`, `disk_used_bytes:<mount>` | `statvfs` of each `monitoring.disk_mounts` entry (default `/`); percent of the space usable by non-root users, like `df` |
| `cpu_user_percent`, `cpu_system_percent`, `cpu_iowait_percent`, `cpu_steal_percent` | `/proc/stat` delta, percent of all CPU time: user = `user + nice`, system = `system + irq + softirq` |
| `memory_cached_bytes`, `swap_used_bytes`, `swap_total_bytes` | `/proc/meminfo`: `Cached + Buffers`; `SwapTotal − SwapFree` |
| `net_rx_bytes_per_sec:<interface>`, `net_tx_bytes_per_sec:<interface>` | `/proc/net/dev` delta of each physical interface (the first 8 by name) |
| `disk_read_bytes_per_sec`, `disk_write_bytes_per_sec` | `/proc/diskstats` delta, summed over whole physical disks (partitions, `dm-*`, `md*`, loop and RAM devices are skipped so nothing is counted twice); absent when the file cannot be read |
| `processes`, `processes_running` | the `running/total` field of `/proc/loadavg` (processes and threads) |
| `open_fds` | `/proc/sys/fs/file-nr` (allocated minus free handles); absent when unreadable |

All of these are small reads of files the kernel keeps current: no process scan,
no extra syscall per process. Rates are `0` on the first sample after a start.

**Services**: the live container of every running service, through Docker stats
(only Zefir-managed containers): `cpu_percent` (of one core), `memory_usage_bytes`
(without page cache), `memory_limit_bytes`, `memory_limit_percent` (usage in
percent of the limit, which is the host's memory when the container has none),
`net_rx_bytes`, `net_tx_bytes`, `block_read_bytes`, `block_write_bytes`
(cumulative counters, charted as rates), `pids`, and `restarts` (Docker's restart
count, from one `inspect` of the container per sample).

Series are keyed by name end to end (agent, wire, storage, API), so the new
series need no schema change; an older agent simply does not report them and
the dashboard leaves their charts out.

Each sample is also handed, in memory, to the
[Priority Shedding](shedding.md) loop: host metrics are read once per interval, and
the shedder ranks services by their `memory_usage_bytes`. Shed services are not
sampled (they are not running).

**Storage**: the last hour of raw samples stays in memory (`ring_buffer_secs`);
every minute is rolled up (min/avg/max) into `agent.db` (`metric_rollups`) and kept
for `rollup_retention_days` (default 7) — an hourly task deletes older rows. Query
them with [`GET /api/v1/metrics/host`](api.md#monitoring) (or
`/api/v1/nodes/{node}/metrics` for one node of a fleet): ranges that start within
the last hour return raw samples, older ranges return 1-minute rollups (force one
with `resolution=raw|1m`).

## Health checks

Every running service with a probe is checked on **its own** probe interval:

- HTTP probe: `GET <path>` must answer 2xx/3xx within the timeout;
- TCP probe: the port must accept a connection;
- public services without a probe get a TCP probe on their port; internal services
  without a probe are not health-checked.

State per service: `unknown → healthy | unhealthy`. A service becomes **unhealthy**
after `unhealthy_threshold` consecutive failures (default 3) and **healthy** again
after `healthy_threshold` consecutive successes (the recovery threshold, default 3).
A stopped container counts as a failure. Services that are stopped, **shed** (the
agent's own shed list, see [shedding](shedding.md)), never deployed or **being
deployed** are skipped — auto-restart never resurrects a shed service; after a deployment the new container
starts over from `unknown`.

Every node monitors the services it runs: `GET /api/v1/health` reads the
default node, `/api/v1/nodes/{node}/health` one node, and a service's
`instances` (`GET` of the service) show its health on each of its nodes.

Optional **auto-restart** (`monitoring.auto_restart = true`): an unhealthy service is
restarted, then again with exponential backoff (30 s, 60 s, … up to 10 min) while it
stays unhealthy. Each attempt raises a `service_restarted` alert.

## Crash loops

The agent follows the Docker event stream. An unexpected exit (`die` not preceded by
a `kill`/`stop` within 30 s — Zefir's own stops, restarts and deploy drains send
those) counts as a crash. **5 crashes within 10 minutes** (configurable) start a
crash loop and raise one alert; it is not repeated until the loop ends, which
happens after a full window without a crash. Migration containers are ignored.

## Disk usage

Each watched mount point raises a `disk_usage` warning above
`disk_threshold_percent` (85 %) and resolves only once usage falls to
`disk_clear_percent` (80 %): the hysteresis stops a disk hovering at 85 % from
flapping.

## Heartbeats

**Agent → Control Plane.** The agent sends a heartbeat every
`heartbeat_interval_secs` (5 s). A node silent for `heartbeat_missed` intervals
(3) raises `heartbeat_lost`; the next heartbeat resolves it. `GET /api/v1/nodes`
lists every node with its last heartbeat (`heartbeat`), next to its session
status. In all-in-one mode this catches a stuck
agent; with remote agents (M6) it catches dead nodes.

**External dead man's switch.** If the whole server (or Zefir) dies, nothing is
left to send an alert — so Zefir pings an external service that alerts when the
pings **stop**. Set `heartbeat.url` (or `ZEFIR_HEARTBEAT_URL`); pings go every
`heartbeat.interval_secs` (30 s) ± a random jitter, failures are logged without the
URL (it usually embeds a secret).

### Healthchecks.io

1. Create a check with **period** 1 minute and **grace** 2 minutes.
2. Copy its ping URL and configure it:

   ```toml
   [heartbeat]
   url = "https://hc-ping.com/your-check-uuid"
   interval_secs = 30
   ```

3. Add Telegram, Discord, Slack or e-mail integrations in Healthchecks.io itself:
   they must not depend on the server being watched.

### A minimal Cloudflare Worker

A Worker with a KV namespace bound as `BEATS`, a secret `TOKEN`, a variable
`DISCORD_WEBHOOK` and a cron trigger (`*/1 * * * *`). Zefir sends no custom
headers, so the token travels in the (secret) URL path:

```js
export default {
  // Zefir pings GET https://<worker>/beat/<node>/<token>
  async fetch(request, env) {
    const [, beat, node, token] = new URL(request.url).pathname.split("/");
    if (beat !== "beat" || !node || token !== env.TOKEN) {
      return new Response("forbidden", { status: 403 });
    }
    await env.BEATS.put(node, Date.now().toString());
    return new Response("ok");
  },
  // Every minute: alert on nodes silent for more than 2 minutes.
  async scheduled(event, env) {
    const { keys } = await env.BEATS.list();
    for (const { name } of keys) {
      const last = Number(await env.BEATS.get(name));
      if (Date.now() - last > 120_000) {
        await fetch(env.DISCORD_WEBHOOK, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ content: `Zefir node ${name} is silent` }),
        });
      }
    }
  },
};
```

```toml
[heartbeat]
url = "https://zefir-beats.example.workers.dev/beat/prod-1/<token>"
```

## Alerts

The Control Plane's `MonitoringHub` turns agent events, deploy results and
heartbeat checks into alerts. Each alert has a **kind**, **severity**, optional
**node** and **service**, a **message** and a **fingerprint** identifying the
condition (for example `service-down:<node>:<service id>`).

| Kind | Severity | Raised when | Resolved when |
|---|---|---|---|
| `service_down` | critical | health checks fail `unhealthy_threshold` times in a row | health checks pass `healthy_threshold` times |
| `crash_loop` | critical | ≥ N crashes within the window | a full window without a crash |
| `heartbeat_lost` | critical | a node misses `heartbeat_missed` heartbeats | its next heartbeat |
| `disk_usage` | warning | a mount exceeds `disk_threshold_percent` | it falls to `disk_clear_percent` |
| `deploy_failed` | critical | a deployment fails with no previous release live | — (one-off) |
| `deploy_rolled_back` | warning | a deployment fails and the previous release keeps serving | — (one-off) |
| `backup_failed` | warning (critical for a restore) | a backup failed, was skipped or was lost, or a restore failed (see [backups](backups.md)) | — (one-off) |
| `service_restarted` | warning (critical if the restart failed) | auto-restart attempted | — (one-off) |
| `shedding` | warning | Priority Shedding stops services (the message lists every shed service; escalating to tier 2 while firing is deduplicated) | the controller is back to normal or an operator released everything (lists restored services) |
| `test` | info | `POST /alert-channels/{id}/test` | — |

Deploy alerts name the node the deployment ran on, local or remote
(`Deployment of shop/api on edge-1 rolled back`), and have one fingerprint per
node and service (`deploy:<node>:<service id>`): a rollout that fails on two
nodes raises two alerts. A deployment that fails at once because its node is
offline (`node offline`) is alerted the same way. A remote node's failure is
raised when its outbox reports it, so a failure that happened while the Control
Plane was down is alerted when the node reconnects.

**Noise control** (`[alerts]`):

- **dedupe**: a condition already firing is not raised twice;
- **cooldown** (`cooldown_secs`, 300): a condition that fires again within the
  cooldown after a notified firing is recorded but not notified (flapping); its
  resolution is not notified either;
- **rate limit** (`rate_limit` per `rate_window_secs`, 10 per hour) per fingerprint;
- **resolved notifications**: the end of a notified condition is always notified.

Every firing condition and one-off event is recorded in the alert history (`cp.db`
table `alerts`, `GET /api/v1/alerts`) with when it was notified or why it was
suppressed. On startup, alerts left open by a previous run are closed: conditions
are detected again from scratch.

## Notification channels

Channels are managed through the [API](api.md#alert-channels). Their configuration
(bot tokens, webhook URLs) is **sealed with the master key** like secrets and is
never returned; listings show a summary such as `chat -100123` or
`webhook on hooks.slack.com`. Each channel has a `min_severity` (default `warning`)
and can be disabled. Send a test with `POST /api/v1/alert-channels/{id}/test`.

### Telegram

1. Talk to [@BotFather](https://t.me/BotFather), `/newbot`, copy the token.
2. Add the bot to your group (or start a chat with it) and send a message.
3. Find the chat id: `curl https://api.telegram.org/bot<token>/getUpdates`
   (`message.chat.id`; group ids are negative).
4. Create the channel:

   ```bash
   curl -X POST "$ZEFIR/api/v1/alert-channels" -H "Authorization: Bearer $TOKEN" \
     -H 'Content-Type: application/json' -d '{
       "name": "ops-telegram",
       "config": { "kind": "telegram", "bot_token": "123456:ABC…", "chat_id": "-1001234567890" },
       "min_severity": "warning"
     }'
   ```

Messages are plain text (Bot API `sendMessage`), so nothing needs escaping.

### Discord

Server settings → Integrations → Webhooks → New webhook → copy URL:

```json
{ "name": "ops-discord", "config": { "kind": "discord", "webhook_url": "https://discord.com/api/webhooks/…" } }
```

Alerts are embeds colored by severity (green when resolved); mentions are disabled.

### Slack

Create an app → Incoming Webhooks → add to a channel → copy URL:

```json
{ "name": "ops-slack", "config": { "kind": "slack", "webhook_url": "https://hooks.slack.com/services/…" } }
```

Webhook URLs must be `https://` (plain `http://` is only accepted on loopback, for
local relays and tests).

## Live events

`GET /api/v1/events` streams metrics, health changes, crash loops, disk alarms,
node liveness and alerts as Server-Sent Events — the feed the dashboard (M5) uses.
The payloads are documented in the [API reference](api.md#live-events-sse).

## Logs

`GET /api/v1/projects/{project}/services/{service}/logs` streams the output of a
service's live container as Server-Sent Events (`log` events, then one `end`).
For a service on several nodes it merges every node's output (or one node's,
with `?node=`), and each line names its node. The
agent owns runtime truth: it resolves which container is live and reads its stdout
and stderr from Docker, with Docker's timestamp on every line. `since` is
honored to the millisecond (Docker itself filters by whole seconds).

The Control Plane keeps log streaming cheap: at most 32 streams at once (`503`
beyond), lines over 16 KiB truncated, and Docker is read only as fast as the client
consumes the stream. A client disconnecting drops its stream, which closes the
Docker request and frees its slot; a shutdown of the server ends every stream. See
the [API reference](api.md#logs) for the query and payloads.

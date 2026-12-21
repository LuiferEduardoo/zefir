# Configuration

`zefir-control` reads a TOML file (`--config FILE`, `ZEFIR_CONFIG`, or
`/etc/zefir/zefir.toml` when it exists), then applies `ZEFIR_*` environment
variables, which win.

```toml
listen = "127.0.0.1:8443"
data_dir = "/var/lib/zefir"
master_key_file = "/etc/zefir/master.key"
naming_prefix = "zefir"

[caddy]
admin_socket = "/run/zefir/caddy/caddy-admin.sock"
acme_email = "ops@example.com"

[deploy]
pull_policy = "always"
readiness_timeout_secs = 120
probe_interval_ms = 1000
drain_delay_secs = 2
retained_releases = 5
```

| Option | Environment | Default | Description |
|---|---|---|---|
| `listen` | `ZEFIR_LISTEN` | `127.0.0.1:8443` | HTTP API address. Serve it behind TLS if it is not loopback. |
| `data_dir` | `ZEFIR_DATA_DIR` | `/var/lib/zefir` | Holds `cp.db` and `agent.db`. |
| `master_key_file` | `ZEFIR_MASTER_KEY_FILE` | `/etc/zefir/master.key` | Base64 32-byte key, mode `0600` (refused otherwise). |
| — | `ZEFIR_MASTER_KEY` | — | The key itself (base64); takes precedence over the file. |
| `naming_prefix` | `ZEFIR_NAMING_PREFIX` | `zefir` | Prefix of Docker resources and Caddy route ids. |
| `caddy.admin_socket` | `ZEFIR_CADDY_ADMIN_SOCKET` | `/run/zefir/caddy/caddy-admin.sock` | Caddy Admin API Unix socket (recommended). |
| `caddy.admin_url` | `ZEFIR_CADDY_ADMIN_URL` | — | TCP Admin API; **loopback `http://` only**, exclusive with the socket. |
| `caddy.acme_email` | `ZEFIR_ACME_EMAIL` | — | Let's Encrypt account email. |
| `caddy.acme_ca` | `ZEFIR_ACME_CA` | Let's Encrypt | ACME directory URL. |
| `caddy.internal_tls` | — | `false` | Use Caddy's internal CA (private networks, tests). |
| `deploy.pull_policy` | `ZEFIR_PULL_POLICY` | `always` | `always`, `if-missing` or `never`. |
| `deploy.readiness_timeout_secs` | `ZEFIR_READINESS_TIMEOUT_SECS` | `120` | Time a candidate has to pass its readiness probes. |
| `deploy.probe_interval_ms` | — | `1000` | Time between readiness probes. |
| `deploy.drain_delay_secs` | — | `2` | Delay between cutover and stopping the old container. |
| `deploy.retained_releases` | `ZEFIR_RETAINED_RELEASES` | `5` | Deployed releases kept per service (rollback targets; images never pruned). |

Logging: `ZEFIR_LOG` takes a `tracing` filter (default `info`, for example
`zefir_agent=debug,info`), and `ZEFIR_LOG_FORMAT=json` switches to JSON lines. Logs
go to stderr.

## Commands

```bash
zefir-control keygen --out /etc/zefir/master.key     # once; back it up
zefir-control token create --name github-actions     # prints the token once
zefir-control serve --with-agent                      # all-in-one mode
```

`serve` without `--with-agent` runs the API only; deploys and start/stop answer
`503` until remote agents arrive (M6). With `--with-agent` the process talks to the
local Docker daemon and Caddy, and on startup recovers deployments interrupted by a
previous crash before it accepts requests. On `SIGTERM`/`Ctrl-C` it stops accepting
requests and waits for running deployments to finish.

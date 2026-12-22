# CLI

`zefir` is the command-line client of the Control Plane: it lists, deploys, rolls
back, starts and stops services, streams logs, manages secrets and shows health,
metrics, alerts and Priority Shedding. It is a token client of the
[HTTP API](api.md): everything it does, a script can do with `curl`.

## Quick path

1. Build it and create a token on the server (or in the dashboard, Settings → API
   tokens):

   ```bash
   cargo build --release -p zefir-cli          # ./target/release/zefir
   zefir-control token create --name laptop --scope deploy
   ```

2. Save the server and token in a profile. `login` checks the token with
   `GET /api/v1/auth/session` before writing anything; it prompts for the token
   (no echo) or reads it from standard input:

   ```bash
   zefir login --url https://zefir.example.com
   ```

3. Work:

   ```bash
   zefir ps                                     # every service, state and health
   zefir deploy shop/api --image ghcr.io/acme/api:1.5.0 --follow
   zefir logs -f shop/api
   ```

Services are always addressed as `<project>/<service>`. Every command has `--help`.

## Commands

| Command | What it does | Scope |
|---|---|---|
| `login`, `logout`, `whoami` | Save / forget a profile's token; show who the token is | `read` (`login`, `whoami`) |
| `config path\|show\|use <p>\|remove <p>` | Inspect profiles (tokens masked), set the default, delete one | — (local) |
| `projects` | List projects | `read` |
| `ps [PROJECT]` (= `services list`) | Services with state (`running`, `stopped`, `shed`), health, tier, image, port, domains | `read` |
| `services show P/S` | A service's configuration (env and secret **names** only) and health | `read` |
| `start\|stop\|restart P/S` | Lifecycle actions | `deploy` |
| `deploy P/S [-i IMAGE] [-f]` | Deploy an image; without `--image`, redeploy the configured one | `deploy` |
| `rollback P/S [--release ID] [-f]` | Roll back to the previous release, or to `ID` | `deploy` |
| `deployments list [P/S] [--limit N]` | Recent deployments (all services, or one) | `read` |
| `deployments show ID` | A deployment and its progress events | `read` |
| `releases P/S` | Rollback targets, newest first | `read` |
| `logs P/S [-f] [-n N] [--since 10m] [-t]` | Container output; `stdout` lines go to stdout, `stderr` lines to stderr | `read` |
| `secrets list SCOPE` | Secret keys of `project` or `project/service` | `read` |
| `secrets set SCOPE KEY [--stdin]` | Set a secret (value from stdin or a prompt) | `admin` |
| `secrets unset SCOPE KEY` | Delete a secret | `admin` |
| `health [P/S]` | Health of every monitored service, or one | `read` |
| `metrics [P/S] [--since 1h] [--resolution raw\|1m]` | Last / min / avg / max of each host (or service) metric over a range | `read` |
| `alerts list [--open] [--limit N]` | Alert history, newest first | `read` |
| `shedding status\|pause\|resume\|release-all` | Priority Shedding status and controls | `read` / `admin` |
| `events [--metrics]` | Live events (health changes, alerts, shedding…), one line each | `read` |

Remote nodes (`nodes`, `--node`) arrive with multi-server support (M6).

## Deploying from a script

`--follow` (`-f`) waits for the deployment to finish, printing each progress event
(UTC times), and sets the exit status:

| Outcome | Exit status |
|---|---|
| `succeeded` | `0` |
| `failed` (including a rollout that was rolled back) | `1`, with the deployment's error |
| `--timeout 10m` elapsed | `1`; the deployment keeps running on the server |

`--poll-interval` (default `1s`) sets how often the deployment is polled.
Stopping the CLI (Ctrl-C) never cancels a deployment.

```bash
ZEFIR_URL=https://zefir.example.com ZEFIR_TOKEN=$ZEFIR_TOKEN \
  zefir deploy shop/api --image "ghcr.io/acme/api:$GITHUB_SHA" --follow --timeout 15m
```

For CI, the [signed webhook](deployments.md#ci-github-actions) avoids storing an API
token in the pipeline.

## Secrets

Values are write-only. The CLI never prints one and never accepts one as an
argument (it would end up in the shell history and the process list): `secrets set`
reads standard input when it is not a terminal (or with `--stdin`), dropping one
trailing newline, and otherwise prompts without echo.

```bash
zefir secrets set shop/api DATABASE_URL            # prompts
printf %s "$DB_URL" | zefir secrets set shop DATABASE_URL
```

New values take effect at the next deployment.

## Configuration and profiles

Profiles live in `$XDG_CONFIG_HOME/zefir/config.toml` (default
`~/.config/zefir/config.toml`), written with mode `0600` in a `0700` directory:

```toml
default_profile = "prod"

[profiles.prod]
url = "https://zefir.example.com"
token = "zft_…"

[profiles.staging]
url = "https://zefir.staging.example.com"
token = "zft_…"
```

Every setting can be overridden per command; flags win over environment variables,
which win over the file:

| Flag | Environment | Meaning |
|---|---|---|
| `--config PATH` | `ZEFIR_CLI_CONFIG` | Configuration file |
| `--profile NAME` | `ZEFIR_PROFILE` | Profile [default: `default_profile`, else `default`] |
| `--url URL` | `ZEFIR_URL` | Control Plane URL (without `/api/v1`) |
| `--token TOKEN` | `ZEFIR_TOKEN` | API token |
| `--json` | — | Raw JSON output |

With both `ZEFIR_URL` and `ZEFIR_TOKEN` set, no configuration file is needed (CI).
The first profile saved by `login` becomes the default; `zefir config use NAME`
changes it. `logout` only forgets the token locally: revoke it in the dashboard if
it leaked.

## Output

Tables are aligned for reading; times are relative (`3m ago`) except progress and
log timestamps, which are UTC. `--json` prints the API's raw response instead (see
[api.md](api.md) for the shapes), with these exceptions:

| Command | `--json` output |
|---|---|
| `ps` / `services list` | The services of every listed project, each with an added `project` field |
| `deployments show` | `{"deployment": …, "events": […]}` |
| `deploy -f` / `rollback -f` | Only the final deployment |
| `logs`, `events` | One JSON object per line (`log` data; `{"event", "data"}`) |
| `start`, `stop`, `restart`, `secrets unset`, `logout`, `config use\|remove` | Nothing (the API answers `204`) |

## Errors

Every failure prints `error: …` on stderr and exits with status `1` (`2` for
invalid arguments). API errors show the status and the server's message, with a
hint for the common ones:

```text
error: 409 Conflict: a deployment is already running for this service
error: 403 Forbidden: insufficient scope: admin required
hint: the token lacks the required scope (read < deploy < admin): …
```

`503` from `health`, `metrics`, `alerts` or `shedding` means no agent is attached or
monitoring is disabled; `ps` and `services show` then show health as `-`.

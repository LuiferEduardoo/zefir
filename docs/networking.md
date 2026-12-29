# Networking, domains and TLS

How Zefir connects services to each other and to the internet, and how it drives
Caddy. Status: implemented in milestone M1 (`zefir-adapters::docker`,
`zefir-adapters::caddy`, `zefir-agent::ServiceManager`).

## Topology

```
                    internet (80/443)
                           │
                 ┌─────────▼─────────┐
                 │   Caddy (edge)    │  automatic HTTPS, one route per service
                 └─────────┬─────────┘
   zefir-edge ─────────────┼──────────────────────────────────────
                   ┌───────┴──────┐                ┌──────────────┐
                   │ shop--api    │                │ blog--web    │   public services
                   └───────┬──────┘                └──────┬───────┘
   zefir-p-shop ───────────┼─────────────    zefir-p-blog ┼──────────
                   ┌───────┴──────┐                ┌──────┴───────┐
                   │ shop--db     │                │ blog--redis  │   internal services
                   └──────────────┘                └──────────────┘
```

| Network | Members | Purpose |
|---|---|---|
| `zefir-edge` | Caddy + every **public** service | Caddy reaches upstreams by container name. |
| `zefir-p-<project>` | every service of the project | Siblings reach each other by **service name** (a DNS alias), e.g. `db:5432`. |

## Isolation model

- **Internal services** (`Exposure::Internal`, the plan's `expose=false`: databases,
  caches, workers) join **only** their project network. They never join
  `zefir-edge`, never get a proxy route, and never publish a host port.
- **Public services** (`Exposure::Public { port }`) join their project network and
  `zefir-edge`, and are reachable from the internet only through Caddy, on the
  hostnames assigned to them.
- **No service container publishes host ports.** Only infrastructure (Caddy) does.
- **Projects are isolated from each other**: separate bridge networks. Two public
  services of different projects share `zefir-edge`, so they can reach each other's
  HTTP port; put anything sensitive behind an internal service.
- **Optional no-egress projects**: a project with `internal_network = true` gets a
  Docker `internal` network (no route to the outside world). Its internal services
  have no internet access at all; its public services still have egress through
  `zefir-edge`.
- Domains can only be attached to public services (validated in the domain).
- An [imported Compose file](compose.md#names-and-networks) follows the same model: its
  `ports` are not published and its networks become the one of the project. If all of
  them are `internal`, the project gets `internal_network = true`.

## Names and labels

Names come from `zefir_domain::naming::ResourceNaming` (prefix `zefir` in
production; tests use `zefir-test-<random>`):

| Resource | Name |
|---|---|
| Edge network | `zefir-edge` |
| Project network | `zefir-p-<project>` |
| Service container | `zefir-<project>--<service>` (blue-green candidates add `-<instance>` in M2) |
| Caddy route `@id` | `zefir-svc-<project>--<service>`, and `…:1`, `…:2` when the service needs several |

Project and service names are slugs of at most 20 characters without `--`, so the
double hyphen is an unambiguous separator and every container name stays a valid
63-character DNS label (Caddy dials upstreams by container name).

Every container and network Zefir creates is labeled:

| Label | Value |
|---|---|
| `dev.zefir.managed` | `true` |
| `dev.zefir.project` | project name |
| `dev.zefir.service` | service name (containers) |
| `dev.zefir.service-id` | service id (containers) |
| `dev.zefir.tier` | `critical` / `normal` / `expendable` (containers) |

The Docker adapter refuses to start, stop, remove, inspect, stream logs or stats of,
or join a network that lacks `dev.zefir.managed=true` (`RuntimeError::NotManaged`),
lists and streams events only for labeled containers, and prunes images only through
a mandatory label filter. Zefir never touches resources it did not create.

### Network cleanup

A project network is created on a node by the first deployment of one of the
project's services there (`ensure_network`), and removed by the agent when a
service removal leaves it unused: after removing a service's containers
(deleting the service or the whole project, or the service leaving the node
through a placement change), the agent removes `zefir-p-<project>` if

- no managed container (running or stopped, of any service) is attached to it, and
- no deployment into the project is running on that node.

Otherwise the network is kept and the reason is logged at `info` level. Docker
refuses to remove a network another (unmanaged) container is still attached to;
that refusal, like any other failure, is logged as a warning and never fails the
removal. Removing a missing network succeeds, so deleting a project removes its
network on every node that ran one of its services, and repeating it is
harmless. The shared `zefir-edge` network is never removed.

Networks left behind by Zefir versions before this cleanup (projects deleted
earlier) can be removed by hand: `docker network rm zefir-p-<project>`.

## Caddy integration

Zefir drives Caddy exclusively through its [Admin API](https://caddyserver.com/docs/api)
and treats Caddy's config as a **cache of the agent's desired state**: every call is
idempotent, `ProxyGateway::reconcile` can rebuild all routes from scratch, and the
agent's [route keeper](#route-keeper) puts back routes that Caddy lost.

### Managed configuration

`CaddyGateway::bootstrap` loads (via `POST /load`) a config with one HTTP server,
preserving any routes already present. Every agent (embedded or remote) runs it
at startup and waits for Caddy while its Admin API does not answer (the
container restarting, or not up yet at boot): it logs a warning per attempt
and retries after 1 s, doubling up to 30 s, until Caddy answers or the process
is stopped. A configuration Caddy rejects ends the startup instead.

```json
{
  "admin": { "listen": "<configured admin address>" },
  "apps": {
    "http": { "servers": { "zefir": { "listen": [":443"], "routes": [ … ] } } },
    "tls": { "automation": { "policies": [
      { "issuers": [{ "module": "acme", "email": "ops@example.com" }] }
    ] } }
  }
}
```

Caddy's automatic HTTPS obtains certificates for every hostname in the routes and
adds the HTTP→HTTPS redirect on port 80 by itself. For tests and private networks the
issuer can be `{"module": "internal"}` (Caddy's local CA).

### Routes

Each service with domains gets a route, identified by `@id`:

```json
{
  "@id": "zefir-svc-shop--api",
  "match": [{ "host": ["shop.example", "www.shop.example"] }],
  "handle": [{ "handler": "reverse_proxy", "upstreams": [{ "dial": "zefir-shop--api:8080" }] }],
  "terminal": true
}
```

A service that matches several paths, or both exact and wildcard hosts, gets one
Caddy route for each of those groups, all with the same handler: they stand in
different places of the [order](#order). The first keeps the `@id` above and the
others add `:1`, `:2`…:

```json
{
  "@id": "zefir-svc-shop--api:1",
  "match": [{ "host": ["shop.example"], "path": ["/api", "/api/*"] }],
  "handle": [{ "handler": "reverse_proxy", "upstreams": [{ "dial": "zefir-shop--api:8080" }] }],
  "terminal": true
}
```

All of them are written in the same request, so a cutover switches every path of
a service at once.

When a service is stopped (or shed, M4) the first handler of its routes becomes a maintenance
response: `static_response` with status `503`, `Retry-After: 30`.

| Operation | Admin API calls |
|---|---|
| Bootstrap | `GET /config/`, then `POST /load` only if something changed |
| Upsert or remove a service's routes, switch its upstreams | `GET …/servers/zefir/routes`, then `PATCH …/routes` with the whole new list, only if it changed |
| List routes (ids, or ids and contents) | `GET /config/apps/http/servers/zefir/routes`, filtered by the `zefir-svc-` prefix |

A change of a route sends the `Etag` it read back as `If-Match`: if the Control
Plane, the agent, a migration or a person changed the list in between, Caddy
answers `412` and Zefir computes the change again on the new list (up to 5
times), so nobody's change is lost.

#### Order

Caddy uses the first route that matches, so every write puts the whole list in
this order, whatever service was deployed last:

1. service routes for exact hostnames, longer paths first and the whole host last;
2. every route that is not a service's (the dashboard, a migration's fallback,
   your own), in the order they have;
3. service routes for wildcard hostnames, in the same way.

So `/api/v2` wins over `/api`, `api.example.com` wins over `*.example.com`
whatever their paths, and a service on `*.example.com` never receives the
traffic of the dashboard's host. Routes whose `@id` does not start with the managed prefix are never
listed, modified or removed, but one you add for a hostname of a service is only
reached if that service has no route for it.

### Route keeper

Caddy is a cache, so a Caddy that starts from an empty configuration (its
`zefir-caddy-config` volume deleted, a configuration loaded over the Admin API,
a container started without `--resume`, a manual `docker rm`) must not leave
services unrouted until their next deployment. Every agent (the embedded one of
`zefir-control serve --with-agent` and every remote `zefir-agent`) runs a
**route keeper** (`zefir_agent::routes::RouteKeeper`) at start and every 15
seconds:

1. One `GET …/servers/zefir/routes` (`ProxyGateway::list_routes`): the managed
   routes and their contents. A route whose JSON is not exactly what Zefir
   writes (a hand edit), or that is out of [order](#order), counts as different.
2. For every service of the node, the route it should have, exactly as a route
   sync would write it: to its live container (the current blue/green colour),
   the `503` maintenance response when it is stopped, shed or never deployed,
   none when it is internal or has no domains.
3. The domain's `routing::plan_route_repairs` keeps only the differences:
   create missing routes, replace different ones, remove routes of services that
   should have none. Nothing is written when everything matches. Before creating
   a route the server is bootstrapped, since an empty Caddy has none.

Every repair is logged (`service route repaired in the proxy`, with the
service, the repair and the new target). The keeper never fights other writers:
services being deployed or recovered are skipped until the next check, and a
repair is applied under the agent's route write lock only if no route write
(start, stop, shed, restore, route sync, cutover) and no deployment touched the
service since the check started. Routes outside the `zefir-svc-` prefix (the
dashboard, the migration's fallback) are never listed, and a managed route of
a service the agent does not know is left alone. The Docker integration test
`the_route_keeper_restores_routes_after_caddy_loses_its_configuration`
(`crates/zefir-agent/tests/deploy_e2e.rs`) wipes a real Caddy and checks that
the proxying, maintenance and shed routes come back.

Two routes of Zefir's own live outside that prefix (`CaddyGateway::upsert_host_route`:
nothing is sent when it is already as wanted and in [order](#order)):

- `zefir-dashboard`: the Control Plane's dashboard and API on the host of
  `auth.public_url` (`[dashboard] publish`, see
  [dashboard](dashboard.md#access-on-a-domain)). A `headers` handler sets
  `Strict-Transport-Security`, then `reverse_proxy` dials the Control Plane's
  proxy socket (`unix//run/zefir/control/http.sock`, inside the Caddy
  container). The Control Plane re-asserts it every 15 seconds and bootstraps
  the server first when it is missing, so it survives a Caddy restart. No
  service may use that host. `zefir install --domain` (and the one-line
  install) enables it ([installation](installation.md#from-a-release-installsh)):
  the dashboard is then on `https://<domain>/`, with a Let's Encrypt
  certificate issued by Caddy's automatic HTTPS.
- `zefir-nginx-fallback`: during a [migration](migration.md) from Docker +
  nginx, the hosts nginx still serves.

`reverse_proxy` sets `X-Forwarded-For` from the TCP peer and ignores the
client's own `X-Forwarded-*` headers (no `trusted_proxies`); the integration
test `crates/zefir-control/tests/dashboard_route.rs` checks it, together with
HSTS, unbuffered Server-Sent Events and the restart healing, against the Caddy
image of the tests (`zefir_adapters::test_support::CADDY`).

### Atomic upstream switching

A cutover replaces the upstreams of every route of the service with one `PATCH`
of the route list, a single config
change. Caddy builds the new config and swaps it in; requests already in flight
finish on the previous upstream. This is the cut-over primitive of the blue-green
deploys in M2 (start candidate → probe → switch → drain old). It is covered by the
integration test `crates/zefir-adapters/tests/caddy_gateway.rs`, which switches
traffic between two live containers over HTTPS.

## Domains and TLS in production

1. Point an `A`/`AAAA` record for each hostname at the node running Caddy.
2. Open ports 80 and 443 (ACME HTTP-01 and TLS-ALPN-01 challenges need them).
3. Configure an ACME account email (`TlsIssuer::Acme { email, .. }`).
4. Attach the hostname to a public service; the route is published and Caddy obtains
   the certificate on its own.

Hostnames are validated and normalized (lowercase, no trailing dot, no IP addresses
or single-label names). A domain, which is a hostname with or without a path, can
belong to only one service (unique in `service_domains`).

### Sharing a hostname by path

A domain can be written `host/path`, so an API and its frontend can share a
hostname: `shop.example` on the service `web` and `shop.example/api` on `api`.

- `/api` and everything below it goes to `api`; the rest, `/apix` included, to
  `web`. A longer path wins: `/api/v2` on a third service takes its part.
- The hostname is chosen before the path: a service on `a.example.com` wins over
  one on `*.example.com/api`.
- **The path is not removed.** `api` receives `/api/users`, not `/users`:
  configure the application's base path.
- A path is lowercase letters, digits, `.`, `_`, `~` and `-` between slashes, up
  to 200 characters. Uppercase is lowered and one trailing slash dropped: Caddy
  ignores the case of paths, so `/API` and `/api` are the same.
- A service that is stopped, shed or not deployed yet answers `503` on its own
  paths only. When it is deleted, its paths go back to the service of the bare
  hostname.
- One certificate serves the hostname, however many services share it.
- Services that share a hostname must have the same
  [placement](multi-server.md#sharing-a-hostname).
- Choosing a service by its path is not access control, and services on one
  hostname share cookies and storage: see
  [security](security.md#services-that-share-a-hostname).

## Admin API exposure

The Caddy Admin API can reconfigure all routing, so it must never be reachable by
services:

- Never publish it on a public interface.
- **Default and required in production:** a Unix socket in a host directory
  (for example `/run/zefir/caddy/`) bind-mounted into the Caddy container, and no
  TCP admin listener at all:

  ```bash
  docker run -d --name zefir-caddy --network zefir-edge \
    -p 80:80 -p 443:443 -p 443:443/udp \
    -v /run/zefir/caddy:/run/zefir \
    -v zefir-caddy-data:/data -v zefir-caddy-config:/config \
    -e 'CADDY_ADMIN=unix//run/zefir/caddy-admin.sock|0666' \
    caddy:2.11 caddy run --resume
  ```

  The Control Plane (`--with-agent`) then uses
  `caddy.admin_socket = "/run/zefir/caddy/caddy-admin.sock"`
  (`AdminEndpoint::Unix`). The `|0666` suffix sets the socket's file mode:
  Caddy creates it as root, and the `zefir` user must connect, so the
  **directory** keeps everyone else out: `/run/zefir/caddy` with mode `0750`,
  owned by `root:zefir` (and recreated so at boot by `tmpfiles.d`, see
  [security](security.md#caddy-admin-api)). `--resume` restarts Caddy from the
  configuration it autosaved in `/config`, so routes survive a restart (and
  when that configuration is lost, the agents' [route keeper](#route-keeper)
  and the Control Plane's dashboard route put the routes back).
  `zefir install` recreates a `zefir-caddy` started by an older installer
  without `--resume` (see
  [installation](installation.md#what-it-changes)). The
  integration test `admin_api_over_a_unix_socket` exercises this setup.
- A TCP admin listener inside a Caddy container on `zefir-edge` (`0.0.0.0:2019`)
  is reachable by every public service container on that network. Only the
  integration tests use it, for convenience; `zefir-control` refuses a TCP admin
  endpoint that is not a loopback address.

The Docker socket is likewise only ever accessed by the agent.

## Known limitations

- [`zefir install`](installation.md#what-it-changes) sets up the `zefir-caddy`
  container (socket mode `0666` inside `/run/zefir/caddy`, `0750`
  `root:zefir`) and the `zefir-edge` network, unless ports 80/443 are held by
  another server; the node installer [`install.sh`](multi-server.md#install-script)
  run without a terminal installs only the agent. The command above is the
  manual equivalent.
- Siblings reach a service by its project-network alias (its service name). During
  a deployment the live container and the candidate both carry the alias, so
  siblings may already reach the candidate while it is being probed.
- The prefix of a [domain with a path](#sharing-a-hostname-by-path) is never
  removed: the application must serve it.
- A request for a hostname that no service has whole, under none of its paths,
  gets Caddy's empty `200`: attach a service to the bare hostname.

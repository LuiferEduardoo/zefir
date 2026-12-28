# 0012 — Path routing

**Status: IMPLEMENTED (2026-12-28, units 1 to 6). The owner approved the scope and asked for the implementation; the design was reviewed by the orchestrating session, not by the owner. In particular, the owner has not individually approved the rule that services sharing a host need the same placement. Third of four plans: user roles (0010), database backups (0011), path routing, Docker Compose import (0013).**

## Context

A domain is a whole host, and a host belongs to one service, so an API and its
frontend cannot share `shop.example`. What exists (read on 2026-12-28, commit
`c88ad08`):

- **Route**: `ProxyRoute { id, hosts, target }` becomes one Caddy route per
  service, `zefir-svc-<project>--<service>`. A cutover patches
  `/id/<id>/handle/0/upstreams`.
- **Order**: a new route goes to index 0, or to the end if any of its hosts is a
  wildcard. Replacing a route keeps its position. Nothing checks the order later.
- **Route keeper**: every 15 s it compares each service's route with
  `parse_route`, which accepts only what Zefir would write, and repairs
  differences. It does not look at positions.
- **Storage**: `service_domains.hostname` is `UNIQUE`; no table references
  `service_domains`. Remote agents store each service as JSON in
  `desired_services.spec`, and both that JSON and protobuf **ignore unknown
  fields**.
- **API**: `domains` is a list of strings, passed through unchanged by the CLI
  and the dashboard, which links each one as `https://{domain}`.

**A defect this plan fixes.** The dashboard's host is refused only when a domain
*equals* it. A service on `*.example.com` published before the dashboard's route
is created (after Caddy lost its configuration, for example) stands first in the
list and receives the traffic of `zefir.example.com`. Found by reading the code
and reproduced against a real Caddy in unit 1.

### Checked in Caddy

The [`path` matcher](https://github.com/caddyserver/caddy/blob/v2.11.9/modules/caddyhttp/matchers.go)
was read at v2.11.9, the version of the local `caddy:2.11` image, and tried in a
throwaway container. With `"path": ["/api", "/api/*"]` before a route for the
whole host:

| Request | Goes to |
|---|---|
| `/api`, `/api/`, `/api/x`, `/api?x=1` | `/api` |
| `/API/X`, `/%61pi/x`, `/api%2Fx`, `//api/x`, `/admin/../api/x`, `/foo%2f..%2fapi/x` | `/api` |
| `/apix`, `/api;v=1`, `/api.`, `/api%20` | the whole host |
| `/api/../admin`, `/api/%2e%2e/admin`, `/api%2f..%2fadmin` | the whole host |
| `/api/..%5cadmin` | `/api` |

The matcher ignores case, decodes, merges slashes and resolves dot segments
**only to choose the route**: the service receives the original path. `/api*` would
match `/apix`, so it is never used. `*`, `%` and `{` have a meaning in patterns.

Also checked there:

- `GET` of a config path returns an `Etag`; `PATCH` with a stale `If-Match` is
  refused with `412`.
- A host that appears in two routes gets one certificate (internal issuer;
  `autohttps.go` collects hosts in a set, whatever the issuer).
- A request that matches a host but none of its paths gets an **empty `200`**.

## Scope

In scope: domains written `host/path`; services sharing a host; ordering by
specificity; the gate for old agents; API, dashboard texts, docs and tests.

Out of scope:

- **Stripping the prefix.** The service receives `/api/users`, not `/users`.
  Stripping needs an option per domain, which a list of strings cannot hold, and
  breaks redirects, links and cookies of applications that do not know their
  prefix. Many frameworks accept a base path. It can be added later without
  changing anything here.
- Regular expressions, wildcards inside a path, routing by header or method.
- Access control by path (see Security).
- Paths in catalog templates (`${domain}` is a hostname) and in `zefir migrate`.
- A `404` page for unclaimed paths of a host. The docs say to attach a service to
  the bare host.

## Behaviour

- `shop.example` on the service `web` and `shop.example/api` on `api`: `/api` and
  everything below it goes to `api`, the rest to `web`. `/api/v2` on a third
  service wins over `/api`.
- The host is chosen first, then the path: `a.example.com` wins over
  `*.example.com/api`. If only `a.example.com/api` exists, the other paths of
  `a.example.com` go to a service on `*.example.com`.
- A stopped, shed or never deployed service answers `503` on **its own** paths
  only. `web` stopped does not affect `/api`, and the opposite.
- When a service is deleted or loses a path, those requests go to the next most
  specific match, usually the service of the bare host.
- Existing domains behave as before.

## Design

### Domain

- `RoutePath`: starts with `/`, at most 200 characters, segments of
  `[a-z0-9._~-]+`. Uppercase is lowered, since Caddy ignores case: `/API` and
  `/api` are the same path and cannot belong to two services. One trailing slash
  is dropped. Refused with a reason: empty segments (`//`), segments made only of
  dots, `*`, `%`, `{`, `?`, `#`, spaces and anything not ASCII.
- `RouteMatch { host: Hostname, path: Option<RoutePath> }` parses and prints
  `host` or `host/path`; `host/` is `host`. `None` is the whole host.
- `ServiceDomain` gains `path`. `ProxyRoute.hosts` becomes a sorted list of
  `RouteMatch` without duplicates.
- Specificity: exact host before wildcard, then longer path first. Two entries
  that tie never match the same request, so the order is total where it matters.

### Caddy routes

One route per service is not enough: with `web` on `x.example` and `y.example/api`,
and `api` on `y.example` and `x.example/api`, no order of two routes is right. A
service gets **one Caddy route per path and kind of host** (exact or wildcard):

```json
{
  "@id": "zefir-svc-shop--api:1",
  "match": [{ "host": ["shop.example"], "path": ["/api", "/api/*"] }],
  "handle": [{ "handler": "reverse_proxy", "upstreams": [{ "dial": "zefir-shop--api:8080" }] }],
  "terminal": true
}
```

The first group (whole host, exact, if there is one) keeps today's `@id`; the
others add `:1`, `:2`, … `RouteId` does not allow `:`, so an id is never
ambiguous. A service without paths that does not mix exact and wildcard hosts
keeps exactly the JSON it has today, so upgrading rewrites nothing for it.

The `ProxyGateway` port keeps its shape, with one `ProxyRoute` per service. The
adapter turns it into Caddy routes and back.

### Order

Every change of a service route becomes the same operation:

1. `GET …/servers/zefir/routes` with its `Etag`.
2. A pure function returns the new list: the service's routes replaced, then
   everything **arranged**: exact-host service routes by specificity, then the
   routes that are not a service's (dashboard, nginx fallback, foreign ones) in
   their current order, then wildcard service routes by specificity.
3. If the list changed, `PATCH …/routes` with `If-Match`. On `412`, start again,
   up to 5 times.

- Order never depends on which service was deployed last.
- `switch_upstreams` changes every route of the service in **one** `PATCH`, so a
  cutover stays atomic with several routes. It still fails with `RouteNotFound`,
  or `409` in maintenance. Caddy already rebuilds its whole configuration on any
  change, so the cost is the same.
- The dashboard and fallback routes are inserted by the same operation instead of
  appended, before the wildcards. This fixes the defect above.
- `If-Match` is needed because the Control Plane, the agent and `zefir migrate`
  all write to this list. A hand edit made in between is not lost either.

**Repair.** `list_routes` groups Caddy routes by service. A service reads back
only if rendering what was parsed gives the same JSON **and** its routes are where
arranging the list would put them. Otherwise the keeper sees a difference and
writes, which arranges the whole list. A wrong order, a missing group or a leftover
one is therefore repaired within 15 s, after a restart or a manual edit.

`proxies_host`, which `zefir migrate` uses to check a cutover, counts only routes
for the whole host.

### Certificates and DNS

Nothing changes: Caddy asks for one certificate per host, however many services
share it. The only DNS check is the installer's, for the dashboard's domain.

### Several nodes

Each node has its own Caddy and knows only its own services. If `web` and `api`
shared a host from different nodes, DNS would choose the node and `/api` would
silently reach `web` on one of them. So **services that share a host must have
the same placement**; no placement counts as the default node. Another placement
is refused (`409`), both when adding the domain and when moving a service. The
placements are compared, not the nodes they select today, so changing a node's
tags cannot separate the services later.

To move services that share a host: detach the domain from all but one, move
them, attach it again. Forwarding between nodes would need its own plan.

### Storage

Control 0023 rebuilds `service_domains` with `path TEXT NOT NULL DEFAULT ''` and
`UNIQUE (hostname, path)`. The empty string means the whole host, because SQLite
treats two `NULL`s as different. Rows keep their ids, the foreign key to
`services` keeps its cascade, and the index on `service_id` is created again. The
statements were tried on SQLite with foreign keys on: rows kept, no violations.

**No agent migration**: the stored JSON gains `path_domains`, absent in older specs.

### Protocol and old agents

An old agent ignores fields it does not know, so a `path` inside the current
`ServiceDomain` message would turn `shop.example/api` into all of `shop.example`.
Two protections:

1. **Entries with a path travel apart**: `ServiceDefinition.path_domains`, a new
   message `ServicePathDomain` whose path is required. An old agent sees a service
   without those domains and publishes no route for them. The stored JSON does the
   same for an agent that was downgraded.
2. **Capability `path-routing`** in `Hello.capabilities`. While a placed node is
   connected without it, saving a service that has paths and deploying or rolling
   it back are refused (`409`, "update the agent").

A node that is offline cannot be asked: the change is accepted, since the first
protection holds. If it returns with an old agent, the Control Plane logs that the
paths are not served there. The embedded agent always supports paths.

### API, CLI and dashboard

- `domains` stays a list of strings and accepts `host/path`; responses return the
  normalized form. Repeated entries are merged after normalizing (today `a.com`
  and `A.com` in one request end in a `409`).
- `409` if the same host **and path** belong to another service, naming it, or if
  the placements differ. `400` for an invalid path, saying why.
- The dashboard's host is refused with any path, and the check at startup looks
  for any path too.
- CLI: no new option; `zefir services` prints what the API returns.
- Dashboard: the hint of the Domains field explains paths and that the prefix is
  not removed. English and Spanish. Links already work.
- `zefir migrate` still imports hosts only. The finding for other `location`
  blocks suggests adding `host/path` once nginx is gone.

### Security

- **Path routing is not access control.** Applications read paths in other ways
  than Caddy (`/api/..%5cadmin` and `/api;v=1` above). A service must protect
  itself, whatever its path.
- Services on one host share an origin: cookies, `localStorage` and scripts. Only
  services that trust each other should share one. The docs say both.

## Upgrade and downgrade

- **Upgrade**: a service that mixes exact and wildcard hosts, or whose route is out
  of order, is rewritten once by the keeper. The Control Plane is updated before
  the agents, and until a node is updated its services cannot get paths.
- **Agent downgraded**: paths stop being served, never widened, and requests under
  them go to the service of the bare host, if any. The old agent does not recognize
  a leftover `…:1` route: it stays with its last upstream until the agent is
  updated again.
- **Control Plane downgraded**: an older binary refuses to open a database with
  migration 0023, as with every migration before. This includes the updater's
  automatic rollback. Going back needs the copy of `cp.db` made before updating.

## Failures

- Caddy down or `412` five times: the write fails as today and the keeper retries.
- Caddy with an empty configuration: the keeper bootstraps it and creates every
  route, arranged.
- A cutover that fails leaves the previous list untouched, since it is one request.

## Tests

- Domain: parsing, normalizing and every refusal; specificity. A property test
  compares the arranged list with a direct "most specific match" on random entries.
- Adapter: render and parse round trip with several groups; today's JSON unchanged;
  arranging is idempotent and keeps foreign routes in order; misplaced routes do
  not read back; retry on `412`.
- Agent: the keeper repairs order and leftover groups; `503` only on a service's own
  paths; stored JSON and wire messages read by the previous schema yield no domain.
- Control: migration 0023 over existing rows; conflicts by host and path; dashboard
  host with a path; placements; capability missing, present and offline.
- Docker (`#[ignore]`, only `zefir-test-*` with `dev.zefir.test=true`), against the
  real Caddy of the tests:
  - the table of requests above, so a change in Caddy's matcher is noticed;
  - the crossed case of two services and two hosts;
  - redeploying only one service, wiping Caddy's configuration and shuffling the
    list by hand, checking the order after each;
  - requests in a loop on two paths during a cutover, without errors;
  - one certificate for a shared host; a wildcard service does not take the
    dashboard's host.

## Documentation

`networking.md` (routes, order, sharing a host, removal of the limitation),
`api.md`, `security.md`, `multi-server.md`, `dashboard.md`, `migration.md`,
`shedding.md` and `README.md`.

## Delivery

| Unit | Commit |
|---|---|
| 1 | `fix(adapters): keep Caddy routes ordered by specificity` (arranging, `If-Match`, exact and wildcard hosts apart, dashboard before wildcards) |
| 2 | `feat(domain): model domains with a path` (`RoutePath`, `RouteMatch`) |
| 3 | `feat(adapters): route by path in Caddy` (`ProxyRoute` with paths, several routes per service, parsing, Docker tests) |
| 4 | `feat(agent): serve path domains on remote nodes` (`ServiceDomain.path`, messages, stored JSON, capability, migration 0023) |
| 5 | `feat(control): accept host/path domains` (API, gate, placement rule) |
| 6 | `feat(web): explain path domains in the service form` |

Each unit builds, passes the tests and carries its own tests and docs. Unit 1 is
useful alone. No unit can lose a path silently: until unit 5 nothing accepts one.

### Deviations

- `ServiceDomain.path` was planned for unit 2 and migration 0023 for unit 5. Both
  are in unit 4: a field that the storage, the wire or the proxy ignored, even
  for one commit, would widen a path to the whole host.
- Naming the default node and leaving the placement out compare equal, so
  services that already run on the same node are not refused.

### Known limits

- The placement rule is checked before saving, not by the database: two saves at
  the same instant, adding the same host to services with different placements,
  could both pass. The next save of either is refused. The host and path
  themselves cannot be taken twice (`UNIQUE`).

## Not verified

- An ACME certificate for a shared host: only the internal issuer was tried.
- A real remote node running an older agent: covered by tests that decode with the
  previous schema.

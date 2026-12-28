# Migration from Docker + nginx

`zefir install` can take over a server that already runs containers behind
nginx: each selected container becomes a Zefir service (same image, same
volumes, same environment, its domains), Caddy takes ports 80 and 443 from
nginx, and nginx keeps serving the sites that were not migrated, behind
Caddy. Everything it changes is backed up first; `zefir migrate rollback`
undoes it and `zefir migrate finalize` removes the old containers.

## Quick path

```bash
# 1. See the plan without changing anything
sudo zefir install --mode all-in-one --migrate all --no-tui --dry-run

# 2. Migrate (interactive: pick the services on the Migration screen)
sudo zefir install
#    or unattended, by container name or project/service
sudo zefir install --mode all-in-one --migrate shop/api,blog --yes

# 3. Check the services, then either undo or finish
sudo zefir migrate rollback    # back to nginx and the old containers
sudo zefir migrate finalize    # remove the old (stopped) containers
```

## What is migrated

| Old container | Zefir service |
|---|---|
| Compose project (`com.docker.compose.project`) | project (`imported` without one); names become slugs (lowercase, `-`, at most 20 characters) |
| Compose service, else container name | service name (`-2`, `-3`, … when taken) |
| image (as configured) | image |
| port nginx proxies to | public port; no proxied port: internal service |
| `server_name`s of its nginx sites | domains (certificates are issued again by Caddy through ACME; old ones are not imported) |
| environment (without the image's own variables) | plain variables |
| variables that look like credentials | **secrets**, sealed by the Control Plane |
| root's `docker login` for the image's registry | a [registry credential](#private-images), unless Zefir has one |
| named volumes and bind mounts | the same volumes, mounted in place (never copied) |
| restart policy | Zefir's own restart behavior (a note when it differs) |
| a database with read-write data | the `stop-first` [deploy strategy](deployments.md#deploy-strategies) |

A variable looks like a credential when a `_`-separated word of its name is
one of `PASSWORD`, `PASS`, `SECRET`, `TOKEN`, `KEY`, `APIKEY`,
`CREDENTIALS`, `PRIVATE`, `SALT`, `DSN`, `AUTH`, `COOKIE`, `SIGNATURE`, …,
or its value is a URL with a password, a PEM block, a JWT or a well-known API
key prefix. A false positive only seals a value; a missed one stays a plain
variable you can seal later.

On an agent node, the services are placed on that node (`node:<name>`).

### Private images

Zefir's agent pulls through the Docker Engine API, which never reads
`~/.docker/config.json`: a container pulled from a private registry (a private
`ghcr.io` package) after `docker login` would fail to deploy with
`unauthorized`. So, after reaching the Control Plane and before the first
service, the migration imports root's `docker login` credentials
(`/root/.docker/config.json`) as [registry
credentials](deployments.md#private-registries):

- only for the registries the selected images are pulled from (images
  without a registry host are on `docker.io`), and only when Zefir has no
  credential for that registry yet (yours is never replaced);
- only plain `auths` entries (`auth`, or `username` + `password`); entries
  kept by a credential helper (`credsStore`, `credHelpers`, Docker Desktop's
  keychain) or holding an identity token are skipped;
- the summary shown before you confirm lists the registries; the progress
  lines and the final message name the registries imported, never a username
  or a password;
- a failure to read the file or to store a credential is reported and the
  migration continues (a private image then fails its deployment and that
  service is restored).

When the credential is not imported (a credential helper, another user's
`docker login`, a token you prefer to scope), add it before migrating:

```bash
zefir registries add ghcr.io --username <github-user>   # a token with read:packages
```

`zefir migrate rollback` keeps the imported credentials; remove them with
`zefir registries remove <host>` if you no longer need them.

## How candidates are classified

Discovery is read-only: `docker inspect` of every container Zefir does not
manage, and `nginx -T` on the host or `docker exec <container> nginx -T`
(for an image named `nginx`, `nginx-unprivileged` or `openresty`). A site
belongs to a container when its `proxy_pass` (directly or through an
`upstream`) reaches the container's published port, its address on a Docker
network, or its name or alias.

Each candidate gets **findings** (each with the exact directive and its
`file:line`); its class is the worst one:

| Class | Meaning | Examples |
|---|---|---|
| `ready` | Maps 1:1; findings are notes | one `location /` proxying to it; TLS (`ssl_*`), logs, timeouts, buffering, `gzip*`, `client_max_body_size`, `proxy_http_version`, `proxy_redirect off\|default`, the standard `Host`/`X-Real-IP`/`X-Forwarded-*` headers; an HTTP to HTTPS redirect (Caddy redirects); a renamed project or service |
| `needs_review` | Can be migrated, but something is not replicated or changes | see below |
| `unsupported` | Listed, never migrated | no image reference (built locally without a tag), an invalid image reference, `network_mode: host` or `container:…`, privileged, invalid mount names or paths, a bind mount the bind policy refuses (Docker socket, Zefir's state, system directories) |

### What needs manual review

| Finding | What to do |
|---|---|
| Other `location` blocks | Not replicated. Once nginx no longer serves the domain, give the service behind each one a [domain with a path](networking.md#sharing-a-hostname-by-path), such as `example.com/api`. It fits a `proxy_pass` that keeps the path; for one that removes it, or for regular expressions, change the application or keep the site in nginx. |
| `rewrite`/`return`/`if`/`error_page` | Rebuild the routing in the application, or keep the site in nginx. |
| `auth_basic`, `auth_request`, `allow`/`deny` | Access control is not replicated: protect the service another way. |
| Custom request or response headers (`proxy_set_header`, `add_header`, …) | Not replicated. |
| WebSocket headers (`proxy_set_header Upgrade`/`Connection`) | Flagged although Caddy proxies WebSockets without them: check the application still connects. |
| Static files (`root`, `alias`, `try_files`) | Caddy does not serve them: keep the site in nginx or serve them from a container. |
| Unresolved `include`, unknown directives | Not replicated. |
| `proxy_pass` over HTTPS or with a path; several container ports; a site routing to several containers; `listen` ports other than 80/443 | Only one plain-HTTP port per service is proxied. |
| `server_name`s that are not domains (`localhost`, IPs, regexes, `.example.com`) | Imported without those names. |
| A redirect elsewhere on a migrated domain | Not replicated. |
| A locally built image with no registry digest | Runs on this node only; a redeploy needs it rebuilt here. |
| Command or entrypoint overrides, `cap_add`, `extra_hosts`, devices, sysctls, other `pid`/`ipc`/`userns`/`runtime` modes | A Zefir service cannot set them. |
| A stopped container | Importing deploys and starts it. |
| Published host ports nginx does not use | Zefir publishes no host ports. |
| `network_mode: none`, tmpfs and other mount kinds | Imported as an internal service; those mounts are dropped. |
| Environment names Zefir refuses | Those variables are not imported. |
| A service name already taken in its project | Imported with a suffix (`-2`, …). |
| Read-write binds under `/etc`, `/usr`, … | Offered read-only. |
| A site nginx keeps that uses `$scheme` or `$https` | Behind Caddy, nginx sees plain HTTP: those become `http`. |

## The cutover

### Port hand-over (once, before any service)

Caddy takes 80/443; nginx keeps the sites that are not migrated yet (or at
all), in plain HTTP, where only Caddy reaches them:

| nginx runs | What changes |
|---|---|
| On the host | Every site's 80/443 `listen` becomes `<zefir-edge gateway>:<nginx-port>` (8080 by default, `--nginx-port`); a drop-in `/etc/systemd/system/nginx.service.d/zefir-migration.conf` starts nginx after Docker (that address only exists once Docker runs). |
| In a container that does not publish 80/443 | It joins the `zefir-edge` network and its sites listen on `<nginx-port>` inside it. |
| In a container that **publishes** 80/443 | Docker cannot unpublish a port: the container is stopped (restart policy `no`) and every site it serves on 80/443 must be migrated (the preflight names the others). Any failure rolls the whole migration back. |

Blocks that only redirect HTTP to HTTPS are commented out (Caddy redirects;
keeping them would loop). After `nginx -t` and a reload, Caddy starts on
80/443 with a **fallback route** (`zefir-nginx-fallback`) for the domains
nginx still serves: a plain reverse proxy to nginx that keeps `Host` and sets
`X-Forwarded-For`/`-Proto`/`-Host`. Caddy obtains their certificates, since
its route matches those hosts. Zefir's own routes take precedence, and agents
never touch the fallback route.

### Each service, in order

1. Create the project (reused if it exists) and the service **without its
   domains**; set its secrets. (Before the first service: the [registry
   credentials](#private-images) of the selected images.)
2. `stop-first` only: stop the old container (downtime starts).
3. Deploy, and wait for the deployment (at most 30 minutes).
4. Route its domains: Caddy now sends their traffic to the new container.
5. Blue-green only: stop the old container (the new one already serves).
6. Comment out its nginx sites, `nginx -t`, reload, update the fallback route.
7. Verify: no instance is `offline` or `shed`, and Caddy proxies each domain
   through a Zefir route.

| Strategy | Used for | Downtime |
|---|---|---|
| blue-green | everything else | none: the new container serves before the old one stops |
| `stop-first` | a database image (`postgres`, `mysql`, `mariadb`, `mongo`, `redis`, …) or a known data directory (`/var/lib/postgresql`, `/var/lib/mysql`, `/data/db`, …) with a read-write volume | from step 2 until the new container passes its probe; the summary states it |

A failure at any step **restores that service** (its Zefir service deleted,
never its volumes; the old container started with its restart policy; its
nginx sites back) and the migration continues with the next one. A Zefir
service that already exists is a failure, never overwritten.

Old containers are **stopped, not removed**: their restart policy becomes
`no`, so a reboot does not start them next to their Zefir service.

### When nginx serves nothing any more

The fallback route is removed and nginx is stopped and disabled
(`systemctl disable --now nginx`, else `nginx -s quit`; a container is
stopped with restart policy `no`). The summary says so before you confirm.
nginx counts as serving a domain while any of its sites has one, including
the sites an earlier migration moved behind Caddy.

### Migrating in several steps

You can migrate some services now and the rest later: run `zefir install
--migrate <name>` (or pick them on the Migration screen) again. A later
migration recognizes what the first one did from nginx's own files: every
`listen` it rebound carries `# zefir-migrate: was …`, for example

```nginx
listen 172.25.0.1:8080; # zefir-migrate: was `listen 80;`
```

and on such a host it:

- **does not hand ports 80/443 over again**: Caddy already holds them. The
  summary says "Caddy already holds ports 80/443: an earlier migration moved
  the sites nginx keeps to `<address>`", and the progress "nothing to hand
  over". The address of the first migration is kept (a different
  `--nginx-port` is ignored); the rebind preparation (the systemd drop-in or
  the edge network) is left as the first migration made it.
- **counts the rebound sites as served by nginx**: the fallback route keeps
  every domain nginx still serves (the ones migrated earlier are commented
  out already), minus the ones migrated now. nginx keeps running while any
  remains; it is stopped only when the last one moves.
- **comments out** the rebound sites of the services it migrates, like any
  other site.

Its rollback (`zefir migrate rollback --backup <its directory>`) restores the
state the first migration left, not the original one: nginx's files as they
were before it (still rebound), Caddy's fallback route with the domains nginx
served before it, nginx started again if it stopped it; Caddy keeps running
and the first migration's drop-in or edge network stays. To undo both, roll
back the later migration first, then the earlier one.

## Backups

Before anything changes, the migration writes
`<data_dir>/migration/<YYYYMMDDTHHMMSSZ>/` (`0700`, files `0600`, root):

```text
/var/lib/zefir/migration/20261223T042640Z/
├── nginx-T.txt            # the configuration as nginx saw it
├── files/etc/nginx/…      # the original of every nginx file holding a site
├── containers/<name>.json # docker inspect of every selected container
└── manifest.json          # what was done, rewritten after every step
```

`manifest.json` lets `rollback` and `finalize` work after a crash too
(abridged):

```json
{
  "version": 1,
  "started_at": "20261223T042640Z",
  "nginx": {
    "location": { "kind": "host" },
    "hand_over": "rebind",
    "listen": "172.18.0.1:8080",
    "dial": "172.18.0.1:8080",
    "fallback": true,
    "handed_over_before": false,
    "previous_fallback": [],
    "files": [{ "path": "/etc/nginx/sites-enabled/shop", "backup": "files/etc/nginx/sites-enabled/shop" }]
  },
  "edge_started": true,
  "services": [
    { "container": "shop-api-1", "project": "shop", "service": "api",
      "state": "migrated", "created": true, "stopped": true, "restart_policy": "unless-stopped" }
  ],
  "rolled_back": false
}
```

A service's `state` is `pending`, `migrated`, `restored` (it failed and was
put back) or `finalized`. On a [later migration](#migrating-in-several-steps)
`handed_over_before` is `true` (it did not prepare the rebind, so its rollback
leaves that alone) and `previous_fallback` lists the domains Caddy forwarded
to nginx before it.

## Rollback

```bash
sudo zefir migrate rollback                    # the latest migration
sudo zefir migrate rollback --backup /var/lib/zefir/migration/20261223T042640Z
sudo zefir migrate rollback --data-dir /srv/zefir --yes   # another data directory, no prompt
```

It prints the plan and asks (`--yes` is required without a terminal), then,
best effort and in this order:

1. deletes the Zefir services the migration created (containers and routes;
   volumes stay);
2. removes Caddy's fallback route (after a [later
   migration](#migrating-in-several-steps): routes the domains nginx served
   before it to nginx again instead);
3. stops Caddy if the migration started it (restart policy `no`, so nginx
   gets 80/443 back);
4. starts the old containers with their restart policies;
5. writes nginx's original files back, removes the drop-in or leaves the
   edge network;
6. starts or reloads nginx.

A step that fails is reported and the others still run; run the command
again once the cause is fixed. Registry credentials the migration imported
stay in Zefir (`zefir registries remove <host>`).

## Finalize

```bash
sudo zefir migrate finalize
```

Once the migrated services work, it removes their stopped old containers
(never forced, never with their volumes). Images and nginx's files stay. A
rollback after finalize cannot start those containers again (it says so).

## Reaching the Control Plane

The migration creates projects and services through the Control Plane's API:

- **All-in-one**: it creates its own admin API token,
  `zefir-control token create --name zefir-migration --scope admin --ttl-days 7`
  (run as the `zefir` user), and keeps it in
  `<data_dir>/migration/api-token` (`0600`, root) for `rollback` and
  `finalize`; a token that no longer works is replaced. It is never printed.
  [Revoke it](installation.md#known-limitations) when you are done.
- **Agent**: pass the Control Plane's API URL (`--url` or `ZEFIR_URL`) and an
  admin API token (`ZEFIR_TOKEN`); the enrollment token is never used for
  the API.

## Safety

- Volumes, images and nginx files are never deleted: nginx blocks are
  commented out (`# zefir-migrate:` on every changed line) and the originals
  are in the backup.
- Only the selected containers (and nginx and Zefir's Caddy) are ever
  stopped, started or removed.
- Secret values go to the Control Plane's API only (sealed there); they are
  never printed or logged, and the backup holds them only inside `docker
  inspect` output, protected by the directory's mode (`0700`, root).
- Every change made through the API is in the [audit
  log](security.md#audit-log) (as the `zefir-migration` token on
  all-in-one); host-side steps are printed and recorded in `manifest.json`.

## Limitations

- **Rollback leaves Zefir installed** with its Caddy stopped: free ports
  80/443 (or migrate again) to use it.
- **Partial Compose projects.** Migrated services do not join the old
  Compose network: a service that calls another by its Compose name breaks
  when only one of them is migrated. Migrate a project's services together.
- **`deploy_strategy` is not editable in the dashboard.** Change it through
  the API; a dashboard save keeps the current value.
- **`zefir migrate` prints its progress only at the end**, not step by step.
- **Included `listen`s.** A `listen` written in an included file is not
  rewritten (other sites may share it): the preflight refuses and names it.
- **Wildcard and regular-expression `server_name`s** are not covered by the
  fallback route.
- **A moved hand-over address.** A later migration refuses to run when
  Caddy would now reach nginx at another address than the one the first
  migration rebound its sites to (for example, the edge network was
  recreated with another gateway): move the `listen`s by hand, or roll the
  first migration back, and retry.
- **Not validated on a real host.** Tested with fakes and a Docker
  integration test (nginx in a container, a test Caddy, a fake Control
  Plane); never run on a VM with a host nginx and systemd, nor against a
  real Control Plane in agent mode.

## Troubleshooting

### A later migration stopped nginx

Zefir 0.2.0 did not recognize the sites a first migration had
moved behind Caddy: a second `zefir install --migrate` printed "nginx serves
no domain any more: stopped and disabled", removed Caddy's fallback route
(`zefir-nginx-fallback`), and the domains nginx still served went down. A
fixed version counts them (see [Migrating in several
steps](#migrating-in-several-steps)). To recover:

- **Upgrade and roll the later migration back**: `zefir migrate rollback
  --backup /var/lib/zefir/migration/<its directory>` undoes it (its services
  go back to their old containers and nginx) and starts nginx again. A backup
  made by 0.2.0 does not record the earlier fallback route, so re-create it
  as below.
- **Or fix it by hand**, keeping the migrated services:
  1. `sudo systemctl enable --now nginx` (an nginx container: `docker update
     --restart unless-stopped <name> && docker start <name>`);
  2. re-create the fallback route for the domains nginx still serves (its
     `server_name`s whose `listen` carries `# zefir-migrate: was`), dialing
     the address they listen on, through Caddy's Admin API socket:

     ```bash
     sudo curl --unix-socket /run/zefir/caddy/caddy-admin.sock \
       -H 'Content-Type: application/json' \
       -X POST localhost/config/apps/http/servers/zefir/routes \
       -d '{"@id":"zefir-nginx-fallback","match":[{"host":["kept.example.com"]}],
            "handle":[{"handler":"reverse_proxy","upstreams":[{"dial":"172.25.0.1:8080"}]}],
            "terminal":true}'
     ```

     (one host per domain nginx still serves; the next migration made with a
     fixed version sets the route to all of them again).

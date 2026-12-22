# Migration from Docker + nginx

> Draft (plan 0002, unit 27). Unit 28 completes it (what needs review, worked
> examples).

`zefir install` can take over a server that already runs containers behind
nginx: each selected container becomes a Zefir service (same image, same
volumes, same environment, its domains), Caddy takes ports 80 and 443 from
nginx, and nginx keeps serving the sites that were not migrated, behind
Caddy. Everything it changes is backed up first, and `zefir migrate rollback`
undoes it.

The candidates, their classification (`ready`, `needs_review`, `unsupported`)
and the planning rules are described in [installation](installation.md#migration-from-docker--nginx)
and in [plan 0002](plans/0002-multi-server.md#migration-from-docker--nginx).

## What is imported

| Old container | Zefir service |
|---|---|
| Compose project (`com.docker.compose.project`) | project (`imported` without one) |
| Compose service, else container name | service name |
| image (as configured) | image |
| port nginx proxies to | public port; no proxied port: internal |
| `server_name`s of its sites | domains (certificates are issued again by Caddy) |
| environment (without the image's own variables) | plain variables |
| variables that look like credentials | **secrets** (sealed by the Control Plane) |
| named volumes and bind mounts | the same volumes, mounted in place (never copied) |
| a database with read-write data | the `stop-first` [deploy strategy](deployments.md#deploy-strategies) |

On an agent node, the services are placed on that node (`node:<name>`).

## What happens

Before anything changes, the installer checks the migration (`preflight`):
`nginx -t` passes, the backup directory is writable, the rewrite of nginx's
files is possible, and, on an agent node, the API URL and token are set.

1. **Backup**, under `<data-dir>/migration/<UTC timestamp>/` (mode `0700`):
   `nginx-T.txt` (the configuration as nginx saw it), `files/…` (the
   original of every nginx file holding a site), `containers/<name>.json`
   (`docker inspect` of every selected container) and `manifest.json` (what
   was done so far, rewritten after every step).
2. **Port hand-over.**
   - nginx on the host: every site moves off ports 80/443 to
     `<zefir-edge gateway>:<nginx-port>` (8080 by default, `--nginx-port`),
     in plain HTTP; blocks that only redirect HTTP to HTTPS are commented
     out (Caddy redirects). A systemd drop-in
     (`/etc/systemd/system/nginx.service.d/zefir-migration.conf`) starts
     nginx after Docker, since that address only exists once Docker runs.
   - nginx in a container that does not publish 80/443: it joins the
     `zefir-edge` network and its sites move to `<nginx-port>` inside it.
   - `nginx -t`, reload, then Caddy starts on 80/443 with a route that
     forwards the domains nginx still serves to nginx (`Host` kept,
     `X-Forwarded-For`/`-Proto`/`-Host` set). Caddy obtains their
     certificates.
   - nginx in a container that **publishes** 80/443: Docker cannot unpublish
     a port, so the container is stopped (restart policy `no`) and every
     site it serves must be migrated (the preflight refuses otherwise). The
     sites are down until each service is deployed.
3. **Each service**, in order:
   1. create the project and the service (without its domains), set its
      secrets;
   2. `stop-first`: stop the old container (downtime starts);
   3. deploy it, and wait for the deployment;
   4. route its domains to it (Caddy now sends their traffic to the new
      container);
   5. blue-green: stop the old container (the new one already serves);
   6. comment out its nginx sites, `nginx -t`, reload, and update Caddy's
      route to nginx;
   7. verify: the service runs and Caddy proxies each of its domains.

   A failure at any step **restores that service**: its Zefir service is
   deleted (never its volumes), the old container starts again with its
   restart policy, its nginx sites come back, and the next service is
   migrated. With a stopped nginx container there is nothing to fall back
   to: one failure rolls the whole migration back.
4. **End**: when nginx serves no domain any more, Caddy's route to it is
   removed and nginx is stopped and disabled.

Old containers are **stopped, not removed**: their restart policy becomes
`no` so a reboot does not start them next to their Zefir service.

## Rollback and finalize

```bash
sudo zefir migrate rollback              # the latest migration
sudo zefir migrate rollback --backup /var/lib/zefir/migration/20261223T042640Z
sudo zefir migrate finalize              # remove the old containers
```

`zefir migrate rollback` lists what it will do and asks for confirmation
(`--yes` without a terminal), then, best effort and in this order: deletes the
Zefir services the migration created (containers and routes; volumes stay),
removes Caddy's route to nginx, stops Caddy if the migration started it (nginx
needs ports 80/443 back; its restart policy becomes `no`), starts the old
containers with their restart policy, writes nginx's original files back,
removes the drop-in or leaves the edge network, and starts or reloads nginx.
A step that fails is reported and the others still run; the command can be
run again.

After a rollback Zefir itself stays installed, without Caddy: free ports
80/443 (or migrate again) to use it.

`zefir migrate finalize` removes the stopped old containers of the migrated
services, after confirmation. Their volumes, images and nginx's files stay. A
rollback after finalize cannot start them again (it says so).

## Reaching the Control Plane

- **All-in-one**: the installer creates its own admin API token with
  `zefir-control token create --name zefir-migration --scope admin --ttl-days 7`
  (run as the `zefir` user) and keeps it in
  `<data-dir>/migration/api-token` (mode `0600`) for `rollback` and
  `finalize`; an expired one is replaced. It is never printed. Revoke it in
  the dashboard (API tokens) or with `DELETE /api/v1/tokens/{id}`, and delete
  the file.
- **Agent**: set the Control Plane's API URL (`--url` or `ZEFIR_URL`) and an
  admin API token (`ZEFIR_TOKEN`); the enrollment token is never used for
  the API.

## Safety

- Volumes, images and nginx files are never deleted: nginx blocks are
  commented out (`# zefir-migrate:` on every changed line), and the originals
  are in the backup.
- Only the selected containers (and nginx and Zefir's Caddy) are ever
  stopped, started or removed; `finalize` removes only stopped old
  containers, never with their volumes.
- A Zefir service that already exists is never overwritten.
- Secret values go to the Control Plane's API only (sealed there); they are
  never printed, logged or written to the backup except inside `docker
  inspect`, which the backup directory's mode (`0700`, root) protects.
- Every change made through the Control Plane is in its [audit
  log](security.md#audit-log) (as the `zefir-migration` token on an
  all-in-one server); the host-side steps are printed as they run and
  recorded in `manifest.json`.

## Limitations

- A migrated service reaches the containers that stay unmigrated only if they
  share a Zefir project network; a partial migration of a Compose project can
  break service-to-service names.
- A `listen` written in an included file shared by several sites is not
  rewritten: the preflight refuses and names it.
- Wildcard and regular-expression `server_name`s are not routed by Caddy's
  fallback route.

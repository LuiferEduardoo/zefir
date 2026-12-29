# Dashboard

The dashboard is a single-page application (SvelteKit, Svelte 5) in `web/`. Its
static build is compiled into the `zefir-control` binary and served on the same
listener as the [API](api.md): open `http://127.0.0.1:8443/` (or your
[TLS](security.md#transport) address). It uses only the public HTTP API; anything it
does can be scripted with an [API token](api.md#api-tokens).

## Features

| Page | What it does |
|---|---|
| Overview | Nodes (from [`/nodes`](api.md#nodes): session status and heartbeats, updated live), service health, open alerts, recent deployments and a live activity feed from [`/events`](api.md#live-events-sse). |
| Fleet | Every node: status, CPU, memory and fullest disk (updated live), agent version, certificate expiry, last contact. **Enroll a node** creates a one-time [enrollment token](multi-server.md#enrollment) and shows the install command once; unused tokens are listed and can be deleted. |
| Node | One node: session, heartbeats, certificate, tags (edit), the services placed on it, its service health and host metric charts; revoke a remote node. |
| Projects | Create and delete projects, list their services, manage project secrets. **Rename** on a project's page sets its display name (see below). **New service** offers **From image**, **From GitHub** (when [GitHub sources](#github-sources) are available), **Database** and **Catalog** (see [service catalog](#service-catalog)); **New from catalog** on the projects list opens the catalog, and **Import Compose file** the [Compose import](#compose-import). |
| Import Compose file | Paste a `docker-compose.yml`, read what it would become, solve what is in the way and create the project. See [Compose import](#compose-import). |
| Catalog | One-click [templates](catalog.md) for databases and self-hosted apps, each with its logo: search, category filter, a template's services and the form that creates a new project from it, then its generated secrets (shown once) and the progress of its deployments. See [service catalog](#service-catalog). |
| Service | For a service built from GitHub, a **Builds** section: its source (repository link, branch, Dockerfile, build context, deploy on push), the last commit, **Deploy latest commit** and the build history with **Redeploy this commit** (see [GitHub sources](#github-sources)). A **Connection** card for databases created from the catalog (see [service catalog](#service-catalog)). Start, stop, restart, deploy an image, roll back (to the previous or any release), optionally narrowed to some of its nodes or tags, edit the configuration (source: image or GitHub repository, tier, port, domains, environment, secret references, probe, migration command and container command (see [argument fields](#argument-fields)), volumes as `source:/target[:ro]` lines, [placement](multi-server.md#placement)), service secrets, rotate the webhook secret, delete. Shows its placement, each node's instance and its container command when set. Links to its logs, metrics and backups. |
| Service backups | A database service's [backup](backups.md) policies (what, where, when in UTC and on your clock, how many are kept), filled in from its image and variables; **Back up now**; and its history with **Restore**, **Delete** and, for a file that cannot be deleted, **Forget**. Restoring asks for the target, offers the safety backup and needs the target's name typed. |
| Backups | Recent backups and restores of every service, deleted ones included, updated live. |
| Deployments | Recent deployments of every service with their node; a deployment's page follows its progress until it finishes and, for a rollout on several nodes, shows every node's deployment and the rollout's status. When a migration or a candidate fails, the last lines of its output (secrets shown as `***`) appear under the event as a monospace block ([details](deployments.md#output-of-a-failed-step)). |
| Logs | Live output of a service's containers: every node merged (each line names its node) or one node, follow, last *n* lines, since, stream and text filters, truncated-line markers. |
| Metrics | Host charts (CPU and CPU by mode, memory, memory and swap, load, network and each interface when there are several, disk I/O, processes, open files, disk usage) and service charts (CPU, memory and its share of the limit, network, block I/O, PIDs, restarts) for 15 minutes to 7 days; raw ranges keep updating live. The host charts are the [default node's](api.md#choosing-a-node); another node's are on its Fleet page. |
| Shedding | [Priority Shedding](shedding.md) status, pause/resume, release all, and the policy override (or revert to the configuration file), on the [default node](api.md#choosing-a-node). |
| Alerts | Alert history (paginated, firing only) and Telegram/Discord/Slack channels: add, enable/disable, minimum severity, replace credentials, send a test, delete. |
| Settings | Your password and sessions (revoke the others), users and their [roles](#roles), API tokens, registries, Git sources, backup destinations, updates and the audit log. |
| Updates | Settings page for the [self-update](updates.md): the running and latest versions, the release notes (shown as plain text, never rendered as HTML), **Check now**, **Apply now** (with a confirmation; it also updates the nodes that lag), the last update of this server and its outcome, every node's agent (version and state), and the mode (`automatic`, `notify`, `off`) and maintenance window (UTC). Reading it needs `read`; the actions and the settings need `admin`. A banner on every page announces a newer release and links here. |
| Registries | Settings page for private container registry credentials (for example a `ghcr.io` token with `read:packages`), shared by every project: list (host, username, last update), add or replace, remove. The agent uses the credential whose host matches the image's registry (`docker.io` for images without one); changes apply at the next deployment. |
| Git sources | Settings page for [GitHub sources](github.md) (admin): **Connect GitHub** (personal account or an organization), the webhook URL, each connected App with its installations (account, type, repository selection, suspended) and **Install** / **Configure on GitHub**, **Sync** and **Remove**. See [GitHub sources](#github-sources). |
| Backup destinations | Settings page for the S3-compatible buckets of [backups](backups.md) (admin): add, edit, remove. The secret key is write-only, and asked for again when the endpoint, the bucket or the key id changes. |
| Build | One [build](github.md#4-push): status, branch, commit, trigger, duration, image and image id, its error, the live log (Server-Sent Events, followed until the build ends) and links to the deployments of the rollout it started. Reached from a service's build history. |

### Roles

Each user has a role, chosen when they are created (**Viewer** by default) and
changed with the selector of **Settings → Users**, except one's own:

| Role | Shown |
|---|---|
| Viewer | Every page except those that need an administrator, without the controls that change something |
| Operator | Also start, stop, restart, deploy, build, roll back and back up a service |
| Administrator | Everything |

What a role cannot do is not shown. The catalog, the Compose import and the settings pages for users,
API tokens, registries, Git sources, backup destinations and the audit log need an administrator: they
leave the menus, and opening one by its URL says so without asking the server for
anything. Everybody keeps **Account** (their own password and sessions) and can
read **Updates**. Viewers see every project with its logs: read
[what each role can see](security.md#users-and-sessions) before
creating one.

Hiding is a convenience: the server checks the role on every request. A changed
role applies to the user's next request, and the dashboard shows or hides the
matching controls once they reload it. The last administrator can be neither
demoted nor deleted.

### Project display names

A project has an immutable name (its slug, for example `shop`), used in URLs,
container and network names and webhook URLs, and an optional **display name**
(for example `Online Shop`) set when it is created or later with **Rename** on
its page. Wherever a project is named (the projects list, the project page
header, service breadcrumbs, and the deployments, health, shedding and node
tables) the dashboard shows the display name with the slug muted next to it, or
just the slug when there is none. Saving an empty display name removes it. Links
keep using the slug, so bookmarks never break. See
[`PATCH /projects/{project}`](api.md#projects) and `zefir projects rename`.

### Domains of a service

The **Domains** field takes hostnames (`shop.example`) and hostnames with a path
(`shop.example/api`), which let services
[share a hostname](networking.md#sharing-a-hostname-by-path). The path is not
removed from the request.

### Service catalog

**New service** on a project page offers three paths:

- **From image**: the service form, in this project (any container image).
- **Database**: the [catalog](catalog.md) filtered to the `database` category
  (`/catalog?category=database`).
- **Catalog**: every template (`/catalog`, also **New from catalog** on the
  projects list; it has no sidebar entry).

A template always creates a **new project** (see
[catalog](catalog.md#using-the-catalog)); to use a database from your own app,
add the app to the database's project with **From image**.

**The grid** shows a card per template: its name (never translated), category,
description in the dashboard's language (English when a template lacks the
translation) and whether it needs a domain. The search box matches every typed
word against the name, id, tags and the description in any language, ignoring
case and accents; the category filter narrows it further.

**A template's page** shows its description, notes, website and documentation
links, the services it creates (image, port, public or internal, dependencies)
and the names of the secrets it generates, then the form:

- **Project name**: the new project's slug (it must not exist).
- **Display name**: prefilled with the template's name.
- **Domain**: only for templates with a public service, and then required.
- **Node**: shown when there are several nodes; every service of the template
  runs on the chosen node (the default node otherwise).
- One field per template input, prefilled with its default (required when it
  has none; an email field for email inputs).

**After submitting**, the page shows:

- The **generated secrets, once**: name, value with a copy button and where each
  one is used (`db/POSTGRES_PASSWORD`). They exist only in that answer and in
  the page's memory: **I saved them, hide them** (or leaving the page) forgets
  them for good, and they are never written to browser storage. See
  [generated secrets are shown once](catalog.md#generated-secrets-are-shown-once).
- The **connection URLs** of database services, with `<password>` in place of
  the password and the project secret (`DB_URL`) that holds the full URL.
- The **progress** of each service in deploy order, from its latest deployment
  (polled every 2 s): waiting, in progress, succeeded or failed. Polling stops
  when every service succeeded, or when one failed and none is still deploying;
  after a failure the services depending on it are shown as not deployed (fix
  the cause and deploy them from their pages).
- A link to the new project.

**The Connection card** on the page of a catalog database shows its copyable
URL (with `<password>`), host and port, user, database, the service secret
holding the password, and the project secret (`<SERVICE>_URL`, for example
`DB_URL`) holding the full URL, which any other service of the project receives
by listing it in its secrets.

### Compose import

**Projects → Import Compose file** (`/compose`, administrators only) turns a
[Docker Compose file](compose.md) into a new project:

1. **File**: paste or choose the Compose file and, if it has one, its `.env`. After
   the first preview a box appears for each env file it names, and its profiles.
2. **Preview** asks the server; nothing is stored. What must be solved comes first,
   with its line, and the text stays editable next to it. Below, one card per service
   shows its image, command, volumes and warnings, and takes its domains, port and
   probe port. The switch of each variable says whether it is stored as a **secret**;
   the value of anything that looks like a credential is not shown.
3. **Paths of the server** each need their own checkbox. **Folders next to the file**
   can start as empty volumes.
4. Any change makes the preview stale: **Create project** is disabled until it is
   updated, because only what was previewed can be created. Decisions about something
   that is no longer in the file can be forgotten with one button.
5. Then the page follows the deployments, as for a [catalog template](#service-catalog).

The file and its values live only in the page's memory: leaving it forgets them. The
texts of the importer are translated by their `code`; one that this dashboard does not
know appears in English. `compose.test.ts` compares its messages with those of
`crates/zefir-domain/src/compose/finding.rs`.

### GitHub sources

Services can be built on the server from a GitHub repository (see
[GitHub sources](github.md)). The dashboard covers the whole flow:

- **Settings → Git sources** explains what is missing first: GitHub sources
  disabled (`[builds] enabled = false`), a Control Plane that cannot build, or
  no `auth.public_url` (then there is no **Connect GitHub** button). **Connect
  GitHub** asks the server for an App manifest and submits it to GitHub as a
  form (`manifest` field); GitHub sends the browser back to this page with
  `?github=connected|installed|unverified|error&reason=…`, shown as a notice in
  the dashboard's language. **Install** (**Configure on GitHub** once
  installed) opens GitHub's installation page; **Sync** refreshes the
  installations; **Remove** asks for confirmation (it is refused while a
  service builds from the App).
- **New service → From GitHub**, or **Source: GitHub repository** in a
  service's form: installation (by account), repository and branch pickers
  (loaded from the installation, the branch defaulting to the repository's
  default branch), Dockerfile path, build context, build arguments (one
  `KEY=value` per line), build secrets (secret keys) and **Deploy on push**
  (on by default). The image becomes optional. **From GitHub** and the source
  selector are shown only when `GET /api/v1/github` says GitHub sources are
  enabled and this Control Plane can build (and are hidden when it fails). Choosing **Image** on a GitHub service switches it
  back to images.
- **The service page** shows the source and the last commit, **Deploy latest
  commit** (builds the branch's head, then deploys it), and the build history
  (status, commit, trigger, image, times, **Redeploy this commit**), polled
  every 2 s while a build is queued or running.
- **The build page** (`/builds/{id}`) streams the log live and, once the build
  ends, shows its final status, its error and the deployments it started.

### Languages

The dashboard is available in **English** and **Spanish** (neutral Spanish). Pick
the language under **Settings → Account → Language**, or with the selector under
the sign-in and setup forms. The choice is saved in the browser (`localStorage`
key `zefir.locale`), so it applies to every account used in that browser; without
a saved choice the dashboard follows the browser's preferred languages and falls
back to English. Dates, relative times and numbers are formatted for the chosen
language with the browser's `Intl` APIs, and `<html lang>` follows it.

Messages written by the server (API error messages, deployment errors, audit
details, alert texts) stay in English, except those about a
[Compose file](#compose-import).

For contributors: messages live in `web/src/lib/i18n/messages/<area>.ts`, one
English object and its Spanish translation with exactly the same keys (a type
error otherwise, and `catalog.test.ts` checks keys and `{placeholders}` again).
Components call `t('area.key', { name })`, `tn('area.key', count)` for plurals
(`.one`/`.other` keys) and `tv('status', value)` for values returned by the API.
Spanish copy uses a neutral register: infinitives for actions ("Guardar",
"Crear servicio") and impersonal sentences, never *tú* or *usted*.

A light and a dark theme follow the system preference; the button at the bottom of
the sidebar switches between system, light and dark (remembered in the browser).

### Sidebar

The sidebar groups the pages in four sections, each item with an icon:
**Overview** (Overview, Fleet), **Workloads** (Projects, Deployments),
**Operations** (Metrics, Shedding, Alerts) and **Settings**. The current page is
highlighted (`aria-current="page"`); the catalog, the Compose import and build pages
highlight Projects, since they are opened from there.

There is no separate top bar: the sidebar also holds the logo, the live
connection status, the theme button, the signed-in user and **Sign out**. The
button next to the logo collapses it to a narrow column of icons, with the names
as tooltips, and expands it again (remembered in the browser).

On narrow screens (760 px and less) a slim top bar shows the logo, the live
status and a menu button (`aria-expanded`) that opens the sidebar as a drawer,
always with its labels. Escape closes it and returns the focus to the button;
following a link or clicking outside closes it too.

At the bottom, the running version (`Zefir v0.2.1`, from `GET /api/v1/update`'s
`current_version`, which every signed-in user can read) links to **Settings →
Updates**, with an **Update available** badge when a newer release can be
installed. Nothing is shown when the server does not answer.

## Argument fields

The **migration command** and the **container command** are argument vectors:
Docker runs the first argument as the program, without a shell. The dashboard
reads them in two ways:

- **One line** is split like a shell line: `npm run migrations:run:prod` becomes
  `npm`, `run`, `migrations:run:prod`. Single quotes keep everything literally,
  double quotes keep spaces (`\"` and `\\` escape inside them) and a backslash
  escapes the next character. Nothing is expanded: `$VAR`, `*` and `~` reach
  the program as typed (use `sh -c '…'` to get a shell).
- **Several lines** keep the older form: each line is one argument, as typed.

Below the box, each argument the server will receive is shown as a chip. A
program containing whitespace (for example the whole command on one line of a
multi-line value) is refused, by the form and by the API, because no such program
exists. Saved commands are shown back as one quoted line.

## Access on a domain

With `[dashboard] publish = true` the Control Plane publishes the dashboard and
the API on the host of `auth.public_url` through the node's Caddy, with a
Let's Encrypt certificate (see [configuration](configuration.md#dashboard)).
The one-line install and `zefir install --domain` write these settings
([installation](installation.md#from-a-release-installsh)); the domain's A
record must point to the server and ports 80 and 443 must be open:

```toml
[auth]
public_url = "https://zefir.example.com"

[proxy]
socket = "/run/zefir/caddy/control/http.sock"

[dashboard]
publish = true
```

- The route `zefir-dashboard` matches the host and proxies to the
  [proxy listener](security.md#transport), a Unix socket Caddy reaches through
  its `/run/zefir` mount (`unix//run/zefir/control/http.sock` by default,
  `dashboard.upstream`). It adds `Strict-Transport-Security: max-age=31536000`;
  plain HTTP redirects to HTTPS.
- The Control Plane asserts the route at start and every 15 seconds, so it comes
  back within one interval when Caddy lost its configuration (a container
  started without `--resume`, or a deleted `zefir-caddy-config` volume).
  Caddy unreachable is logged once and retried.
- No service may use the dashboard's host as a domain, not even a path of it:
  the API refuses it with `409`, and the Control Plane refuses to start while an
  existing service has one.
- Live events and logs (Server-Sent Events) stream through Caddy unbuffered.
- Everything else (sessions, CSRF, `Origin` check against `auth.public_url`) is
  unchanged. The public paths on the domain are those of the listener:
  `/healthz`, `/install.sh`, the deploy webhooks, `auth/status`, `auth/setup`,
  `auth/login` and the dashboard's static files.

The loopback listener (`127.0.0.1:8443`) stays for the CLI and SSH tunnels.

## Signing in

1. **First run.** While no user exists the dashboard opens the setup page. Paste the
   one-time setup token the installer printed at the end, or read it from
   `<data_dir>/setup-token` (`sudo cat
   /var/lib/zefir/setup-token`: mode `0600`, readable by root and the `zefir`
   user; the server log only says where it is; a restart writes a new one; the
   file is removed once a user exists) and choose the first administrator's username and
   password (12+ characters). `zefir-control user create` is the command-line
   alternative.
2. **Login.** A session cookie (`__Host-zefir_session`, or `zefir_session` with
   `auth.cookie_secure = false`) is set by the server; the dashboard keeps the CSRF
   token returned with the session in memory and sends it as `X-CSRF-Token` on every
   change. After 5 failed attempts the server answers `429`; the login form counts
   down the `Retry-After` delay.
   Browsers and password managers can fill and save the credentials: the fields use
   conventional ids, names and `autocomplete` tokens, and the form accepts values
   filled without keyboard events. The eye button in the password field shows what
   was typed until the form is submitted.
3. **Session end.** Any `401` (expired or revoked session) sends you back to the
   login page, which then returns you to the page you were on.

## Write-only values

The API never returns secret values, plain environment values, notification
credentials or token plaintexts, and neither does the dashboard:

- Secrets show `********`; setting a key again replaces its value.
- Environment variables of an existing service show names only. When you save the
  configuration, a variable left blank keeps its current value (it is sent as
  `null`); type a value to replace it, remove the row to delete it.
- A new API token and a rotated webhook secret are shown **once**, with a copy
  button.
- A node enrollment token is shown **once**, inside the install command
  (`curl -fsSL …/install.sh | ZEFIR_ENROLL_TOKEN=… sh -s -- --cp … --ca-sha256 …`,
  or `zefir-agent enroll --cp … --token … --ca-sha256 …` when the server has no
  `https://` `auth.public_url`), with a copy button. It is
  kept only in the open dialog: closing it (or leaving the page) forgets it; it
  is never written to browser storage. When the server has no
  `grpc.server_names` the command carries a placeholder `--cp` address to
  replace.
- The passwords and keys generated by a [catalog template](#service-catalog)
  are shown **once**, right after creating the project, with copy buttons; they
  are kept only in the open page, never in browser storage.
- Channel credentials can only be replaced, never read back.
- Registry passwords and tokens can only be replaced, never read back; the
  password field is cleared after every save.

## Building

The Rust build never requires Node.js: when `web/build` is missing, `zefir-control`
still compiles and its dashboard paths answer a `503` page explaining how to build
it (the API is unaffected).

```bash
cd web
npm ci              # exact versions from package-lock.json
npm run build       # writes web/build
cd ..
cargo build -p zefir-control --release   # embeds web/build into the binary
```

Rebuild `zefir-control` after rebuilding the dashboard: the files are embedded at
compile time (with `rust-embed`, in debug builds too).

Release builds set `ZEFIR_REQUIRE_DASHBOARD=1`, which makes the build fail instead
of falling back to the placeholder when `web/build/index.html` is missing (see
[development](development.md#release-builds)).

## Development

```bash
cargo run -p zefir-control -- serve --with-agent   # API on 127.0.0.1:8443
cd web && npm run dev                              # dashboard on http://localhost:5173
```

The Vite dev server proxies `/api` and `/healthz` to `ZEFIR_API`
(default `http://127.0.0.1:8443`), keeping the browser's `Host` header so the
server's `Origin` check passes, and streams Server-Sent Events unbuffered. Over
plain HTTP on `localhost` the `__Host-` cookie works in browsers; elsewhere set
`auth.cookie_secure = false` for development only.

| Command (in `web/`) | Does |
|---|---|
| `npm run check` | Type-checks the Svelte and TypeScript sources (`svelte-check`). |
| `npm run test` | Unit and component tests (Vitest; components are rendered with `svelte/server`). |
| `npm run build` | Production build into `web/build`. |

CI runs all three in the `web` job.

### Layout

```
web/src/
├── lib/
│   ├── api/          # typed client (CSRF, 401 hook, Retry-After), endpoints, types, SSE parsing
│   ├── charts/       # scales, ticks and SVG paths for the hand-written charts
│   ├── i18n/         # locale store, t()/tn()/tv(), English and Spanish message catalogs
│   ├── components/   # atoms → molecules → organisms (presentational, props in / events out)
│   ├── stores/       # session, live events, project display names, theme, toasts (Svelte 5 runes)
│   └── *.ts          # pure logic: forms → API bodies, metrics, logs, formatting
└── routes/
    ├── (auth)/       # login, first-run setup
    └── (app)/        # every page behind the session guard (containers: data and effects)
```

Pages are containers: they load data, subscribe to live events and call the API,
then hand plain data and callbacks to presentational components. Form logic lives in
plain TypeScript modules (`service-form.ts`, `shedding-form.ts`, …) with unit tests.
The dashboard has no runtime dependencies besides Svelte and SvelteKit: charts are
SVG drawn from `lib/charts/scale.ts`.

## Serving and security headers

`zefir-control` serves the build as the router's fallback, after every API route:

- Files under `/_app/immutable/` (content-hashed names) are cached for a year
  (`immutable`); `index.html` and other files are revalidated (`no-cache`, `ETag`).
- Any other `GET` path without a file extension gets `index.html` (client-side
  routing); a missing file or an unknown `/api/…` path is a `404`.
- Pages carry `Content-Security-Policy: default-src 'self'; script-src 'self'
  'sha256-…'` (the hash of the inline bootstrap script of `index.html`, computed at
  startup), `frame-ancestors 'none'`, `X-Frame-Options: DENY`,
  `X-Content-Type-Options: nosniff` and `Referrer-Policy: same-origin`. Styles allow
  `'unsafe-inline'` because Svelte sets `style` attributes; scripts never run
  inline code other than the hashed bootstrap.

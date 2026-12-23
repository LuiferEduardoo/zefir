# 0009 — GitHub sources and builds on the server

**Status: APPROVED (2026-12-23) by the owner ("connect with GitHub like Coolify", option C: each service chooses its source). Implemented (units 1–6 plus follow-up fixes); a real GitHub App round trip was not run (see Verification).**

## Context

Today a service always runs an image someone else built: CI builds it (GitHub
Actions), pushes it to a registry and calls the signed deploy webhook
(`POST /api/v1/hooks/deploy/{project}/{service}`, `docs/deployments.md`). The
owner wants the Coolify experience as a second option: connect GitHub once,
pick a repository and a branch, and every push builds the image **on the
server** and deploys it with the normal blue-green pipeline.

What exists (read on 2026-12-23, commit `512ffa9`):

- **Deploys** (`crates/zefir-control/src/app/deploys.rs`): `queue_image` records
  a `Release` (requested `image`, `digest` filled when it goes live) and a
  rollout of one deployment per placed node; `NodeAgent::deploy` runs the
  agent's `Deployer` (`crates/zefir-agent/src/deploy/mod.rs`). Its `Pulling`
  step pulls per `deploy.pull_policy` (default `always`) and resolves the repo
  digest; a rollback redeploys `Release::pinned_image()` (the digest when
  known). `Deployer::prune` removes images of releases beyond
  `retained_releases` (default 5) and dangling `dev.zefir.managed` images.
- **A locally built image cannot go through that step today**: with
  `pull_policy = "always"` the agent would try to pull `zefir-build/...` from
  Docker Hub and fail. Local images need an explicit rule.
- **Webhook** (`crates/zefir-control/src/webhook.rs`): HMAC-SHA256 over
  `timestamp.body`, constant-time compare, nonces stored in `webhook_nonces`.
- **Secrets at rest**: `SecretCipher` (XChaCha20-Poly1305 with associated data,
  `crates/zefir-adapters/src/crypto`), used by secrets, registry credentials
  (plan 0005) and the internal CA key. Values are write-only through the API.
- **Output redaction** (`crates/zefir-domain/src/output.rs`, plan 0008):
  `redact(text, secrets)` replaces every secret value, longest first.
- **Sessions** (`crates/zefir-control/src/http/auth.rs`): cookie
  `SameSite=Strict`, CSRF header plus `Origin` check on unsafe requests. A
  top-level navigation **from github.com back to Zefir carries no session
  cookie** (Strict), so OAuth-style callbacks cannot rely on the cookie.
- **Config**: `auth.public_url` gives the dashboard's public origin
  (`AuthOptions::public_origin`); nothing else knows the public URL.
- **Docker**: bollard 0.22 with default features. Verified in the moby source
  (`daemon/internal/builder-next/builder.go`, master): a BuildKit build through
  the Engine API honours `networkmode` (`default`, `host`, `none`), `shmsize`,
  `ulimits`, build args, labels and tags, and **ignores** `memory`,
  `memswap`, `cpuquota`, `cpuperiod` and `cpusetcpus` (only the classic
  builder applies them). A BuildKit build through the API needs a session
  (bollard feature `buildkit_providerless`), which is also how BuildKit secrets
  (`RUN --mount=type=secret`) are served.
- **Crypto available without new crates**: `aws-lc-rs` (already in the tree
  through rustls/rcgen) signs RSA PKCS#1 v1.5 SHA-256 (RS256);
  `rustls-pki-types` parses PEM.
- **Hardened unit** (`deploy/systemd/zefir-control.service`): user `zefir` in
  group `docker`, `NoNewPrivileges`, `ProtectSystem=strict`,
  `ReadWritePaths=/var/lib/zefir /run/zefir`, `PrivateTmp`. The build itself
  runs inside `dockerd`, so nothing new is needed from the unit; scratch files
  go under `/var/lib/zefir/builds`.

### Scope

In scope: a GitHub App created with the manifest flow and installed on an
account or organization; a per-service source (`image` | `github`); push
webhooks; builds with BuildKit on the server with logs (streamed, stored,
redacted); deploys of built images (pinned by image ID) with rollback; manual
triggers (API, CLI, dashboard); limits, queue, cleanup; docs and tests.

Out of scope (follow-ups): building on remote nodes, GitLab/Gitea/Bitbucket,
pull-request preview environments, build caches shared between nodes,
Git submodules and Git LFS objects (the tarball API does not include them),
GitHub Enterprise Server (configurable URLs, untested), Dockerfile-less
builds (Nixpacks/buildpacks).

## Design

### Overview

```text
 Settings → Git sources → "Connect GitHub"
   dashboard POSTs a manifest form to github.com/settings/apps/new?state=S1
   github.com → GET /api/v1/github/callback?code&state=S1   (public, state-checked)
       → POST api.github.com/app-manifests/{code}/conversions → app id, slug,
         PEM, webhook secret, client id/secret (sealed in cp.db)
   "Install" → github.com/apps/<slug>/installations/new?state=S2
   github.com → GET /api/v1/github/setup?installation_id&state=S2 (public, state-checked)
       → verified with the app JWT (GET /app/installations/{id}) → recorded

 git push → POST /api/v1/hooks/github (X-Hub-Signature-256, X-GitHub-Delivery)
       → services whose source is (repository id, branch) → build queued
 build worker (one at a time on the node):
       installation token → GET /repos/{o}/{r}/tarball/{sha} → private temp dir
       → repacked build context (context dir only) → BuildKit via the Engine API
       → image zefir-build/<project>/<service>:<sha12> (labels, local only)
       → release (image = tag, digest = image ID) → normal rollout (blue-green)
```

### 1. Data model (domain, `zefir-domain`)

- `GitSource` (new module `source`): `app_id` (local `GithubAppId`),
  `installation_id` (GitHub's), `repository` (`owner/name`, validated),
  `repository_id` (GitHub's numeric id, stable across renames: pushes are
  matched on it), `branch` (validated ref name), `dockerfile` (relative path,
  default `Dockerfile`), `context` (relative directory, default `.`; the
  Dockerfile must be inside it), `build_args` (non-secret map, validated
  keys), `build_secrets` (secret keys of the service/project served as
  BuildKit secrets, `id` = key), `auto_deploy` (default `true`). Paths refuse
  `..`, absolute paths and NUL. Kept in its own table
  (`service_git_sources`, one row per service, cascade delete) and repository
  port (`GitSourceRepository`): Control Plane metadata only, agents never see
  it, and `Service` is unchanged. A service without a row has the `image`
  source; a GitHub-source service keeps an `image` intent
  (`zefir-build/<project>/<service>` until its first build).
- `Build` (module `build`): `id`, `service_id`, `node_id`, `status`
  (`queued → fetching → building → succeeded | failed | cancelled`), `trigger`
  (`push`, `manual`), `commit` (`sha`, `message`, `author`, optional), `branch`,
  `image` (tag), `image_id`, `release_id`, `rollout_id`, `deploy` (whether to
  deploy once built), `error`, timestamps. `BuildStatus` is a small state
  machine (like `DeployStateMachine`). Table `builds`; the stored log tail in
  `build_logs` (one row per build, the last `[builds] log_max_kib` of whole
  lines, default 1024 KiB).
- `GithubApp` (`github_apps`): local id, GitHub `app_id`, `slug`, `name`,
  `owner` (login), `html_url`, `client_id`, sealed `private_key`,
  `webhook_secret` and `client_secret` (associated data binds each to its app
  and purpose), `created_at`. `GithubInstallation`
  (`github_installations`): GitHub installation id, app, account login and
  type, `repository_selection`, `suspended`, timestamps. Several apps may
  exist (one per account or organization); a private app can only be
  installed on the account that owns it.
- `OAuth state` (`github_states`): SHA-256 of a 32-byte random token, its
  purpose (`manifest` | `install`), the session and user that created it,
  the app (install only), `expires_at` (10 minutes). Single use.
- `github_deliveries`: `X-GitHub-Delivery` ids with their arrival time, kept
  30 days (purged with the sessions every hour).
- Ports: `GithubApi` (manifest conversion, installation lookups, repositories,
  branches, commits, installation tokens, tarball download), `ImageBuilder`
  (build a context, stream log lines, return the image id; prune build cache),
  repositories for the tables above.
- `ImageRef::is_local_build()`: `true` for `zefir-build/…` references and bare
  image ids (`sha256:<64 hex>`). Docker Hub namespaces cannot contain `-`, so
  `zefir-build/…` never names a registry image.

### 2. GitHub App (manifest flow)

- `POST /api/v1/github/apps/manifest` (admin, dashboard session required:
  the state is bound to it) with `{ "organization": null | "<org>" }` answers
  `{ "post_url", "manifest", "state" }`: the dashboard submits a hidden form
  (`manifest` field) to `post_url`
  (`<github.web_url>/settings/apps/new?state=…` or
  `<github.web_url>/organizations/<org>/settings/apps/new?state=…`).
  Manifest: `name` `Zefir <host>` (≤ 34 characters), `url` and
  `redirect_url` `…/api/v1/github/callback`, `setup_url`
  `…/api/v1/github/setup` (`setup_on_update: true`), `hook_attributes.url`
  `…/api/v1/hooks/github`, `public: false`, permissions `contents: read`,
  `metadata: read`, events `push`. Every URL is built from `auth.public_url`;
  without it the endpoint answers `409` "set auth.public_url …" (GitHub must
  reach the webhook).
- `GET /api/v1/github/callback?code&state` (public): the state must exist,
  be unexpired and unused, have purpose `manifest`, and its session must still
  be active (bound to the admin session that started the flow). Then
  `POST <api_url>/app-manifests/{code}/conversions` (no auth; the code is
  single use and expires in an hour), the PEM and secrets are sealed and the
  app is stored. The answer is a `303` to the dashboard
  (`/settings/git-sources?github=connected`, or `?github=error&reason=…` with a
  fixed reason code, never upstream text). Only the configured
  `github.web_url`/`api_url` are ever contacted, and redirects only ever point
  at the dashboard's own paths.
- `GET /api/v1/github/apps/{id}/install` (admin, session) answers
  `{ "url": "<web_url>/apps/<slug>/installations/new?state=…" }`.
- `GET /api/v1/github/setup?installation_id&setup_action&state` (public):
  with a valid `install` state the installation is fetched with the app's JWT
  (`GET /app/installations/{id}`: it must belong to that app) and recorded;
  without a valid state nothing is recorded (the `installation` webhook and
  "Sync" keep the list right anyway) and the dashboard shows a notice.
- `POST /api/v1/github/apps/{id}/sync` (admin) lists `GET /app/installations`
  and reconciles. `DELETE /api/v1/github/apps/{id}` (admin) forgets the app
  (refused with `409` while a service uses it; the app itself must be deleted
  on GitHub, the answer says where).
- `GET /api/v1/github/apps` (admin) lists apps with installations, never a
  secret. `GET /api/v1/github/installations/{id}/repositories` and
  `GET /api/v1/github/installations/{id}/repositories/{owner}/{repo}/branches`
  (admin) feed the pickers (live, paginated by 100, capped at 1000).
- **JWT** (`zefir_adapters::github::AppJwt`): RS256 over
  `{"iat": now-60, "exp": now+540, "iss": "<app id>"}` with `aws-lc-rs`
  (`RsaKeyPair` from the PKCS#1 or PKCS#8 PEM GitHub returns). Installation
  tokens (`POST /app/installations/{id}/access_tokens`) are cached in memory
  until 5 minutes before expiry, never stored, never logged.

### 3. Webhook `POST /api/v1/hooks/github`

1. The app is found by `X-GitHub-Hook-Installation-Target-ID` (GitHub's app
   id); unknown → `401`.
2. `X-Hub-Signature-256: sha256=<hex>` must be the HMAC-SHA256 of the raw
   body with that app's webhook secret (constant time) → else `401`. Bodies
   over 5 MiB are refused (`413`) before anything is computed (GitHub caps
   payloads at 25 MB; pushes are far smaller).
3. `X-GitHub-Delivery` is recorded; a delivery already recorded answers `200`
   `{"status":"duplicate"}` and does nothing (GitHub's own redeliveries reuse
   the id, so a redelivered push never builds twice). A handling failure
   (`5xx`) forgets the delivery so GitHub's retry can run.
4. Events: `ping` → `200`; `push` → for each GitHub-source service with that
   `repository_id`, `branch` = `refs/heads/<branch>` and `auto_deploy`, a
   build of `after` is queued (`deleted: true` pushes and tags are ignored) →
   `202` with the build ids; `installation` (`created`, `deleted`,
   `suspend`, `unsuspend`, `new_permissions_accepted`) and
   `installation_repositories` keep `github_installations` in sync → `200`;
   anything else → `204`.
5. Every accepted push is audit-logged (actor `webhook`, action
   `github.push`); rejected requests are only logged (like the deploy
   webhook).

### 4. Builds

- **Where (decision)**: a GitHub-source service must resolve to exactly one
  node, the Control Plane's own (all-in-one, `serve --with-agent`); the
  source is refused otherwise (`400` on save, re-checked when a build starts).
  Building where it deploys keeps images local (no registry, no transfer).
  Building on each target node, or on a remote node, needs a `Build` command
  in the agent protocol with the tarball fetched by the agent: a follow-up
  (most single-server installs, the owner's included, are all-in-one).
- **Fetch (decision: tarball API, no git)**: `GET
  /repos/{owner}/{repo}/tarball/{sha}` with the installation token in the
  `Authorization` header (reqwest drops it on the cross-host redirect to
  `codeload.github.com`, whose URL carries its own short-lived token). No
  `git` on the host, the token never appears in a process argument, a URL
  Zefir builds, a file or a log. Downloaded to a private directory
  (`<data_dir>/builds/<build id>`, mode `0700`, removed afterwards whatever
  happens) with a size cap (`max_source_mib`, default 512). Repacked into the
  build context: the archive's top folder is stripped, only `context` is
  kept, entries with `..` or absolute paths are refused, symlinks are kept as
  symlinks (BuildKit never follows them out of the context). Private
  repositories work (the token has `contents: read`).
- **Builder (decision: BuildKit through the Engine API)**: bollard
  `build_image_with_session_providers`, `version=2`, a session per build,
  `networkmode` default (never `host`), no entitlements (no privileged
  `RUN --security=insecure`), `pull` of base images per Docker's default,
  labels `dev.zefir.managed=true`, `dev.zefir.build=<build id>`,
  `dev.zefir.project`, `dev.zefir.service-id`, tag
  `zefir-build/<project>/<service>:<sha12>` (local only, never pushed). Build
  args are passed as given. `build_secrets` are opened, written to `0600`
  files in the build's private directory and served as BuildKit secrets
  (`SecretSource::File`), then deleted with it. `[builds] builder =
  "classic"` switches to the legacy builder, which honours `memory_mib` and
  `cpus` (Engine `memory`/`memswap`/`cpuperiod`/`cpuquota`) but has no
  BuildKit features and no secrets (refused with secrets). BuildKit is the
  default because modern Dockerfiles need it (`RUN --mount`, heredocs,
  `# syntax=`).
- **Limits**: one build at a time on the node (a FIFO worker; queued builds
  wait), `timeout_mins` (default 30; the request is dropped, which cancels the
  BuildKit solve), the source size cap, the log cap. CPU and memory limits
  apply with the classic builder only (see Context); with BuildKit they are a
  documented limitation. A newer push for a service supersedes its build
  still `queued` (`cancelled`, "superseded by <sha>").
- **After a successful build**: a release with `image` = the tag and `digest`
  = the image ID (`sha256:…`), then a normal rollout (`DeployTrigger::Webhook`
  for pushes, `Manual` otherwise). The build records `release_id` and
  `rollout_id`; a rollout that cannot be queued (another deployment running,
  service shed) fails the build's deploy step with that message (the image
  stays and can be deployed with "Redeploy").
- **Pinning and pulls (agent)**: the deployer never pulls a local build
  (`ImageRef::is_local_build`), whatever `pull_policy`: it checks the image
  exists ("built image … is missing on this node" otherwise) and records the
  image ID as the digest. Releases pin the image ID, so a rollback runs
  exactly the bytes that ran before, even after a rebuild of the same commit
  moved the tag.
- **Cleanup**: after each build, images of the service's builds beyond the
  newest `keep_images` (default `deploy.retained_releases`) are removed unless
  a retained release or a running container uses them (Docker refuses
  in-use images; that is ignored), then dangling Zefir images, then the build
  cache is pruned down to `cache_max_gib` (default 5; `max-used-space`, and
  `keep-storage` for daemons older than API 1.48). The deployer's own pruning
  is unchanged.
- **Restart**: builds left `queued`/`fetching`/`building` by a previous
  process are marked `failed` ("interrupted by a restart") at startup.

### 5. Build logs

- Lines from BuildKit's progress (vertex names as `#n <name>`, their logs,
  errors) or the classic builder's `stream`, each line redacted with
  `output::redact` against every value of the service's secrets (project and
  service scope) before it is kept, logged or sent.
- In memory while running (a broadcast channel per build), stored as the last
  `log_max_kib` of whole lines (flushed every 2 seconds and at the end).
- `GET /api/v1/builds/{id}/logs` (read scope, Server-Sent Events like service
  logs): the stored lines, then live lines while it runs, then one `end`
  event with the final status. `GET /api/v1/builds/{id}` and
  `GET /api/v1/projects/{p}/services/{s}/builds` list builds.

### 6. Manual triggers

- `POST /api/v1/projects/{p}/services/{s}/builds` (deploy scope) with
  `{ "commit": "<sha>" | null, "deploy": true }`: without a commit the
  branch's head is resolved through the API. Answers `202` with the build.
- CLI: `zefir deploy <project>/<service> --from-git [--commit <sha>]
  [--no-deploy] [--follow]` (builds, then deploys; `--follow` streams the
  build log and then follows the rollout), `zefir builds list
  [<project>/<service>]`, `zefir builds show <id>`, `zefir builds logs <id>
  [--follow]`.
- Redeploying an older commit: `--commit` (rebuilds it), or `zefir rollback`
  to a release (the pinned image, no rebuild).

### 7. Service API

- `ServiceInput.source`: absent keeps the current source, `null` or
  `{"type":"image"}` sets the image source (removes the Git source),
  `{"type":"github", "app_id", "installation_id", "repository",
  "repository_id", "branch", "dockerfile", "context", "build_args",
  "build_secrets", "auto_deploy"}` sets it. A GitHub source makes `image`
  optional on creation (it becomes `zefir-build/<project>/<service>`). The
  installation must exist, belong to the app and not be suspended; the
  placement must be the local node.
- `ServiceDto.source` (`{"type":"image"}` or the GitHub source) and
  `ServiceDto.last_build` (id, status, commit sha/message/author, finished
  time).

### 8. Dashboard

- Settings → Git sources: connected apps with their installations (account,
  repository selection, suspended), "Connect GitHub" (personal account or an
  organization name), "Install" / "Configure on GitHub", "Sync", "Remove";
  `public_url` missing → an explanation instead of the button.
- New service / edit: a source selector (Image | GitHub repository) with
  installation, repository and branch pickers, Dockerfile path, build
  context, build args, build secrets, auto-deploy.
- Service page: source (repository, branch), last commit (sha, message,
  author), "Deploy latest commit", a build history table, a build log viewer
  (live, SSE) and "Redeploy this commit".
- Every string in English and Spanish (`web/src/lib/i18n/messages/*`).

### 9. Configuration

```toml
[github]
web_url = "https://github.com"        # GitHub Enterprise Server: untested
api_url = "https://api.github.com"

[builds]
enabled = true          # GitHub builds on this node (needs --with-agent)
builder = "buildkit"    # or "classic" (honours memory_mib / cpus, no secrets)
timeout_mins = 30
max_source_mib = 512
log_max_kib = 1024
cache_max_gib = 5
keep_images = 5         # default: deploy.retained_releases
memory_mib = 0          # classic builder only; 0 = unlimited
cpus = 0.0              # classic builder only; 0 = unlimited
```

### 10. Security

- The App private key, webhook secret and client secret are sealed with the
  master key (associated data per app and purpose), never returned by the API
  and never logged; installation tokens live in memory only.
- State tokens: 256-bit random, stored hashed, single use, 10-minute TTL,
  bound to the dashboard session that started the flow (it must still be
  active when GitHub redirects back). The callbacks are public GETs because
  the `SameSite=Strict` cookie is not sent on GitHub's redirect.
- The webhook is HMAC-verified (SHA-256, constant time) with replay
  protection by delivery id.
- All management endpoints need the `admin` scope; manual builds `deploy`;
  build reads `read`. Every change is audit-logged (`github.app_connected`,
  `github.app_removed`, `github.installation_*`, `service.build`, …).
- Builds run arbitrary Dockerfile instructions with the repository's code on
  the server (BuildKit containers, default network, no host network, no
  privileged steps, Docker's isolation): **only connect repositories you
  trust**, as anyone who can push to the branch can run code during the build
  and deploy it. Documented in `docs/security.md` and `docs/github.md`.

## Delivery

| Unit | Commit |
|---|---|
| Plan | `docs(plans): plan 0009 GitHub sources and server builds` |
| 1 | `feat(domain): git sources, builds and GitHub app model` |
| 2 | `feat(agent): never pull locally built images` |
| 3 | `feat(adapters): GitHub App client, source tarballs and BuildKit builder` |
| 4 | `feat(control): connect GitHub apps and build services from pushes` |
| 5 | `feat(cli): deploy from git and inspect builds` |
| — | `fix(control): keep a service editable after its GitHub App is uninstalled` |
| — | `fix(control): bound the source download of a build by its timeout` |
| — | `docs(development): explain the server build integration test` |
| 6 | `feat(web): git sources settings, service source and build history` |
| — | `docs(api): say which App id a GitHub source names` |
| 7 | `docs(plans): record plan 0009 delivery` |

## Verification

- `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`,
  `cargo test --workspace`: 1247 passed, 31 ignored (Docker/network tests).
- `npm run check` (0 errors), `npm run test` (320 passed), `npm run build` in
  `web/`.
- Docker: `cargo test -p zefir-agent --test build_e2e -- --ignored` passed on
  Docker 29.5 (BuildKit through the Engine API with a build secret, a
  multi-stage Dockerfile from a local GitHub-shaped archive, deployed
  blue-green behind the test Caddy with `pull_policy = always`, pinned by
  image id); it leaves no image, container, network or build cache record.
- The GitHub side is tested against mock GitHub servers: the client
  (`crates/zefir-adapters/tests/github_client.rs`: JWT, token cache,
  pagination, archive redirect without the token) and the whole flow through
  the HTTP API (`crates/zefir-control/tests/github_builds.rs`: manifest and
  installation callbacks with states, webhook signature, replay and routing,
  queue, supersession, redaction, pinned deployment, failures, restart).
  The JWT signature is checked against OpenSSL's for a fixed key.

Not verified: **a real GitHub App round trip** (manifest creation, install
redirect, real push deliveries, a private repository's tarball) cannot run
from the development machine; the manual steps are in
[`docs/github.md`](../github.md#manual-end-to-end-check). The dashboard was
not opened in a real browser (SSR and unit tests only). GitHub Enterprise
Server URLs are untested.

## Deviations

- **Builds happen in the Control Plane process on its own node**, through an
  `ImageBuilder` port wired from `zefir-control` (not through the
  `NodeAgent` seam): GitHub-source services are restricted to the local node,
  so there is no remote build path yet.
- **Placement errors** of a GitHub source on another node answer `409` (the
  placement resolver's status) when the node does not exist, `400` when it is
  a different existing node.
- **`ImageBuilder::remove_image`** was added to the port in unit 4 for the
  build cleanup (the Control Plane holds no container runtime).
- **Build log flushing** runs in its own task: awaiting storage inside a
  `select!` arm while the build steps held the database connection
  deadlocked a single-connection pool (found by the tests).
- **The dashboard always sends `source`** on a service update
  (`{"type": "image"}` for image services).
- **Build cache cleanup in tests** prunes the records a run created by id, one
  per call (several `id` values in one filter matched nothing, and bollard
  cannot encode `/system/df`'s `type` filter).

## Follow-ups

- Builds on remote nodes (a `Build` command in the agent protocol, the
  archive fetched by the agent with a token handed in the command).
- Several Git providers (GitLab, Gitea), pull-request previews, Git
  submodules and LFS, Nixpacks/buildpacks.
- CPU and memory limits for BuildKit builds (a dedicated BuildKit instance in
  a container with limits, or a cgroup parent).

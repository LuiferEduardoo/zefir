# GitHub sources and builds on the server

A service gets its image from one of two **sources**:

| Source | Who builds the image | How a deploy starts |
|---|---|---|
| **Image** (default) | Your CI (GitHub Actions, …), pushed to a registry | The signed [deploy webhook](deployments.md#triggering-a-deployment), the API, the CLI or the dashboard |
| **GitHub repository** | Zefir, on the server, with Docker BuildKit | Every push to the branch you pick (or "Deploy latest commit") |

This page covers the second one: connect GitHub once, pick a repository and a
branch, and every `git push` is built on the server and deployed with the
normal [blue-green pipeline](deployments.md) — like Coolify.

> **Only connect repositories you trust.** A build runs the repository's
> Dockerfile on your server: anyone who can push to the branch can run code
> during the build and deploy it. See [Security](#security).

## Requirements

- The **all-in-one** Control Plane (`zefir-control serve --with-agent`, what
  `install.sh --domain …` sets up): builds run on the Control Plane's own
  node, and a GitHub-source service runs on that node only (see
  [Limits](#limits)).
- **`auth.public_url`** set to the dashboard's public `https://` URL (the
  installer sets it with `--domain`). GitHub sends the browser back to
  `<public_url>/api/v1/github/callback` and `…/setup`, and delivers pushes to
  `<public_url>/api/v1/hooks/github`, so that URL must be reachable from the
  internet. Without it, Settings → Git sources explains what to set.
- Docker with BuildKit (Docker 23 or later; every Docker Zefir supports).
  No `git` is needed on the server.

## 1. Connect GitHub (create the App)

1. Open **Settings → Git sources** and choose **Connect GitHub**. Leave the
   organization empty to create the App on your personal account, or type an
   organization you administer.
2. Zefir sends your browser to GitHub with a ready-made **App manifest**: a
   private App named `Zefir <your domain>` with **read-only** access to
   repository contents and metadata, subscribed to **push** events, whose
   callback, setup and webhook URLs point at your Zefir. Choose **Create
   GitHub App**.
3. GitHub sends you back to Zefir, which exchanges the one-time code for the
   App's id, private key, webhook secret and client secret and stores them
   **sealed** with the master key. You land on Settings → Git sources with
   "GitHub connected".

You can connect several Apps (for example one for your account and one per
organization): a private App can only be installed on the account that owns
it.

## 2. Install the App

1. Next to the App, choose **Install** (or **Configure on GitHub** later to
   change it).
2. On GitHub, pick the account and **All repositories** or **Only select
   repositories**, then **Install**.
3. GitHub sends you back to Zefir, which checks the installation with the
   App's credentials and records it. The installation appears under the App.

Installations are kept in sync by GitHub's `installation` webhooks (removed,
suspended, repositories changed) and by **Sync** next to the App.

## 3. Create a service from a repository

**New service → From GitHub** (or **Source: GitHub repository** when editing
a service):

| Field | Meaning |
|---|---|
| Installation | The account the App is installed on. |
| Repository | A repository the installation can read (private ones too). |
| Branch | Pushes to this branch are built and deployed. |
| Dockerfile | Path from the repository root, default `Dockerfile` (`<context>/Dockerfile` with a context). It must be inside the build context. |
| Build context | Directory sent to the builder, default the repository root (`apps/web` in a monorepo). Only it is sent. |
| Build arguments | `ARG` values. **Plain configuration**: never put a secret here (they end up in the image history). |
| Build secrets | Keys of the service's (or project's) [secrets](deployments.md#secrets) mounted during the build: `RUN --mount=type=secret,id=NPM_TOKEN cat /run/secrets/NPM_TOKEN`. Never stored in the image. |
| Deploy on push | Build and deploy every push (on by default). Off: build only from "Deploy latest commit". |

Everything else (port, domains, environment, secrets, probe, migration
command, volumes) is the same as for an image service. The image is
`zefir-build/<project>/<service>` until the first build.

With the API: `POST /api/v1/projects/{project}/services` with a `source`
object (see [API](api.md#github-sources-and-builds)).

## 4. Push

`git push` to the branch. GitHub signs the delivery; Zefir verifies it,
queues a build of the pushed commit and answers `202`. The build:

1. downloads the commit's source archive with a short-lived installation
   token (`GET /repos/{owner}/{repo}/tarball/{sha}`) into a private directory;
2. keeps the build context and builds it with **BuildKit** (build arguments,
   build secrets), tagging `zefir-build/<project>/<service>:<12-char sha>`
   (local only, never pushed anywhere);
3. records a release of that tag **pinned to the image id** and deploys it
   blue-green on the node: no pull (a locally built image is never pulled),
   readiness probes, atomic switch, drain;
4. removes the private directory, removes old build images and prunes the
   build cache.

Follow it on the service page (**Builds**: status, commit, author, log) or
with the CLI:

```bash
zefir builds list shop/web
zefir builds logs <build-id> --follow
```

### Deploy a commit by hand

- **Deploy latest commit** on the service page, or
  `zefir deploy shop/web --from-git` (builds the branch's head, then deploys).
- **A specific commit**: `zefir deploy shop/web --from-git --commit <sha>`,
  or **Redeploy this commit** next to a build.
- **Build only**: `--no-deploy`.
- **Roll back** without rebuilding: `zefir rollback shop/web` (or the
  dashboard's releases): releases pin the image id, so a rollback runs exactly
  the image that ran before.

## Build logs

Lines come from BuildKit's progress (`#3 [2/5] RUN npm ci`, its output,
`CACHED`, `ERROR`), each with **every value of the service's secrets replaced
by `***`** before it is shown, stored or logged. They stream live to the
dashboard and `zefir builds logs --follow` (Server-Sent Events) and the last
`[builds] log_max_kib` (1 MiB) of each build is kept.

## Limits

- **Builds run on the Control Plane's node, and GitHub-source services run
  there only.** A service built from GitHub must be placed on that node
  (the default without a placement on a single server); a placement that
  selects another node is refused. Building on remote nodes is a follow-up.
- **One build at a time**; others wait in a queue. A newer push supersedes a
  build of the same service still waiting (`cancelled`, "superseded by …").
- **Timeout** `[builds] timeout_mins` (30). The source archive and the build
  context are capped at `max_source_mib` (512 MiB).
- **CPU and memory**: Docker does **not** apply `--memory`/`--cpu-*` limits to
  BuildKit builds started through its API (verified in the moby source). If
  you need hard limits, set `[builds] builder = "classic"` with `memory_mib`
  and `cpus`: the legacy builder applies them, but has no BuildKit features
  (`RUN --mount`, heredocs, `# syntax=`) and no build secrets.
- **Not included in the source archive**: Git submodules and Git LFS objects
  (GitHub's tarball does not contain them).
- A restart of the Control Plane fails the build that was running and the
  queued ones ("interrupted by a restart"); push again or use "Deploy latest
  commit".

## Cleanup

After each build Zefir removes the images of the service's builds older than
the newest `[builds] keep_images` (default `deploy.retained_releases`, 5),
unless a retained release or a running container still uses them, and prunes
Docker's build cache down to `cache_max_gib` (5 GiB). The deployer's usual
[image pruning](deployments.md#image-pruning) also removes old releases.

## Security

- The App's **private key, webhook secret and client secret** are sealed with
  the master key (XChaCha20-Poly1305, bound to the App and purpose), never
  returned by the API and never logged. **Installation tokens** (one hour)
  live in memory only and only travel in an `Authorization` header, never in
  a URL, a command line or a file.
- **Webhooks** are verified with `X-Hub-Signature-256` (HMAC-SHA256, constant
  time); each `X-GitHub-Delivery` id is accepted once (kept 30 days), so a
  captured delivery cannot trigger a second build.
- **Browser callbacks** carry a one-time `state` (256 random bits, stored
  hashed, 10 minutes) bound to the dashboard session that started the flow,
  which must still be active. Installations are only recorded after GitHub
  confirms them with the App's own credentials. Zefir only talks to the
  configured `[github]` URLs and only redirects to its own dashboard.
- Builds run inside BuildKit's containers on Docker's default network,
  **never** with the host network or privileged steps. They can still reach
  the internet and use the server's CPU, memory and disk while they run. See
  [security](security.md#github-sources-and-builds).

## Remove a connection

**Remove** next to the App forgets it (refused while a service builds from
it: switch those services to another source first). Then delete the App on
GitHub (Settings → Developer settings → GitHub Apps), which also uninstalls
it.

## Manual end-to-end check

The flow above cannot be exercised against GitHub by Zefir's automated tests
(they use a mock GitHub server). To check a real installation:

1. Set `auth.public_url = "https://<your domain>"`, restart, open Settings →
   Git sources, **Connect GitHub**, create the App, **Install** it on a test
   repository containing a `Dockerfile` that serves HTTP.
2. Create a public service from that repository and branch with its port and
   a domain.
3. Push a commit. Expect `202` in the App's **Advanced → Recent Deliveries**,
   a build on the service page, then a deployment; the domain answers.
4. Redeliver that delivery from GitHub: Zefir answers `200`
   `{"status":"duplicate"}` and builds nothing.
5. Suspend or uninstall the App on GitHub: Settings → Git sources shows it.

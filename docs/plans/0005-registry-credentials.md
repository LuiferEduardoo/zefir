# 0005 — Private registry credentials

**Status: APPROVED (2026-12-22) by the owner ("implement registry credentials in Zefir, do not make the packages public"). Units 1–9 implemented; a pull from a real private `ghcr.io` package and a real migration are not verified yet (they need the owner's token and server).**

## Context

Migrating containers whose images live in private `ghcr.io` packages failed with:

```text
Docker returned 500: error from registry: unauthorized
```

What exists today (read on 2026-12-22, commit `3ef32ba`):

- **One pull path.** `ContainerRuntime::pull_image` (`crates/zefir-domain/src/ports/runtime.rs`) is called only by the deployer's `Pulling` step (`crates/zefir-agent/src/deploy/mod.rs`, `Run::pull`), per `deploy.pull_policy` (default `always`). `DockerRuntime::pull_image` (`crates/zefir-adapters/src/docker/mod.rs`) calls bollard's `create_image(options, None, None)`: **no credentials**. `image_digest` only inspects the local image (no registry call). Nothing else pulls: start/stop/restart, shedding restore and crash recovery reuse existing containers and images, and rollbacks are ordinary deployments of an older release.
- **`docker login` on the server never helped.** `docs/deployments.md` says "The registry must be pullable from the server (public image, or `docker login ghcr.io` on the server)". That is wrong for Zefir: `~/.docker/config.json` is read by the Docker *CLI*, which sends an `X-Registry-Auth` header itself; the Engine API (bollard) does not read it.
- **Secrets** (`crates/zefir-domain/src/secret.rs`, `crates/zefir-control/src/app/secrets.rs`) are sealed with the `SecretCipher` (XChaCha20-Poly1305 under the master key; associated data binds a ciphertext to its scope and key), write-only through the API, audit-logged by the route-based audit middleware (`http/admin.rs::action_for`). Remote agents get them **in plaintext inside the mTLS stream** (`PlainDefinition`) and re-seal them with the node key into `agent.db`'s desired state, so the node keeps its definitions while the Control Plane is away.
- **Deploy commands are not persisted on the agent.** `CommandExecutor` records only each command's *reply* (`applied_commands`), never the command; `deploy` is never resent (`Resend::Never`).
- **Migration** (`crates/zefir-cli/src/migrate/executor.rs`) creates services through the HTTP API and deploys them, so it pulls through the same path. It already imports the containers' secret-looking environment variables as Zefir secrets.

### Scope

In scope: storing registry credentials in the Control Plane, the API, CLI and dashboard to manage them, delivering the matching credential with each deployment (embedded and remote agents), passing it to Docker on pulls, importing a migrated host's plain `docker login` entries, docs and tests.

Out of scope: Docker credential helpers (`credsStore`, `credHelpers`: they run external programs), OAuth/identity tokens (`identitytoken`), per-project credentials (see below), registry mirrors.

## Design

### Domain (`zefir-domain`, pure) — `registry.rs`

- `RegistryHost`: a normalized registry host (`host[:port]`, lowercase). `RegistryHost::parse` accepts what people paste: an optional `http://`/`https://` scheme and a trailing path are dropped (`https://index.docker.io/v1/` → `docker.io`, the key `docker login` writes for Docker Hub). `index.docker.io` and `registry-1.docker.io` normalize to `docker.io`. Validation: DNS labels or an IPv4/bracketed IPv6 literal, optional port 1–65535, at most 255 characters.
- `ImageRef::registry_host()`: the registry of a reference, by Docker's rule: the first path component is a registry when it contains `.` or `:` or is `localhost`; otherwise (`nginx`, `traefik/whoami`) it is Docker Hub, `docker.io`. The result is normalized like above, so a credential for `docker.io` matches `nginx`, `docker.io/library/nginx` and `index.docker.io/library/nginx`.
- `RegistryCredential { id, host, username, sealed, created_at, updated_at }` (the password sealed); `RegistryCredential::associated_data(host, username)` = `zefir:registry:v1:<host>:<username>`, so a ciphertext copied to another row (another host or user) fails to open.
- `RegistryAuth { host, username, password: SecretValue }`: the plaintext credential handed to the runtime for one pull; `Debug` redacts the password, memory is zeroed on drop.
- Port `RegistryCredentialRepository`: `upsert`, `get(host)`, `list`, `delete(host)`.

### Scope: global only

One credential per registry host, used by every project. Rationale: on a self-hosted server the registry accounts belong to the operator, not to a project, and the failing case (one ghcr.io organization) needs one token. A per-project override needs a scope column, resolution rules, a second set of routes and UI, and raises a question with no good answer for shared images. It can be added later without breaking anything (a nullable `project_id` and a lookup that prefers it). Recorded as a follow-up.

### Control Plane

- Migration `0013_registry_credentials.sql`: `registry_credentials (id, host UNIQUE, username, key_id, nonce, ciphertext, created_at, updated_at)`; only sealed values.
- Use cases (`app/registries.rs`): `set_registry_credential(host, username, password)` (create or replace; seals, logs host and username only), `registry_credentials()`, `delete_registry_credential(host)` (`404` when unknown), and `registry_auth(image)`: the opened credential for the image's registry host, or none.
- **Delivery.** `zefir_agent::DeployRequest` gains `registry_auth: Option<RegistryAuth>`. The Control Plane resolves it once per rollout (before any deployment is recorded, so a credential that cannot be opened fails the request with `500` and changes nothing) and puts it in every node's request: the embedded agent gets it in memory; `RemoteAgent` sends it in the `Deploy` command over the existing mTLS stream. Rollbacks go through the same `queue`, so they get the credential of the release's image. Deploys from webhooks, the API, the CLI, the dashboard and the migration executor all use `queue`.
- **API** (admin scope, audited as `registry.set` / `registry.delete`; bodies are never recorded):
  - `GET /api/v1/registries` → `[{host, username, created_at, updated_at}]` (never the password);
  - `PUT /api/v1/registries/{host}` with `{"username", "password"}` → the same object;
  - `DELETE /api/v1/registries/{host}` → `204`.
  The list is admin-only (unlike secret keys, it names accounts).

### Protocol (`zefir.agent.v1`, backward compatible)

`Deploy` gains `RegistryAuth registry_auth = 4` (`host`, `username`, `bytes password`). `RegistryAuth` gets a hand-written, redacting `Debug` (like `Secret`). An old agent ignores the field (and fails the pull as before); a new agent receiving no field pulls anonymously.

### Agent

- `ContainerRuntime::pull_image(image, auth: Option<&RegistryAuth>)`; `DockerRuntime` passes bollard `DockerCredentials { username, password, serveraddress }` to `create_image`.
- The deployer passes the request's credential to the pull **only when its host matches the image's registry host** (defence in depth: a credential is never sent to another registry).
- **Storage tradeoff.** The credential is **never persisted on the agent**: not in the desired snapshot, not in `agent.db`, not in the applied-command record (which holds replies only). It lives in memory for the duration of the deployment. This costs nothing in autonomy: without the Control Plane the agent never pulls (deploys and rollbacks come from the Control Plane; restarts, shedding restores and crash recovery reuse local images; image pruning keeps the retained releases). What the agent cannot do alone is what it already could not do: deploy a new image. Persisting a sealed copy would only widen what a stolen `agent.db` + node key reveal.

### CLI

`zefir registries list|add|remove` (alias `ls`/`rm`):

```bash
zefir registries add ghcr.io --username acme-bot            # prompts for the token without echo
printf '%s' "$GHCR_TOKEN" | zefir registries add ghcr.io --username acme-bot --password-stdin
zefir registries list
zefir registries remove ghcr.io
```

Like `zefir secrets set`, the password is never a flag value (it would land in the shell history and the process list): it is prompted without echo, or read from standard input when it is not a terminal or with `--password-stdin`.

### Dashboard

Settings → Registries: list (host, username, updated), add/replace form with a write-only password field, remove with confirmation; container/presentational split like the other settings pages.

### Migration: importing `docker login` credentials

Decision: **import automatically, explicitly reported**. Rationale: the containers being migrated were pulled on this host with these credentials, the operator selected them, and the migration already imports their secret environment variables the same way; without the credentials the migration fails at its first deploy, which is the reported bug.

- `zefir install` reads `/root/.docker/config.json` (`docker login` run as root writes there; the installer runs as root) when the selection has candidates. Only plain `auths` entries are used: `auth` (base64 `user:password`) or `username` + `password`. Entries without them (credential helpers, `identitytoken`) are ignored.
- The summary shown before confirmation lists the registries whose credentials will be imported (host only, e.g. `ghcr.io: docker login credentials of root are imported as a Zefir registry credential`), and the registries a selected image needs that have no usable credential (a warning: the deploy will fail if the image is private).
- The executor imports, after connecting to the API and before the first service, the credential of each registry a selected image needs, **unless Zefir already has one for that host** (an operator's credential is never overwritten). The progress log names the host and the source file, never the user name or the password. The import is not undone by `zefir migrate rollback` (the credential is harmless and the operator may need it); the docs say how to remove it.
- On an agent node, the same import goes to the Control Plane through the admin token the migration already uses.

## Delivery

Each line is one atomic commit that builds with `CARGO_BUILD_JOBS=4` and passes fmt, clippy and tests. Docs ship with the code they describe.

1. ✅ `docs(plans)`: this plan.
2. ✅ `feat(domain)`: `RegistryHost`, `ImageRef::registry_host`, `RegistryCredential`, `RegistryAuth`, the repository port. Tests: exhaustive host parsing/normalization table, image → host table (Docker Hub forms, ports, `localhost`, IPs, digests), associated data, redaction.
3. ✅ `feat(adapters)`: SQLite repository and migration `0013`. Tests: round-trip, replace keeps `id`/`created_at`, list order, delete, **the stored column is not the plaintext**, schema test updated.
4. ✅ `feat(agent)`: runtime port takes the credential; Docker adapter passes `DockerCredentials`; `DeployRequest.registry_auth`; deployer passes a matching credential only; proto field + wire mapping + redacting `Debug`; `RemoteAgent` and the executor carry it. Tests: fake runtime records the credential passed (match, mismatch, none, `never`/`if-missing` policies), proto round-trip and `Debug` redaction, command encode/decode with and without the field, executor passes it to the deployer, `docs/deployments.md` private-registry section, `docs/multi-server.md`/`security.md` notes.
5. ✅ `feat(control)`: repository wiring, use cases, delivery in `queue`, API routes, audit actions, DTO. Tests: API (write-only list, replace, delete/404, invalid host/empty password `400`, non-admin `403`, audit entries without body), deploy of a private image hands the matching credential to the agent (recording fake agent) and none for another registry, remote agent receives it in the `Deploy` command. Docs: `api.md`, `security.md`.
6. ✅ `feat(cli)`: `zefir registries`. Tests: argument parsing, list table, add via stdin (body sent, never printed), remove. Docs: `cli.md`.
7. ✅ `feat(web)`: Settings → Registries. Tests: vitest for the form logic and organisms. Docs: `dashboard.md`.
8. ✅ `feat(cli)`: migration import from `/root/.docker/config.json`. Tests: config parsing (auth, username/password, helpers ignored, malformed), summary notes, executor imports before the first service and skips hosts Zefir already has (fakes). Docs: `migration.md`.
9. ✅ `test(adapters)`: Docker integration test (`#[ignore]`): a `zefir-test-` `registry:2` container with htpasswd auth on a random `127.0.0.1` port, an image pushed with credentials; a pull without credentials fails, with credentials succeeds. README feature list.

## Verification

- `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace` before every commit; `npm run check`, `npm run test`, `npm run build` in `web/` for unit 7.
- The registry integration test with `cargo test -p zefir-adapters --test docker_registry -- --ignored`.
- Not verifiable here: a real pull from a private `ghcr.io` package (needs the owner's token) and a real migration on the owner's server.

## Risks

- **A wrong or expired token** fails the deploy at `pulling` with Docker's `unauthorized` message, as today; the docs list the fix (`zefir registries add` again).
- **Credential reaches the wrong registry**: prevented by host matching on both sides (Control Plane lookup, agent re-check).
- **Plaintext exposure**: in memory on the Control Plane while building the request and on the agent during the deployment; in transit only inside mTLS; never logged (redacting `Debug` on every type that holds it), never returned by the API.

## Deviations

- **Docs of unit 4** (`deployments.md#private-registries`, `security.md#registry-credentials`) shipped with unit 5, the first commit where the feature can be used end to end; unit 4 only documented the protocol in `multi-server.md`.
- **The migration summary note is generic.** It lists the registries of the selected images and says root's plain `docker login` credentials for them are imported unless Zefir has one; it does not read `/root/.docker/config.json` before confirmation (that would have meant threading a new host fact through the TUI and the batch summary). The progress lines and the final message name exactly which registries were imported.
- **Deploy events say `authenticating to registry <host>`** (host only), so read-scope users of the deployment history see which registry was used but never the account.
- **The username is validated** (no `:`, no control characters, at most 256 bytes) and the password must be UTF-8 text of at most 4096 bytes: the Docker Engine API takes both as JSON strings.
- **`TestScope::cleanup`** also untags `<registry>/<prefix>/…` images (the registry test's pushed tag).
- **Found while reading the code:** the old advice "`docker login ghcr.io` on the server" in `deployments.md` never worked with Zefir (the Engine API does not read `~/.docker/config.json`); replaced by the private-registries section.

## Follow-ups

- Per-project credentials (scope column + resolution preferring the project's).
- Credential helpers / identity tokens in the migration import.

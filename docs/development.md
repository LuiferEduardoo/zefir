# Development

This guide covers setting up a development environment, the everyday commands, and
the testing conventions used across the Zefir workspace.

## Prerequisites

| Tool | Why | Notes |
|---|---|---|
| Rust (stable) | Everything | Installed via [rustup](https://rustup.rs). `rust-toolchain.toml` pins the `stable` channel with `clippy` and `rustfmt`. Edition 2024. |
| Docker | Integration tests, running services | Only needed for `cargo test -- --ignored`. |
| Node.js 22 + npm | Dashboard (`web/`) | Optional: `cargo build` works without it (the dashboard is then a placeholder page). See [dashboard](dashboard.md#building). |
| ShellCheck | `deploy/install.sh` | Optional locally; CI runs `shellcheck -s sh deploy/install.sh .github/scripts/install-smoke.sh`. |

No database server is needed: Zefir uses SQLite (bundled through `sqlx`).

## Everyday commands

```bash
cargo build --workspace                                  # build everything
cargo test --workspace                                   # unit + SQLite integration tests (no Docker)
cargo test --workspace -- --ignored                      # Docker-backed integration tests
cargo clippy --workspace --all-targets -- -D warnings    # lints (must be clean)
cargo fmt --all                                          # format
```

For the dashboard, in `web/`: `npm ci`, then `npm run check`, `npm run test` and
`npm run build` (see [dashboard](dashboard.md#development)). For the
installer: `shellcheck -s sh deploy/install.sh` (it must stay POSIX `sh`; the
tests in `crates/zefir-control/tests/install_script.rs` run it under `dash`
against a fake release, staged with `DESTDIR`).

Run them all before every commit. CI (`.github/workflows/ci.yml`) runs the same
checks in seven jobs: `fmt`, `clippy`, `test`, `integration`, `web`,
`shellcheck` and `install-smoke`. `install-smoke` runs
`.github/scripts/install-smoke.sh` inside `debian:12` and `ubuntu:24.04`
containers: `install.sh` against a fake release on a `file://` mirror, staged
or as a dry run, on the distribution's own `/etc/os-release`, shell and tools,
without Docker (the Docker installation is decided, not run). Locally:

```bash
docker run --rm -v "$PWD:/src:ro" -w /src debian:12 sh .github/scripts/install-smoke.sh
```

## Workspace layout

```
crates/
├── zefir-domain     # pure domain + ports (no I/O)
├── zefir-proto      # Agent <-> Control Plane gRPC protocol (zefir.agent.v1)
├── zefir-adapters   # Docker, Caddy, SQLite (feature-gated modules)
├── zefir-agent      # per-server agent: use cases + binary
├── zefir-control    # Control Plane: API, webhooks, dashboard + binary
└── zefir-cli        # `zefir` command-line client, `zefir install` and the migration
deploy/              # install.sh (node installer) and the systemd units (agent, control)
web/                 # SvelteKit dashboard, embedded in zefir-control
```

See [`architecture.md`](architecture.md) for the dependency rules.

## Lints

Lints are configured once in the root `Cargo.toml` (`[workspace.lints]`) and inherited
by every crate with `[lints] workspace = true`:

- `clippy::pedantic` is enabled as `warn` (CI turns warnings into errors).
- `clippy::unwrap_used` and `clippy::expect_used` are **denied**. They are allowed in
  tests (`clippy.toml`). In production code, return an error instead. If a call is
  provably infallible, use `#[allow(...)]` on the smallest scope with a comment
  explaining why.
- `unsafe_code` is forbidden.
- `missing_docs` warns: every public item gets a `///` doc comment and every crate a
  `//!` header.

## Testing conventions

| Kind | Where | Runs with | Rules |
|---|---|---|---|
| Domain unit tests | `#[cfg(test)]` modules in `zefir-domain` | `cargo test` | Pure. No sleeps, no I/O. Use `ManualClock` for time. |
| Use-case unit tests | `#[cfg(test)]` modules in `zefir-agent` | `cargo test` | Ports replaced by `mockall` mocks (enable `zefir-domain/mocks`). |
| SQLite integration tests | `crates/zefir-adapters/tests/sqlite_*.rs` | `cargo test` | In-memory databases; every test gets a fresh, migrated pool. |
| Docker / Caddy integration tests | `crates/*/tests/*.rs`, marked `#[ignore]` | `cargo test -- --ignored` | See below. |

### Rules for Docker-backed tests

Integration tests run on developer machines that also run unrelated containers, so
they must be good citizens:

- Mark them `#[ignore = "requires Docker"]` so plain `cargo test` never needs Docker.
- Every resource they create (containers, networks, images) is **named
  `zefir-test-*`** and **labeled `dev.zefir.test=true`**. Use a random suffix so
  parallel runs never collide.
- They clean up after themselves, including on failure (use a guard that removes
  resources in `Drop`, or clean up before asserting).
- Never stop, remove or prune anything that is not labeled `dev.zefir.test=true`.
  Never run an unfiltered `docker system prune` / `docker image prune`.

The catalog tests (`crates/zefir-control/tests/catalog_e2e.rs`) pull the
templates' real images (hundreds of MB each, kept in the local cache): run them
by name, and check a new or changed template with
`ZEFIR_CATALOG_TEMPLATE=<id> cargo test -p zefir-control --test catalog_e2e -- --ignored catalog_template_from_env`.
The same file imports a Compose file through the API, with PostgreSQL and nginx
(`-- --ignored compose_file`).
On a machine short of disk space, remove the images they pulled afterwards.

`crates/zefir-control/tests/compose/` has Compose files in the forms projects publish,
with what the importer says about each. `ZEFIR_UPDATE_EXPECTED=1 cargo test -p
zefir-control --test compose_files` records a deliberate change.

The backup tests (`crates/zefir-agent/tests/backup_e2e.rs`, run them with
`cargo test -p zefir-agent --test backup_e2e -- --ignored --test-threads=1`)
back up, change and restore a real database of each engine at its catalog
version, break dumps and safety backups on purpose, and store one in an S3
server (Versity S3 Gateway) over plain HTTP. They take about five minutes and
pull about 3 GB.
`crates/zefir-control/tests/backup_e2e.rs` does it once more through the HTTP API
of an all-in-one server, with PostgreSQL.

The build test (`crates/zefir-agent/tests/build_e2e.rs`, run it with
`cargo test -p zefir-agent --test build_e2e -- --ignored`) builds a tiny
Dockerfile from a local source fixture with BuildKit (no network: its base
images `busybox` and `traefik/whoami` must be present or pullable once),
deploys it behind the test Caddy, then removes the image and **only the build
cache records it created** (BuildKit cache records carry no labels: the test
compares the cache before and after and prunes the new records by id).

To remove leftovers from an interrupted run:

```bash
docker ps -aq --filter label=dev.zefir.test=true | xargs -r docker rm -f
docker network ls -q --filter label=dev.zefir.test=true | xargs -r docker network rm
docker image prune -af --filter label=dev.zefir.test=true
```

## Release builds

A release binary of `zefir-control` must embed the dashboard. Its build script
(`crates/zefir-control/build.rs`) fails the build when
`ZEFIR_REQUIRE_DASHBOARD=1` and `web/build/index.html` is missing; with the
variable unset (every local and CI build) the dashboard stays optional.

```bash
(cd web && npm ci && npm run build)
ZEFIR_REQUIRE_DASHBOARD=1 cargo build --release --locked -p zefir-control
```

The `web` CI job checks the same guard after `npm run build`.

## Cutting a release

`.github/workflows/release.yml` builds and publishes a release from a tag:

1. Set the version in `[workspace.package]` of `Cargo.toml` and in
   `DEFAULT_VERSION` of `deploy/install.sh` (a test keeps them equal), commit.
2. Rehearse: run the workflow by hand (**Actions → Release → Run workflow**). A
   `workflow_dispatch` run builds and checks everything and keeps the assets as
   the `release-<version>` workflow artifact, publishing nothing.
3. Tag and push: `git tag v<version> && git push origin v<version>`.

| Job | What it does |
|---|---|
| `check` | The tag is `v<workspace version>` and `DEFAULT_VERSION` of `install.sh` equals it. |
| `web` | `npm ci`, `check`, `test` and `build` of the dashboard. |
| `build` | `x86_64-unknown-linux-musl` on `ubuntu-24.04` and `aarch64-unknown-linux-musl` on `ubuntu-24.04-arm` (native runners, `musl-tools`): `cargo build --release --locked` of the three binaries with `ZEFIR_REQUIRE_DASHBOARD=1`; each must be statically linked and print the version with `--version`, and `zefir-control` must embed the dashboard. |
| `assemble` | Adds `install.sh` and writes `SHA256SUMS` over the six binaries and the script. |
| `publish` (tags only) | Attests every asset (`actions/attest-build-provenance`), creates the release as a **draft** with every asset, then publishes it, so `releases/latest/download/…` never points at a half-uploaded release. |

Only `publish` has write permissions (`contents`, `id-token` and
`attestations`), and every action is pinned by commit SHA. Because the
`install.sh` attached to release `v<version>` defaults to `<version>`,
`releases/latest/download/install.sh` installs the latest release without
asking the GitHub API.

## Commits

Conventional, atomic commits (see [`CLAUDE.md`](../CLAUDE.md)): one logical change
per commit, each one building and passing fmt, clippy and tests, with tests and docs
in the same commit as the code they cover.

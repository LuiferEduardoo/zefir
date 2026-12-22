# CLAUDE.md

Guidance for AI agents (and humans) working on **Zefir**, an open-source, self-hosted server manager written in Rust (SQLite + Docker + Caddy).

## Language

- Everything committed to this repository is in **English**: code, identifiers, comments, docs, README, CLAUDE.md, commit messages, PR descriptions, UI copy.

## Commits

- **Conventional Commits** are mandatory: `type(scope): summary` — types: `feat`, `fix`, `refactor`, `perf`, `test`, `docs`, `build`, `ci`, `chore`, `style`. Scope is the crate or area (`domain`, `agent`, `control`, `cli`, `adapters`, `proto`, `web`, `docs`, …).
- Commits must be **atomic**: one logical change per commit, and every commit must build and pass tests. Keep tests and docs in the same commit as the code they cover.
- **The repository owner is the only author.** Never add `Co-Authored-By`, "Generated with", or any AI attribution trailer to commits or PRs.
- Never commit secrets, `.env` files, master keys, or databases.

## Plans

- Every approved plan is saved under `docs/plans/NNNN-short-slug.md` (zero-padded, incrementing) **before** implementation starts, and committed with `docs(plans): ...`.
- If implementation deviates from a plan, update the plan file (or add a follow-up plan) in the same change.

## Documentation

- Documentation is written **as the code is written**, not afterwards. A feature is not done until its docs are updated.
- `README.md` explains the project for open-source users: what it is, why, features, architecture overview, quick start, configuration, contributing, and license. Keep it current.
- Topic docs live in `docs/` (architecture, configuration, deployments, shedding, monitoring, networking, multi-server, security, development).
- Public Rust items get `///` doc comments; crates get a `//!` header explaining their role.

## Testing

- Every behavior change ships with tests. Test what matters: domain logic exhaustively, adapters with integration tests, critical flows end-to-end.
- Domain logic (`zefir-domain`) is pure and tested with fake ports and an injectable `Clock` — no sleeps, no real I/O.
- Integration tests that need Docker are marked `#[ignore]` and run with `cargo test -- --ignored` (CI job `integration`). They must only create resources prefixed `zefir-test-` and labeled `dev.zefir.test=true`, and must clean up after themselves. Never touch unrelated containers, images, or networks.
- Before committing: `cargo fmt --all`, `cargo clippy --workspace --all-targets -- -D warnings`, `cargo test --workspace`. For the dashboard: `npm run check`, `npm run test`, `npm run build` in `web/`.

## Architecture rules

- Hexagonal workspace (see `docs/architecture.md`):
  - `zefir-domain`: entities, state machines, policies, and **ports** (traits). No I/O, no tokio runtime, no Docker/HTTP/SQL types.
  - `zefir-adapters`: implementations of ports (Docker via bollard, Caddy Admin API, procfs, SQLite via sqlx, crypto, notifiers).
  - `zefir-agent`, `zefir-control`, `zefir-cli`: application/composition layers.
  - `zefir-proto`: Agent ↔ Control Plane protocol.
- Dependencies point inward: adapters and apps depend on the domain, never the reverse.
- The **Agent owns runtime truth** and must keep working when the Control Plane is down. The **Control Plane owns intent and history**.
- Errors: `thiserror` in libraries, `anyhow` only in binaries. No `unwrap()`/`expect()` outside tests and provably-infallible cases (document why).
- Security: secrets are encrypted at rest and never logged or returned in plain text by the API; webhooks are HMAC-verified with replay protection; the Caddy Admin API and Docker socket are never exposed.

## Commands

```bash
cargo build --workspace
cargo test --workspace
cargo test --workspace -- --ignored      # Docker integration tests
cargo clippy --workspace --all-targets -- -D warnings
cargo fmt --all
cd web && npm ci && npm run build        # dashboard (embedded into zefir-control)
```

## Build resources

The development machine runs WSL2 with limited host disk space. A cold build of the workspace writes many gigabytes and has crashed the whole WSL VM before. Therefore:

- Never build in a fresh `target/` directory. When verifying in a separate git worktree (or any other checkout), reuse the main build cache: `CARGO_TARGET_DIR=/home/luifereduardoo/personalProjects/zefir/target cargo ...`.
- Limit parallelism for full workspace builds and tests: `CARGO_BUILD_JOBS=4`.
- Remove temporary worktrees when done (`git worktree remove <path>`).
- Root cause of the crashes: the WSL virtual disk grows on the Windows host drive; when that drive is full, the whole VM (and every terminal) dies. `target/` accumulates one artifact set per feature/flag combination and is never garbage-collected, so check `du -sh target` and run `cargo clean` when it grows beyond ~10 GB. The dev profile keeps debuginfo minimal for the same reason — do not raise it.

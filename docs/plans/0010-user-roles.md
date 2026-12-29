# 0010 — User roles

**Status: APPROVED (2026-12-28) by the owner, as the first of four plans: user roles (this one), database backups (0011), path-based routing (0012) and Docker Compose import (0013). Implemented (units 1 and 2).**

## Context

Every dashboard user is an administrator. API tokens already have scopes
(`read` < `deploy` < `admin`), and the router enforces one per route group. What
exists (read on 2026-12-28, commit `3b0d8f2`):

- `User` (`crates/zefir-domain/src/auth.rs`) and the `users` table (control
  migration 0001) hold no role.
- `Principal::scopes` and `Principal::allows`
  (`crates/zefir-control/src/app/auth.rs`) hard-code `admin` for sessions.
- `authenticate_session` reloads the user on every request, so a role change
  applies to the next request without revoking sessions.
- `authenticate_token` never looks at the token's owner (`user_id`).
- `delete_user` protects the last *user* and the caller, not the last
  *administrator*. Nothing updates a user besides `users/me/password`.
- The dashboard receives the principal's `scopes` but only the updates page
  reads them.

## Scope

In scope: one global role per user; tokens limited to their owner's role;
protection of the last administrator; API, `zefir-control` CLI and dashboard;
docs and tests.

Out of scope: per-project membership. Nothing is scoped by project today
(events, logs, deployments, builds, alerts and node metrics are global), so it
needs its own plan.

## Design

### Roles are scopes

A role is the highest `Scope` a user holds. Reusing `Scope` keeps a single
permission model: the router does not change.

| Role | Dashboard name | Allows |
|---|---|---|
| `read` | Viewer | See everything except credentials, users, tokens and the audit log; manage their own password and sessions |
| `deploy` | Operator | Viewer, plus deploy, build, roll back, start, stop and restart |
| `admin` | Administrator | Everything |

Viewers read service logs and the names of environment variables and secrets
(the API returns neither's values), exactly like a `read` token. The
documentation must say so.

### Storage

Control migration 0020 adds `users.role TEXT NOT NULL DEFAULT 'admin'` with a
`CHECK` on the three values. Existing users stay administrators.

### Rules

- **Sessions** hold exactly their user's role.
- **Tokens** with an owner act with the lower of each of their scopes and the
  owner's current role, computed when the token is authenticated. The stored
  scopes do not change, so promoting the owner again restores them. Tokens
  created on the server's command line have no owner and are not limited.
- **Last administrator**: a change that would leave no administrator is refused
  (`409`), for a role change and for a deletion. Role changes and deletions are
  serialized, so two concurrent requests cannot each remove "the other" one.
- **Oneself**: nobody changes their own role (`409`), as nobody deletes
  themselves.
- The first-run setup always creates an administrator, and `zefir-control user
  create` refuses another role for the first user: setup would be over with
  nobody able to promote anyone.
- **GitHub callbacks** (`/github/callback`, `/github/setup`) carry no session,
  only a state bound to one: they also require that its user is still an
  administrator.

### API

| Method | Path | Scope | Body |
|---|---|---|---|
| `POST` | `/users` | `admin` | `{"username", "password", "role"?}`; `role` defaults to `admin`, as before roles existed |
| `PATCH` | `/users/{id}` | `admin` | `{"role"}` → `200` user |

User objects gain `"role"`. A role change is audited as `user.update`.

### CLI

`zefir-control user create --role read|deploy|admin` (default `admin`).

### Dashboard

- Users page: role of each user, a role selector to change it (not for
  oneself), and a role in the creation form, which defaults to Viewer.
- `session.can(scope)` is the only check pages use. Actions the user cannot
  perform are not rendered, and settings pages that need `admin` leave the
  navigation; opening one by URL explains that an administrator is needed
  (`ScopeGate`, which does not mount the page). The catalog is gated the same
  way: `/templates` needs `admin`. Requests that need `admin` (enrollment tokens
  in Fleet, GitHub sources on a project) are not sent for other roles.
- The dashboard reads the role at sign-in and on reload: after a role change an
  open tab shows the old controls until it is reloaded.
- The server remains the authority: hiding is a convenience, not a control.

## Risks

- **A route in the wrong group** would expose an action. A test walks the
  mutating routes with a viewer and an operator session.
- **Demoted owner of a CI token**: its deployments start failing with `403`.
  Documented; it is the point of the limit.

## Delivery

| Unit | Commit |
|---|---|
| 1 | `feat(control): give dashboard users a role` (domain, migration, enforcement, API, CLI, docs, tests) |
| 2 | `feat(web): manage user roles and hide what a role cannot do` (dashboard, docs, tests) |

## Verification

`cargo fmt`, `clippy` and `test` for the workspace with the stable toolchain CI
uses; `npm run check`, `test` and `build` in `web/`; and the dashboard opened in
a browser as each of the three roles (done with a mocked API, not against a
running server).

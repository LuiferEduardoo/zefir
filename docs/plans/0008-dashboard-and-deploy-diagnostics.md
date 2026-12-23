# 0008 — Dashboard and deploy diagnostics

**Status: APPROVED (2026-12-23) by the owner (five requests after a real failed deploy). In progress.**

## Context

A deploy failed with `migration command exited with code 1`: the dashboard's
"migration command" box took one argument per line, the owner typed
`npm run migrations:run:prod` on one line, and the service stored the single
argument `["npm run migrations:run:prod"]` — a program that does not exist. The
deployment events gave no clue why. The owner asked for five changes, each its own
commit(s).

### Scope

1. Argument-vector fields (migration command, container command) that cannot
   fall into that trap, in the form and on the server.
2. The last lines of output of a failed migration or of a candidate that never
   became ready, attached to the failure event, with secret values redacted.
3. No "Catalog" entry in the sidebar; a bundled logo for every catalog template.
4. A grouped sidebar with icons, an accessible collapsible layout on small
   screens, and the running version (plus an "update available" badge).
5. More host and service metrics, collected cheaply, stored with the existing
   retention, served by the API and charted.

Out of scope: a new chart library, remote log shipping, per-process metrics.

## Design

### 1. Argument fields

- **Parsing (dashboard, `web/src/lib/argv.ts`)**: one non-empty line is split
  shell-style (whitespace separates; `'…'` literal; `"…"` keeps spaces and
  understands `\"`, `\\`; a backslash escapes the next character; no expansion of
  `$VAR`, `*` or `~`). Several non-empty lines keep the older one-argument-per-line
  form. Saved commands are shown back as one quoted line that parses to the same
  argv. Each argument is previewed as a chip (`ArgvField` molecule).
- The container **command** (`command`, API only until now) gets the same field;
  on an update an empty box sends `[]` (removes it).
- **Validation (decision)**: the server refuses an argv whose **program** (first
  element) contains whitespace, for `migrate_cmd` and `command`, at the API
  boundary only (`ServiceInput::apply`), so services stored before keep loading.
  A program literally named `npm run x` never exists; a path with a space can
  still run through `["sh", "-c", "…"]`. Refusing only the first element avoids
  false positives on legitimate arguments such as `sh -c "a b"`. The form shows
  the same error before sending. The status is `400`, like every other
  validation error of the API (the request mentioned `422`; the API has no
  `422` anywhere and a single exception would surprise clients).

### 2. Output of failed deploy steps

- `DeploymentEvent` gains `output: Option<String>`: the tail of a container's
  output. Stored in a new nullable column in `agent.db` and `cp.db`, carried in
  the proto as `optional string output = 5` (an older Control Plane ignores it,
  an older agent never sets it), in the outbox JSON with `#[serde(default)]`, and
  returned by the API as `output` (`null` when absent).
- The agent reads the last **50 lines** of stdout/stderr (`LogOptions::tail`),
  keeps at most **8 KiB** (whole lines from the end; a single longer line is cut
  at a UTF-8 boundary), under a 5 s timeout, **before** removing the container:
  after a non-zero migration exit, and when a candidate exits or is not ready in
  time. Reading the output never changes the outcome: a failure to read is logged
  and the event has no output.
- **Redaction**: every non-empty value of the service's secrets (opened with the
  agent's cipher, kept in `Zeroizing` buffers) is replaced by `***` in the output,
  longest first, before it is stored, logged or sent. Pure function in
  `zefir-domain` (`deploy_output`), tested with overlapping and multi-line values.
  Plain environment variables are not redacted (they are configuration, already
  visible to admins).
- The `rolling_back` event carries the output; the agent logs it at `warn`.
- Dashboard: the deployment timeline shows an event's output as a monospace
  block.

### 3. Catalog navigation and logos

- The sidebar loses "Catalog"; it stays reachable from "New service".
- Each template declares `logo = "<file>.svg"`; the file lives in
  `crates/zefir-control/catalog/logos/`, is embedded with the templates and served
  by the Control Plane. Simple Icons (CC0) where the product has one, otherwise a
  generated monogram badge. The template test requires a logo for every template
  and checks that the file exists and is an SVG without scripts or external
  references.
- Shown in the catalog grid, the template details and on a service page when the
  service came from a template (if the template id is kept).

### 4. Sidebar

- Sections Overview, Workloads, Operations, Settings with an inline SVG icon per
  item (a small local icon set, no dependency), `aria-current` and a visible
  active state, a menu button on small screens (`aria-expanded`, Escape closes,
  focus stays in order).
- The running version at the bottom, from an existing endpoint when one returns
  it (the update status), with an "update available" badge linking to
  Settings → Updates.

### 5. Metrics

Collected next to the existing series, with the same retention and
downsampling; exact list recorded under Delivery once implemented.

## Delivery

One commit (or a few atomic ones) per request, in order 1 → 5, each with its
tests and docs; this plan is updated at the end with what was done.

## Verification

`cargo fmt`, `cargo clippy -D warnings`, `cargo test --workspace`;
`npm run check`, `npm run test`, `npm run build`. The dashboard is not opened in a
real browser in this environment.

## Deviations

None yet.

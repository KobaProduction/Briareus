# Control Panel V1 — local UI development and browser acceptance

**Local UI development contract.** UI development is a local feedback
loop, **not** a series of GitHub Actions / Coolify deployments. This procedure
applies to agents editing Control Panel Vue/TypeScript, UX flows and visual
layout; it does not weaken the mandatory release Quality Gate.

## Required work cycle

1. Read the UI owner instructions and applicable approved design/frontend Skill.
   Select an existing linked task worktree; preserve other agents' work.
2. Run the frontend locally with Vite/HMR. Prefer the actual local API below
   for account, settings, revision, persistence and navigation scenarios.
   For isolated component tests, existing no-network fixture pages are valid,
   but do not claim they exercise the API.
3. Inspect real browser DOM and screenshots through an approved **Internal**
   Playwright session (list existing tabs first). Exercise the affected user
   journey, layout and error states at desktop and mobile widths, plus RU/EN
   and light/dark where applicable. Do not equate Vue compile success with
   browser UX acceptance.
4. Iterate with local typechecks, targeted Bun tests and specific Rust tests.
   **Do not run full aggregate Quality Gate, trigger CI, push to deployment
   branches or invoke Coolify on every visual or small code change.**
5. Only when the coherent work is ready for publication, stage the exact
   source, run the established **full native aggregate Quality Gate once** on
   that staged set, satisfy the Git hooks, reconcile the current `v1` and
   publish through the authorized Git workflow. Repeat the full gate only if
   the release input changes materially or a previous receipt becomes invalid.
   Production health and authenticated acceptance are distinct checks.
6. If a scenario genuinely requires real SSO/OIDC or access to a protected
   deployed Control Panel session, **ask the operator to authorize in their
   own browser**. Never invent users, obtain credentials from unrelated
   systems, turn off production auth, or use live write permissions merely
   to speed up local frontend testing. The local rig below requires no
   human OAuth login.

## Isolated real API + frontend, without OAuth

This rig starts the **real Control Panel API router**, isolated in-memory SQLite (real handler transactions for the active run)
and a persistent synthetic Grafana owner policy. It also starts a private, loopback-only
identity-verification fixture and an ephemeral browser session façade.
Production Gateway, ZITADEL, PostgreSQL, Valkey and provider credentials
are not accessed. There is **no production authentication bypass**:
the development binary is compile-time feature-gated and is not included in
the normal production API build. All listeners bind to `127.0.0.1`.

From the root of **the selected task worktree** in the Server workspace,
start a dedicated Server job for the native backend:

```sh
cargo run --locked --offline \
  --manifest-path services/control-panel/api/Cargo.toml \
  --features local-ui-dev --bin briareus-local-ui-dev -- 18080
```

In a second Server job, from `services/control-panel/ui/` **in the same
worktree**:

```sh
bun install --frozen-lockfile
VITE_CONTROL_PANEL_DEV_BACKEND=http://127.0.0.1:18080 \
  CONTROL_PANEL_UI_PREVIEW=false \
  bun x vite --host 0.0.0.0 --port 5189 --strictPort
```

Open `http://server-mcp-hand:5189/admin/` in Internal Playwright from the
Server private network. On an authorized local workstation use its loopback
host instead; neither address is a public deployment URL. The Vite proxy
forwards `/api/*` (including same-origin WebSocket upgrades) to the local
Rust rig. No OAuth redirect or external login is needed. The test session is
delivered only by the local rig; API operations still use a verified local
principal, CSRF context, revision checks and the real Rust administrative
handlers. The local identity fixture is **not** a replacement for Gateway
authorization acceptance.

The local API's loopback Gateway fixture also provides 132 clearly
synthetic MCP calls (including cursor pagination, safe request/response projections and
private OIDC actor labels). It is consumed through the **real** Control Panel
API routes and shared `gateway.calls` WebSocket, not by mounting an isolated
Calls component. Use `/admin/#calls` in the complete `App.vue` shell for
visual diagnosis, with the real top bar, sidebar, routing and theme. Existing
`tests/*.fixture.html` files are automated component regression inputs,
**not** the operator-facing diagnostic interface. Do not open those as the
main UI or interpret their missing navigation as an application defect.

### Local Ghidra project

The local Ghidra Hand requires a persistent, writable job journal even on
loopback. Set `GHIDRA_MCP_JOB_ROOT` to an existing private directory for this
instance, or use the supervisor's `GHIDRA_WORKER_CONTROL_DIR`. Only one Hand
can own the journal. Check the project's queue before reviewing job history.

Set `BRIAREUS_LOCAL_GHIDRA_PORT` on the local API process to the port of a
separate Ghidra Hand running on 127.0.0.1. Set the API's
`BRIAREUS_LOCAL_GHIDRA_SERVICE_TOKEN` to that local Hand's private
`BRIAREUS_SERVICE_TOKEN` for policy and restart requests. Keep it out of Vite.
Use a supervised worker with `GHIDRA_WORKER_CONTROL_DIR` for settings and
restart, and local PostgreSQL and Valkey for autosave. Use a dedicated local project
directory with independently imported binaries. The panel calls the normal
Hand and Java worker, including real writes to that directory. Never point
this at a forwarded production port. With the variable unset, Ghidra stays
disconnected. Other local fixtures and session checks remain in effect.
Open `/admin/#services/ghidra/projects` through the Vite server.

For live statistics use a disposable loopback Valkey with the default user
and database 0. Set `BRIAREUS_LOCAL_GHIDRA_VALKEY_PORT`,
`BRIAREUS_LOCAL_GHIDRA_VALKEY_PASSWORD` and
`BRIAREUS_LOCAL_GHIDRA_VALKEY_NAMESPACE` on the local API to match the
local Hand with `DEPLOYMENT_ENVIRONMENT=local`. Only the statistics
subscriber uses this connection. The other fixtures remain isolated.

On WSL checkouts that cannot enforce Unix file modes, set
`BRIAREUS_LOCAL_UI_STATE_ROOT` to an existing private absolute directory
on the Linux filesystem. The API stores `.local/ui-dev` under that directory
and still requires the encryption key to be private.

For deterministic local scenarios, the feature-gated rig accepts
`POST /api/local-ui/diagnostics` with the current local session's
`X-Briareus-CSRF` header and a JSON string action:
`"complete_latest"`, `"gateway_unavailable"`, `"gateway_available"`, or
`"reset"`. Changes appear via the normal five-second node-wide Gateway
reconciliation, not a browser-side event injection. This endpoint exists only
in the loopback `local-ui-dev` binary; it is absent from production routes.
The disposable full-shell Chromium regression is
`bash tests/run-full-app-diagnostics.sh` from the UI directory; it runs a
separate loopback API (18081), Vite (5191), and disposable Chrome (CDP 9327)
process set, not the operator's open tab. The browser test requires a locally
installed Chromium/Chrome binary; Rust/Bun tests alone do not validate pixels
or pointer interactions.

The local rig also exposes an explicitly synthetic, session-protected guidance
fixture for `analysis-g`, `grafana`, and `server` at `/api/guidance/{hand}`.
It supports in-memory Base/User editing, a shared character budget, scoped
selection and rejection of over-budget changes. This fixture is **not** the
real Hand private guidance API, PostgreSQL persistence, or cross-account
identity acceptance. Its data resets when the local backend stops.

For an optional native PostgreSQL-backed guidance acceptance (no Docker),
start an isolated PostgreSQL binary on loopback with a disposable database,
then launch the same `local-ui-dev` binary with
`BRIAREUS_LOCAL_GUIDANCE_PG_URL=postgres://<local-user>@127.0.0.1:<port>/<test-db>`.
This local-only connection selector makes the fixture use the real shared
`GuidanceRepository` SQL migrations, reads, writes and configuration table;
base/user prompts and the character limit persist across local API restarts.
The local identity and Hand catalog remain synthetic, so this is not live
production Hand authorization, real OIDC, or a two-account security test.


The rig stores a private demo encryption key and Grafana policy under
`<worktree>/.local/ui-dev/` with restrictive permissions. It seeds a
**synthetic** `demo-grafana` account on each startup. Account edits use the
real API and SQLite transactions, but this test database is in memory and
resets when the backend stops. The credential is deliberately invalid and
must never be replaced with a production secret.
The Grafana owner policy is local and revision-checked, so UI module toggles,
write modes, disabled tools and save failures can be exercised without
calling the real Hand. Other unconnected Hands and provider verification
calls fail explicitly instead of reaching real external services. Do not
misreport their unavailable flows as working; use a separate approved local
fixture for their owning provider when needed.

To validate without relying only on browser presentation, use local HTTP
checks:

```sh
curl -fsS http://127.0.0.1:18080/health
curl -fsS http://127.0.0.1:18080/api/identity/session
```

Test invalid/missing session context and HTTP mutation rejection, real
`/api/accounts` and `/api/settings/grafana` reads/writes through the
connected UI, 409 conflict handling, refresh, browser Back/Forward, and
repeated save/reload. Verify that only files inside `.local/ui-dev`
change. Stop only the two jobs belonging to this worktree when finished;
do not clear another agent's browser tabs, cache, database or credentials.

## Scope of evidence

- **Local API acceptance:** real routing, in-process SQLite transactions, Grafana
  revision policy, local CSRF/session proxy and UI state integration.
- **Not tested by this rig:** real ZITADEL/OIDC, user-role provisioning,
  protected production Gateway, live PostgreSQL, live Grafana or SigNoz
  mutations, provider credentials, cross-node deployment and browser OAuth.
- **Release acceptance:** native aggregate gate, CI, actual Coolify image
  and authenticated production MCP/UI remain independently required.

The application source and API test contracts remain authoritative. Do not
add this local authentication fixture to Docker Compose images or enable
the `local-ui-dev` feature in production.

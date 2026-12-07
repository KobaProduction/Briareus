# Control Panel UI

Standalone Vue 3 + TypeScript + Vite + Tailwind CSS Control Panel frontend.

## Isolation boundary

The frontend container is built with `services/control-panel/ui/` as its Docker build context. The build cannot read or copy the Rust API/Gateway source, root development `Dockerfile`, `uv.lock`, or backend Compose topology.

For a standalone Coolify application use:

- branch: `v1`;
- source/build context: `services/control-panel/ui`;
- Dockerfile: `services/control-panel/ui/Dockerfile`;
- container port: `8080`.

The saved Coolify Base Directory and Compose Location must be verified on the
actual resource; source layout alone does not update existing deployment settings.

No backend container is required to build or start the frontend.

## Runtime modes

### Preview

Set `CONTROL_PANEL_UI_PREVIEW=true` only for an explicit frontend preview. Preview uses local demonstration state and makes no Control Panel API requests. Missing runtime configuration defaults to connected mode and never admits a user from browser storage.

### Connected

Connected mode is the default. `CONTROL_PANEL_UI_PREVIEW=false` is already the default.

The frontend container is a static SPA only. It does not know the Control Panel API origin and does not proxy API traffic. The public MCP gateway owns routing:

- `/admin/*` -> frontend container, stripping the `/admin` prefix before forwarding;
- `/api/*` -> Control Panel API;
- `/api/realtime` -> Control Panel realtime WebSocket;
- `/api/browser/operator/ws` -> Browser Operator WebSocket.

## Architecture boundaries

- `app/` - composition root and global design tokens;
- `pages/` - route-level screens;
- `widgets/` - large reusable regions;
- `features/` - user-facing capabilities;
- `shared/api/` - typed backend transport;
- `shared/ui/` - repository-owned shadcn-style primitives;
- `shared/lib/` - framework-independent helpers and browser-local UI preferences.

Shared application state belongs to Pinia. Persistence is opt-in for UI preferences only. The session view and its request context are memory-only; no provider credentials or OAuth transaction records belong in browser storage. Operational caches, connection state, notifications and telemetry buffers are not persisted. Gateway authorizes requests against the current session and API verifies its private identity ticket and node role.

## Discovered MCP services

`bootstrap.services` is the authority for the provider catalog. Each entry has
`id`, `name`, `group`, `connected` and its public `mcp_path`; `checked_at` records
when discovery checked the topology. The authenticated UI refreshes the catalog
and hides unavailable providers by default. The reveal switch shows disabled
entries. An unavailable deep link never mounts that provider's controls.
Unknown connected providers get their own MCP connection URL without requiring a
new hardcoded navigation entry.

Provider pages follow the UI groups under `pages/services/`: Version control
(`svc`), Web, Development, Infrastructure, Observability and Analysis. The
presentation groups do not change discovery IDs, permissions or transport
namespaces. Serena belongs to Development, and Server belongs to Infrastructure.
The Server page has Files and Terminal sections under `services/server/files`
and `services/server/terminal`; the previous `server/files`, `server/terminal`,
`files` and `terminal` routes remain supported. Internal and external browsers
are modes of the same Playwright MCP. Ghidra owns its projects and worker controls;
the Analysis MCP has its own independent connection. Frontend telemetry belongs
to Interface settings and is not an MCP provider.

## Interactive platform contracts

The frontend is organized by domain slices under `src/pages/<domain>/` and reusable feature code under `src/features/`. Cross-cutting browser infrastructure lives under `src/shared/`.

Current frontend infrastructure includes:

- `shared/i18n/` — RU/EN locale catalogs and persisted language preference;
- `shared/notifications/` — application-wide toast/notification bus;
- `shared/telemetry/` — sanitized browser telemetry facade and local diagnostic buffer;
- `shared/events/` — one topic subscription manager with explicit WebSocket readiness and a limited MCP Calls SSE fallback;
- `shared/navigation/` — shared route metadata, section resolution and hash navigation;
- `shared/api/` — domain contracts with one authenticated HTTP transport;
- `shared/settings/` — typed helpers for preserving full backend settings while domain pages edit only owned values;
- `shared/ui/DataTable.vue` — TanStack Table sorting plus TanStack Virtual windowing with an accessible `table/rowgroup/row/columnheader/cell` structure, explicit row indexes, and an end-of-scroll signal. `PaginatedTable` exposes known server totals/row offsets; `VirtualInfiniteTable` uses an unknown accessible row total while more rows are available. Table labels come from their owning screens, not backend identifiers. Neither the generic table nor its wrappers own route navigation or server-side filters.

### Dashboard snapshot and destructive-action contracts

Dashboard workspace/Ghidra metrics require a successful snapshot timestamp.
An uncollected or failed initial snapshot displays unavailable values, never
synthetic zeroes. A failed refresh can retain the last successful measurement
with an explicit stale indication; a measured zero is still valid.

Use the shared ConfirmationHost for destructive operations. HTTP mutations
remain in the dialog while pending; confirmation is single-dispatch, cancellation
does not send a request, and an ambiguous failure is shown without a retry action.
Route and identity changes discard unaccepted/queued intent, not effects already
sent to the server. Ordinary single-tab closure remains a directly addressed
browser operation. Browser cleanup and bulk close require confirmation; the
restore command uses the backend's history capability and correlated response
when available, with compatibility for the previous Hand version.

The Browser Operator correlates rapid tab selections when the Hand advertises
`correlated_selection`; frames received before the latest selection is
acknowledged are discarded. Recently decoded frames are held in a bounded,
memory-only preview cache (up to 8 tabs, 12 MiB encoded data, 60 seconds).
On reselection the matching URL's preview is visibly marked as loading until
a fresh frame decodes. It does not accept remote input. Navigation, tab
closure, browser reset, session disconnect and component unmount invalidate
the relevant previews. No screenshot is persisted to browser storage.
Stream generation IDs additionally reject obsolete frames and failures after
A/B/A selection. Recoverable inventory and screencast failures leave the
operator socket open and disable input until fresh state/frame evidence.
The visible panel refreshes even without window focus; refresh replies are
correlated when advertised by the Hand. A bounded missing-ack watchdog
reconnects only the operator socket, without replaying mutations or overriding
an explicit access denial. Unsupported input is a localized non-modal warning.

The Browser Operator keeps remote viewport and display scale separate. Presets
and an explicit custom width/height (320–7680 × 240–4320 CSS pixels) use the
existing page-scoped viewport API; only the confirmed response/current target
state updates the applied size. A confirmed resize restarts only the affected
screencast; its revision rejects old frames. Errors retain the last confirmed value. The
local UI preference (`briareus:ui:browser-view:v1`) is Fit or 25–200%; it changes only the
rendered image, with scrollbars for an enlarged image, not Chromium metrics.
Input coordinates use the actual decoded frame and rendered bounds. The tab
strip keeps the selected tab visible and exposes separate keyboard-accessible
select/close controls; the all-tabs popup filters title, label and URL.
Navigation submits one command with the selected target and request ID, shows
pending feedback, and accepts only a matching completion. A lost connection
reports an unconfirmed outcome rather than replaying navigation. Resolution
and display scale are available only in the unified Browser settings dialog,
alongside theme, tab policy and runtime controls. The compact toolbar keeps
agent access, agent developer mode, Restart and Settings on one row whenever
the available content width permits it. Items wrap at their intrinsic widths,
not at a device breakpoint; labels and touch targets stay intact. Restart's
accessible name and confirmation retain the explicit Chromium action.
Navigation feedback is a
fixed-size spinner inside the submit button with a screen-reader status, never
a new layout row. The compact connection icon offers a hover tooltip and a
click popover. It uses the actual selected URL, not the typed draft. When the
Hand advertises `connection_info`, opening HTTPS details requests a bounded
snapshot of Chromium’s visible security state and certificate summary for the
selected committed document. Unknown evidence stays unknown; the reply is
correlated and discarded on navigation, target change, disconnect or popup
close. The toolbar icon reflects only the URL scheme: HTTPS keeps the same
closed lock before, during and after the security request, HTTP shows an open
lock, and internal/unknown pages show information. The HTTPS lock denotes the
scheme, not a certificate verdict; security warnings and verified/unavailable
certificate details appear inside the popover.

### Navigation layout

The authenticated shell uses a fixed-width icon rail and a persistent top bar.
The expanded navigation overlays the main region instead of changing its grid
width. Main content and the navigation scroll independently, with stable scrollbar
gutters. Opening and closing navigation preserves content geometry and scroll
position. The trigger uses a shared Reka tooltip, exposes its expanded state, and
precedes the brand mark. Mouse hover expands the non-modal sidebar and leaving
it collapses it without blocking the main region; a click or keyboard trigger
pins the overlay until dismissed. Escape and outside click dismiss the pinned
overlay and restore focus. The main region is inert only during pinned mode.
Navigation closes after selecting a route.
The collapsed rail contains only core destinations and non-empty first-level
service groups, with the current group highlighted. Provider icons, child
links and the unavailable-service filter appear only in the expanded navigation.
Clicking a collapsed group explicitly opens that group and pins the overlay;
it never navigates to an arbitrary child. The Connections table uses the same
presentation taxonomy.

The overlay always starts closed. Its transient state is no longer persisted;
existing sidebar group and unavailable-service preferences are retained.
Service logos are generated SVG exports from the repository brand owner
(`python scripts/brand_assets.py frontend --check`); the UI uses a single
`ServiceLogo` component and an unknown-provider fallback. Analyzer-G and Analyzer-R are canonical service names supplied by discovery;
the UI renders them without renaming. Discovery IDs and public paths remain
unchanged.

### Skills Manager administration

The Knowledge / Skills Manager screen is organized around direct tasks rather
than an API representation: **Marketplace**, **Library**, **Versions**,
**Policies** and **Permissions**. The source and active-version status are available in a compact toolbar;
revision selection is in the Versions task view rather than a misleading
"active version" drop-down. Exact revision digests and file hashes are behind
explicit Technical details, not shown in the normal browsing path. Readable
package and skill titles are presentation-only; the API still receives exact
identifiers. The selected active version controls availability switches.
A retained draft can be inspected but cannot be served until separately
approved. When selected, switch controls are disabled with a focusable
explanation, not shown as newly revoked settings.

Marketplace has compact package cards with a hover/focus summary, a click/touch
popover of every skill and description, a one-click navigation to the filtered
Library, enabled counts and bounded ZIP export. GitHub **Check for updates**
resolves the source's default HEAD explicitly; it is **not** automatic polling,
nor a separate per-package update. When the source has a newer upstream commit,
**Import update** stages that exact commit as an immutable draft and opens the
Versions view for review; it never activates it. If that pinned upstream commit
is already retained as an imported candidate, **Review update** selects the
existing revision without re-import. When it matches the active revision,
there is no new update. History limits and conflict failures remain explicit;
manual pinned-commit import is still under Versions / Source settings. Native
installation guidance is behind its own dialog rather than occupying card space.

Library has a direct **Update library** action for enabled, already-approved GitHub sources. It calls the Hand owner-scoped `/sync` endpoint once, which checks upstream and atomically switches the active revision; no operator-supplied commit and no automatic polling. A current source is a no-op; modified active snapshots, full revision history or incompatible rules require review. The editor protects unsaved work before starting an update.

Library starts with compact, collapsible package groups. Filtering, package
navigation and the selected editor keep their prior guards. A source/package
can suspend a skill without resetting its own switch; a focusable pause hint
explains the effective state. A file's exact SHA-256 and infrequent destructive
operations live behind Details and actions. Saving text creates a candidate;
activation, source/version deletion and export still use the existing
confirmation/consent flows. Policies have their own task view and keep exact
service IDs internally.

Permissions shows a separate default-on agent update switch, saved with the current client grants and revision check; disabling it revokes only the built-in source-update tool, not existing advanced import/activate grants. Permissions otherwise shows human-readable agents and grouped actions, not OAuth hashes
or transport labels. An explicit Connection details disclosure retains the
verified OAuth identity for disambiguation (and a collision-safe confirmation
uses the exact identity). The same owner-backed grants, scope hierarchy,
revision check, revocation and invocation audit are preserved; the audit and
removal of a registered client are secondary disclosures. The user can grant
access at whole library, source, package or skill scope, with source-wide
requirements still enforced by the Hand. No new runtime dependency on Control
Panel is introduced.

UI acceptance requires RU/EN, wide desktop and 320–390px mobile widths, keyboard
and touch disclosure, source/package and skill disabled states, pending drafts,
explicit checking/importing updates, revision switching, permissions editing,
conflict handling and verified code-free horizontal fit. Isolated browser
fixtures use synthetic API responses, not production credentials or source
mutations. Real connected/browser acceptance remains a distinct gate after
publication. Existing byte-verified editor, ZIP export and user/source data
must remain intact.

### SigNoz alert permissions

The SigNoz Parameters tab edits the persisted per-account rule-write and
notification-test grants. Both start disabled. An account edit invalidates
its previous grant. Saving requires the loaded policy revision, and a
conflict requires reloading the current policy and account metadata.
No provider credential is held by this editor.

### Frontend telemetry contract

The browser must never receive an OTLP/Bearer secret. When telemetry is enabled it sends sanitized events to the same-origin endpoint configured by `CONTROL_PANEL_UI_TELEMETRY_ENDPOINT` (default `/api/telemetry`) using the existing authenticated browser session.

Gateway enforces the authenticated browser session and CSRF context, and the Control Panel API independently verifies the principal, node access and Origin. The API forwards accepted events as OTLP/HTTP protobuf logs to the common collector using the existing server-owned OTEL configuration; see [API telemetry contract](../api/README.md). Both browser and API project exports onto known event categories, route classes, approved enums and bounded numbers. Raw URLs, account/page/request identifiers, exception messages and stacks are not forwarded; local sanitized diagnostics remain available in the browser. The UI distinguishes acceptance of a batch by the API from collector delivery. It reports whether forwarding is configured when that information is returned by the API.

Runtime variables:

- `CONTROL_PANEL_UI_TELEMETRY_ENABLED=true`;
- `CONTROL_PANEL_UI_TELEMETRY_ENDPOINT=/api/telemetry`;
- `CONTROL_PANEL_UI_TELEMETRY_SAMPLE_RATE=1`;
- `CONTROL_PANEL_UI_EVENTS_MODE=hybrid` (`mock`, `hybrid`, or `websocket`);
- `CONTROL_PANEL_UI_EVENTS_URL=/api/realtime`.

`hybrid` uses the unified Control Panel WebSocket as the primary transport and retains the existing MCP Calls SSE stream only as a compatibility fallback during migration. Deployment may switch to `websocket` after the fallback is no longer required. Every open authenticated tab maintains its own realtime connection independently
of focus and visibility. It sends a ping every 15 seconds, requires pong
within 10 seconds, and reconnects stalled or closed sockets. A browser-frozen
tab suspends liveness timers. Reconnect, transport changes and return to the
foreground reconcile the calls journal against the API; no continuous REST
polling is introduced. Each topic is ready only after its subscription acknowledgement. Domain stores reconcile authoritative snapshots before claiming synchronization. SSE only carries call inserts and is explicitly limited; it does not establish synchronization for settings, accounts or call deletions. Delete and clear notifications trigger reconciliation across open WebSocket clients.

The implementation roadmap and backend follow-ups are tracked in GitHub issue #233.

### Production admin routing

The Control Panel UI is built for the public base `/admin/`. Browser-visible assets and runtime configuration use that prefix, while Control Panel API and WebSocket calls remain root-level `/api/*`.

The public gateway owns the split:

- `/admin/` and `/admin/*` -> frontend container with `/admin` stripped upstream;
- `/api/*` -> Control Panel API;
- MCP surfaces remain independent.

The frontend nginx serves only static SPA files and `/health`; it must not proxy Control Panel API or WebSocket traffic.

## Interaction regression tests

Use `bun install --frozen-lockfile`, then `bun run --bun typecheck` and
`bun run --bun build`. The frontend workflow runs `bun test` and `bun run --bun build` on
changes to this directory; run `bun run --bun typecheck` separately if needed.

Component tests mount the real Vue table and account panel. Provider calls are
mocked, so tests never verify, create, or delete production accounts. Happy DOM
has no layout: virtual table tests use deterministic virtual positions to test
both render branches; browser scroll/layout and native keyboard activation still
require browser acceptance. Keep those validation levels separate.

### Account commit identity

Version Control → GitHub/GitLab → Accounts → Edit account (or Add account)
contains the account-specific Git commit name/email pair. Both empty use that
account's provider identity; a complete pair overrides default local Git
author/committer metadata. Partial or invalid input blocks saving. A metadata-only
edit keeps the existing credential and needs no new provider verification.
Reauthorize existing checkouts before creating new commits. The setting does not
switch accounts, rewrite commits or provide a verified signature. The old
provider-level editor has been removed. Older API account snapshots omit the
pair; existing-account editors only expose it when supported. On opening a
saved account, the bounded candidate check resolves the actual automatic
name/email and displays them as input placeholders, never as saved values.
New or changed credentials receive a fresh preview on Test. The preview is
cleared when the connection draft changes and obsolete replies are ignored.
Missing provider metadata is shown explicitly and may be checked again. Verification
errors use localized provider-specific categories and the upstream HTTP status;
a failed persisted check is visible above the account table and in its action
tooltip. Successful rechecks clear the error. Action tooltips use the shared
portal component, and the table's scroll canvas covers all grid tracks so the
header/row backgrounds do not end before the actions at narrow widths.
The `--diagnostics-only` CDP fixture checks these behaviors without production
credentials or destructive actions.

### Provider account credential editor

The account editor uses native provider/auth selectors inside the modal and
repository-owned switches. GitHub App authentication accepts the numeric App
ID and an RSA private key in PEM format, either a local file (64 KiB maximum)
or explicitly pasted multiline text. A Client secret is not a private key;
OAuth user authorization is a distinct flow. The UI validates the PEM envelope
before submission; the provider verification endpoint performs actual key and
identity verification. Loaded key text is hidden until explicitly revealed.
Other auth types retain their token fields and existing wire values. The
GitLab CI job-token selection explains its job lifetime and limited operations,
and does not show the inapplicable commit identity editor. Credentials
are held only in the current draft and sent to the existing verification/save
API. Changing the auth type or App ID requires replacement credentials; a blank
field may retain an existing credential only for the unchanged auth identity.

The isolated `tests/account-editor.fixture.html` mounts the real account panel
with synthetic provider responses and blocks production HTTP. Build with
`bun x vite build --config tests/account-editor.vite.ts`, then serve it with
`bun x vite preview --config tests/account-editor.vite.ts --host 127.0.0.1 --port 4188 --strictPort`.
Use a disposable Chromium with CDP on loopback port 9223 (no production profile).
Run `bun tests/account-editor-cdp.ts` using the existing frontend Bun
runtime. The CDP transport uses the exact local fixture URL and does not
require Python, `websocket-client`, or additional packages. Supply only
synthetic PEM files named `fixture.pem` and `invalid.pem` in the disposable
browser's `/fixture` directory. The valid-format fixture contains a deliberately
non-cryptographic base64 payload (`Zml4dHVyZQ==`) between RSA PRIVATE KEY
markers. It tests input handling, not provider authentication. Expect
`ALL ACCOUNT EDITOR CHECKS PASSED` after the create/edit, keyboard and pointer,
PEM upload, reset and narrow localized layout checks. Stop only the disposable
browser and fixture server and remove the ignored fixture output afterwards.

### Browser layout regression

After `bun run build`, serve the built **preview** on an isolated loopback
origin. This browser-only regression fixture checks actual Chromium geometry,
scrolling, localized labels, focus, group state, first-level rail, Server and VCS
section routing, hover, tooltips, all branded SVGs,
and browser toolbar typography
without a backend or production session. From the UI owner directory:

```sh
preview_dir=$(mktemp -d)
ln -s "$PWD/dist" "$preview_dir/admin"
cp tests/check-sidebar-layout.html "$preview_dir/index.html"
bun x vite preview --host 127.0.0.1 --port 4187 --strictPort --base / --outDir "$preview_dir"
```

Open `http://127.0.0.1:4187/` and verify that the fixture reports
`ALL CHECKS PASSED`. The built runtime config must have `preview: true`.
Stop the server afterwards; remove the temporary directory's symlink and
fixture file, then the directory. Loopback provides the secure context
required by the browser's UUID API.

### Connection information regression

The HTTPS popover owns an explicit Reka `PopoverAnchor` outside the tooltip's
positioning context. Both interactions share one button, but each floating
surface has its own anchor. Do not nest the default popover anchor inside a
second Popper root.

Run the isolated, connected Browser Operator fixture to verify actual geometry
and trusted Chromium input, not just the presence of a portal element. From the
UI owner directory:

```sh
bun x vite build --config tests/browser-connection.vite.ts
bun x vite preview --config tests/browser-connection.vite.ts \
  --host 127.0.0.1 --port 4187 --strictPort
```

In a disposable Chromium profile, expose CDP only on loopback port 9222 and
open `http://127.0.0.1:4187/tests/browser-connection.fixture.html`. Run
`bun tests/browser-connection-cdp.ts` using the existing Bun toolchain.
The shared test-only CDP client validates exact loopback fixture identity;
there is no Python or third-party WebSocket client dependency. The fixture
supplies a synthetic session and certificate response; it does not contact production or validate real TLS.
It is built into an ignored `.local` directory, never the deployed UI bundle.
Expect `ALL CONNECTION CHECKS PASSED` after the wide/narrow hover, click,
certificate arrival, stable icon, refresh, geometry, focus, dismissal,
unified settings, and localized toolbar geometry at content widths 240–1024px. Shut down
only the disposable browser and fixture server afterwards.

## Identity and preference migration

This UI revision requires the Gateway session contract. Gateway owns
Authorization Code + PKCE, provider token exchange, validation and renewal.
The browser calls same-origin `/api/identity/login`, reads
`/api/identity/session`, and signs out through `POST /api/identity/logout`.
Gateway sets an HttpOnly session cookie (Secure on HTTPS); the SPA keeps only
the returned session view and a session-bound request nonce in memory.
All connected API/SSE requests include that context; browser WebSockets use
the corresponding session subprotocol, never a provider bearer token.
Account changes abort obsolete requests and clear per-account caches and
telemetry. A stale operation is never replayed under the new account.
A reload reuses the active Gateway session. Gateway restart requires a new
login because the current native session store is process-local. Sign-out
revokes the local Gateway session; it does not promise provider-wide SSO logout.

Legacy OIDC browser storage keys are removed without reading or transferring
their values. A rollback must restore the matching previous UI, API and Rust
Gateway revisions, not run the new UI against the old browser configuration
endpoint. See [machine authentication and deployment](../../../docs/oidc.md#machine-authentication-and-deployment).

UI preferences move to `briareus:ui:v1`. On the first read without that key, the UI
copies valid values from `mcp-bridge:ui:v2`, or the older `mcp-management:ui`
schema. The old entries remain available for rollback; credentials and auth hints
are never migrated into authority. Existing API `management` settings fields and
`management.events` topic remain wire identifiers during this source migration,
not component names. Their eventual removal requires a coordinated contract
migration, separately from browser preference migration.

Runtime inputs use `CONTROL_PANEL_UI_*`; the Vite-only proxy target
`VITE_CONTROL_PANEL_DEV_BACKEND` now points to Gateway (default
`http://localhost:18080`), not directly to API. It preserves Host and forwards
WebSocket upgrades. For connected local development the browser-visible origin
must match Gateway's canonical origin and registered callback exactly.
Existing deployment operator values must be mapped deliberately; no live ENV
rename is implied.

The identity transition requires existing local-password panel users to sign in
again through ZITADEL. An old `management_admin` session is not an identity
mapping, even when the display username matches. Backend account/config/audit
rows and encryption/signing keys remain preserved; reauthentication does not
authorize database reset or a live rollout. Telemetry uses the same session-bound request context as other API requests; a Beacon cannot supply that required header.

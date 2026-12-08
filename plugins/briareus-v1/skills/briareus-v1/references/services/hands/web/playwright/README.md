# Playwright

One browser provider with internal and external modes at `/mcp`. Internal browser tools
and the Browser Operator attach to the independent Chromium dependency. External mode
adapts an explicitly configured, user-managed official Playwright MCP to the same public tools.
The provider owns Browser Operator `/operator/ws` and private `/cdp/page/{target_id}` routes.
The native CDP transport does not require Google's Chrome DevTools MCP package. Internal `browser_screenshot` and `browser_snapshot` capture the selected authorized target through a short-lived, dedicated page CDP socket rather than the shared browser-wide control connection. Full-page screenshots retain explicit CSS document dimensions and the existing 100-million-pixel and 32-MiB publication bounds. Both browser operations retain their existing per-page serialization, policy and active-tab protection; failures never silently fall back, restart Chromium or replay an uncertain capture. All Playwright MCP failures preserve severity and attach fixed `mcp.failure.stage` and `mcp.failure.category` labels to the existing single OTLP error event and span; no page content, URL, selector or raw exception text is exported. Each admitted MCP invocation also produces correlated INFO logs and stage spans in SigNoz (`body=Playwright MCP flow`, attributes `mcp.flow.id`, `mcp.flow.route`, `mcp.flow.session_id`, `mcp.tool`, `mcp.flow.stage`, `mcp.flow.outcome`, `mcp.flow.detail`). Traced stages include routing, Valkey history, one-shot admission, upstream MCP initialization, catalog lookup, tab inventory and actual upstream tool method/result. Only allowlisted route/stage data and bounded protocol identifiers are exported, never request bodies, authentication credentials, URLs, selectors or page content.

Browser downloads share `SERVER_MOUNT_PATH/browser/downloads` with Server. Browser profile
volumes and external browser policy retain their existing ownership and configuration.

When the independent Chromium process exceeds its container memory cgroup limit,
Linux may terminate Chromium renderers while Supervisor and the overall container
remain running. This can surface as a CDP handshake timeout, an HTTP 502 from
the private CDP nginx proxy, or a closed browser context; these are real runtime
failures and must remain observable as errors. Check the Chromium container's
`memory.events` (`oom_kill`), relevant kernel logs and the configured memory
limit before assuming a provider bug or increasing timeouts.

The Hand is a native Rust service. It attaches directly to Chromium's private
browser CDP WebSocket; no Python or Node.js driver is part of the production
image. The existing external session owner is reused, without changing the
upstream application, browser extension, authentication, or network settings.


## Named managed sessions and English agent guidance

A separate, opt-in **named External session** is selected with a `session_id`
(`bs_...`) rather than a process-global External mode. Calling
`browser_pages()` without a selector **always uses Internal Chromium**. When the
user explicitly asks for an External browser, agents can follow this workflow:

1. `browser_sessions()` lists the Briareus-owned named sessions and their
   connection states. It does **not** enumerate arbitrary Chrome groups owned by
   another client or disconnected gray groups.
2. `browser_session_create({"label":"Agent review"})` creates durable metadata
   with administrator-defined default rights. An optional `rights` object
   requests narrower rights but cannot exceed the administrator's defaults. It does not open a Chrome tab or initialize a connection. New sessions are **not armed** for an upstream connection until the administrator explicitly enables the one-shot approval in Control Panel.
3. `browser_connect({"session_id":"bs_..."})` reuses a currently connected
   **separate upstream MCP client** for that session. Starting a new client
   requires one administrator-approved `connection_armed` grant; it is consumed
   before contacting Chrome and its attempted initialization is recorded in
   the existing node Valkey. The official extension may still require browser
   approval. A restart is not itself approval to make a second group.
4. Poll `browser_status({"session_id":"bs_..."})`, then inspect
   `browser_pages({"session_id":"bs_..."})`. Pass that session ID with later
   actions. Supplying an existing `page_id` acts on the existing tab; omitting
   `page_id` from an explicit `browser_open` opens a new tab **within that named
   session**, without the legacy `new_tab` confirmation flag.
5. `browser_disconnect({"session_id":"bs_..."})` affects only its named session. Multiple agents
   may deliberately select the **same** session and accept upstream tab-selection
   contention; distinct named sessions have separate clients, tab handles,
   snapshot refs and operation locks.

The full English (ASCII text) agent instruction is editable in Control Panel alongside
session/tab permissions. It is returned from MCP `prompts/get` using the fixed
name `browser_workflow`, and appended to important `tools/list` descriptions.
MCP clients may cache tool descriptions or not fetch prompts automatically;
refresh/reconnect the MCP catalog after editing guidance. Neither an available
External connector nor knowledge of a session ID is an additional Briareus
user-confirmation step: **Internal-first is guidance**, not a hard approval gate.

### Owner-managed configuration and permissions

The Playwright Hand owns its own `playwright_hand.configuration` row in the
node's existing PostgreSQL database. The native schema is created on the first managed-policy operation, not on
Internal Chromium startup. The table stores an optimistic revision, English MCP prompt,
named session labels, External endpoint, administrator-set default grants, session rights and optional per-tab
rights. Database reads happen at each named-session operation; a database
outage denies managed operations rather than using stale permissions. The
PostgreSQL connection is lazy and migration is retryable: an outage or an
incompatible stored record must **not** prevent the independent Internal
Chromium and legacy External connector from starting. Invalid stored policy
is never replaced with permissive defaults.
A `connection_armed` boolean on each named session is an **operator-controlled,
one-shot grant**; newly created and migrated sessions default to false. It is
consumed using PostgreSQL revision checks before any new Chrome connection
attempt. The **existing Valkey**, via existing `VALKEY_URL`, `VALKEY_USERNAME`,
`VALKEY_PASSWORD`, `VALKEY_NAMESPACE` and `DEPLOYMENT_ENVIRONMENT`, keeps a
separate no-expiry marker recording that each named or legacy connection may
have opened a Chrome group. The marker survives Playwright Hand restarts and
prevents implicit duplicate approvals. This is connection *history*, not
persistent authorization or an MCP transport session; Valkey alone cannot
reattach the official extension to a disconnected Chrome group. The V1 Valkey
is RAM-only, so a Valkey restart may lose the marker, but the consumed durable
PostgreSQL arm remains false and still prevents automatic new groups.
An unreachable Valkey blocks new group initialization; it cannot broaden rights.
No extra service, database, or environment keys are required.

The persisted record may also contain the typed `external_runtime_policy`
compatibility object used by earlier administration. It is validated and
preserved across Hand and Control Panel API reads/writes; it is **not** an
additional source of named-session grants, nor an environment variable or
separate database. Unknown configuration fields remain rejected.
The Control Panel API uses a fixed, service-token-authenticated, private HTTP
management contract at `/internal/playwright/administration`, and never reads
or writes Playwright-owned tables directly. The Hand can run and serve managed
sessions with both panel applications absent. The old unnamed External client
still uses transitional Panel-owned settings and remains separate pending #594.

The default rights for newly created named sessions are Read, Navigate and
Interact; Developer, Files and Unsafe Code are off. Tab-level restrictions are
bounded by the parent session rights. Overrides bind to the opaque `ext_...` page handle in that session. The
upstream extension provides positional indices and title/URL, not a durable
physical Chrome tab ID. When a managed agent navigates or interacts with a
specified tab, the Hand preserves its page handle **only after verifying that
the selected tab is uniquely addressable and every other tab is unchanged**;
per-tab grants and revocations therefore survive verified Hand-owned navigation.
Element references remain snapshot-scoped and must still be refreshed.

If a user, the extension, or another client changes a restricted tab outside
the managed session, the missing/stale handle **blocks all agent operations in
that named session**, including page listing and new-tab creation; the broader
session rights are never silently substituted. The authenticated operator can
still use **List connected tabs** in Control Panel, remove the stale override,
then apply the same restriction to the newly observed tab before saving.
Explicitly removing an override restores its parent session grants. A closed
restricted tab or a Hand restart can require the same rebind process. Since
the upstream does not expose immutable tab identity, an indistinguishable tab
replacement between two observations cannot be detected; use session-level
restrictions for guarantees that must survive arbitrary external changes. `run_code_unsafe` requires Read, Interact, Developer and Unsafe Code to be
explicitly enabled; normal JavaScript evaluation requires Read, Interact and
Developer rights.

Managed sessions are a built-in part of the Playwright Hand; there is no
separate enable flag or additional database service. The Hand uses the existing
node PostgreSQL by default, with the same standard `POSTGRES_HOST`,
`POSTGRES_PORT`, `POSTGRES_DATABASE`, `POSTGRES_USERNAME`, and
`POSTGRES_PASSWORD` settings as other V1 Hands. In Coolify, link the already
existing environment-scoped Shared Variable `POSTGRES_PASSWORD` using
`{{environment.POSTGRES_PASSWORD}}` on each Playwright resource. Do not copy
the secret or create Playwright-specific credentials. Managed operations
report static, actionable errors for database outage, malformed stored JSON,
failed policy validation or a revision mismatch. Their existing MCP error
telemetry includes fixed `mcp.failure.stage=session_policy` and a specific
`mcp.failure.category`, without publishing configuration contents or secrets.
When the database is unreachable, initialization retries on the next managed
request; neither Internal Chromium nor the previously configured unnamed
External connector is disconnected.

An explicitly selected `PLAYWRIGHT_DATABASE_BACKEND=sqlite` and
`PLAYWRIGHT_SQLITE_PATH` are reserved for isolated local fixtures and are not
configured in production Compose. Session
metadata survives Hand restarts, but **active MCP/extension transport ownership
is process-local**; reconnecting may require manually selecting the correct
group in the extension. Never auto-close orphaned Chrome tabs to hide this.

The legacy shared External settings remain under the collapsed compatibility
section of the Control Panel; the managed-session editor is primary.

The upstream MCP and official Chrome extension must independently support
multiple simultaneous client sessions. Source-level unit tests cannot prove
browser-group isolation on a particular installed extension version; verify a
real two-agent/two-group acceptance before production rollout.

## Backend routing

The `mode=external` examples below describe the **legacy unnamed connector only**.
When any named session is configured, this legacy connector cannot create another
Chrome group: call `browser_sessions`, select its `session_id`, and pass it to
`browser_status`, `browser_pages`, `browser_connect`, and subsequent actions.
Do not treat a disconnected legacy-browser error as an instruction to retry
`browser_connect(mode=external)` when named sessions exist.

The public MCP catalog has a fixed 29 tools (the original 27 plus two named-session operations). It does not append the upstream
browser tool catalog or advertise duplicate `external_*` browser tools. Internal
is the default. The shared MCP HTTP transport is stateless, so mode is explicit
per call; connecting External never changes another caller's default.

- `browser_connect({"mode":"external"})` starts/reuses the configured upstream
  connection. The owner may need to approve access in the existing browser.
  Poll `browser_status({"mode":"external"})` to observe readiness and capabilities.
- `browser_pages({"mode":"external"})` and
  `browser_open({"mode":"external","url":"https://example.com"})` explicitly
  choose External when no page handle is supplied.
- Use the returned `page_id` for `browser_snapshot`, `browser_click`, `browser_fill`,
  `browser_press`, `browser_select_option`, navigation, or close. Opaque External
  handles imply External; a contradictory explicit mode is rejected. Calls without
  mode or an External handle use Internal. Status without mode preserves the
  existing Control Panel response contract; explicit mode adds routing capabilities.
- `browser_disconnect({"mode":"external"})` explicitly disconnects the shared
  upstream session, affecting other External callers. It does not stop Chromium.
  The four old Control Panel lifecycle RPC names remain unadvertised compatibility
  entry points for independently deployed existing consumers.

External page handles represent uniquely identifiable upstream tab titles and
URLs, not raw positional indices. Unchanged unique tabs retain their page IDs
across unrelated additions, removals, reordering and neighboring navigation.
A changed tab receives a new handle if the change is observed out of band;
verified navigation or interaction initiated by the Hand preserves the
original selected-tab handle. Read-only revalidation of the same
approved MCP session also preserves these page IDs while invalidating element
references. A new upstream MCP session or explicit Disconnect invalidates all
old page IDs. Element references are invalidated on inventory change and must
be refreshed through a snapshot. Equal title/URL
pairs are ambiguous and cannot be acted on. The official extension does not
expose stable physical Chrome tab IDs through Playwright MCP, so a deleted tab
replaced by an indistinguishable tab between inventories cannot be detected.

**Agent workflow:** start with `browser_status(mode=external)` and
`browser_pages(mode=external)`. Reuse the returned `page_id` for
`browser_open(url,page_id)` when navigating an existing tab. Calling
`browser_open(url)` with no page ID is **rejected in External mode whenever
an approved tab already exists**, preventing accidental duplicates. Set
`new_tab=true` to explicitly add another Chrome tab; if the approved group
is empty, the first tab may be created without it. It is not a way to select
an already open Chrome group. Calls without `mode=external`
and without an external page handle route to Internal Chromium regardless of
the previous Connect result. Page selection, verification and an action are
serialized through the existing upstream connection owner. References belong to
the latest External snapshot and exact page; refresh after actions or another
snapshot. This cannot make independent physical browser changes atomic. Stale
or ambiguous identities are rejected; an uncertain outcome is not automatically
replayed, and an External failure never falls back to Internal.

Status reports the supported common operations and explicitly available
provider-specific capabilities. `browser_capability` invokes a named advanced
operation on an External page using the advertised argument schema; its reply is
the actual provider result. Target arguments use opaque snapshot references or an
explicit `selector:` prefix. Remote paths are not shared-workspace files. Native
workspace upload/download, native load-state wait, native viewport override,
managed process controls and other native-only operations are not silently
emulated. Shared-workspace screenshots require actual inline PNG data; when the
provider returns only a remote file path, use the explicitly remote screenshot
capability instead. The provider's unsafe code capability is never used to
implement normal browser actions. Whole external browser shutdown is not mapped
to managed Chromium's close-all operation. External resources, resource templates
and prompts retain their namespace and existing connection lifecycle.

The user owns deployment, availability and access configuration of the external
MCP. Briareus only connects to it and operates within the configured session.
The official Chrome Extension grants a particular selected group or set of
tabs, not all Chrome windows: the upstream `browser_tabs` API has no
`list_groups`, `reattach_group`, or `ungroup_orphan` operation. Briareus cannot
truthfully list or clean groups it has never been granted. The official
Extension 0.6.0 intentionally colors orphan groups gray when its relay channel
closes; it does not destroy them. Closing actual user tabs just to hide a
gray group is not an acceptable replacement for group-only cleanup.

### External extension connection continuity

Briareus maintains one shared external MCP client for all callers of this Hand.
Repeated `browser_connect(mode=external)` while a connection is active or
already initializing reuses the same session and approval task. If a browser
operation times out, the Hand never replays its unknown outcome or replaces
the MCP transport merely because the tool call failed. Instead, it retains an
open upstream session, disables further operations, and requires a read-only
catalog/tab revalidation through Connect before resuming.

When the upstream session is **actually closed**, Connect reports
`manual_recovery_required` rather than silently opening a second Chrome
tab group. A Valkey marker preserves this warning **across Playwright Hand
redeploys** instead of losing it with process memory. To make a fresh named
connection, the administrator must explicitly arm one new attempt; the
existing transport, when alive, is reused without consuming another grant. The Control Panel's explicit Reset is a deliberate new-session
request, **not a promise to restore tab ownership**. The official Playwright
Extension retains disconnected tab groups as gray groups; where supported,
choose the **existing gray group** on the upstream approval page rather than
a new blank tab. A Chrome debugger detach, restricted-frame navigation or
extension-relay failure is owned by the upstream extension and requires
upstream diagnosis; a Briareus MCP transport repair cannot force Chrome to
regrant an abandoned debugger attachment.

The separately launched upstream `playwright-mcp --extension` process owns
`PLAYWRIGHT_MCP_EXTENSION_TOKEN`, profile selection, session name and any
upstream resume behavior. A token saved in the current Control Panel is a
**future managed-launcher setting**, not automatically supplied to that
independent process. Upstream `--resume-session --session-name` requires
a compatible extension version, a configured token and a unique matching free
gray group; without those prerequisites it can create a **new blank group**.
Verify the actual installed extension rather than assuming this feature is
available. Never close or clean user tab groups automatically to conceal a
failed connection.

Foreground operations and idle cleanup share one owned CDP connection, bounded
startup deadlines and a reconnect cooldown. Dropping an MCP request cannot
cancel the recovery owner. A lost CDP transport returns an error; commands with
unknown outcomes are never automatically replayed. A Hand shutdown detaches
its own sessions only, and never stops or restarts Chromium.
`browser_status` remains passive: it reports the independent Chromium process
and the already-owned CDP connection without initiating attachment.

Browser policy remains in the existing profile's `koba-browser-policy.json`;
extension and launch manifests retain their locations and JSON formats. Policy
writes are atomic. Browser Operator and MCP use the same target inventory and
access policy. An idle close reserves its target atomically, protects active
operations and operator-selected tabs, and skips tabs whose activity observation
is unavailable. Completed downloads are published once to the shared workspace
using collision-safe names. Incomplete transfers are retained.

The following optional environment settings are validated and apply only to
Playwright runtime behavior:

- `BROWSER_CDP_CONNECT_TIMEOUT_MS` (default `20000`): attach deadline.
- `BROWSER_IDLE_RECONNECT_BACKOFF_SECONDS` (default `60`): pause between failed
  reconnection attempts (both foreground and background; historical variable name).
- `BROWSER_IDLE_CLEANUP_INTERVAL_SECONDS` (default `10`): background cleanup
  cadence during normal operation. A successful attach clears the retry delay.

None of these settings changes the Chromium cgroup limit, browser profile,
Supervisor lifecycle, tab closure policy or live host configuration.

Click actions use the configurable `BROWSER_CLICK_TIMEOUT_MS` (default 10000 ms)
instead of waiting for the full general browser timeout. If another element
blocks pointer events until this deadline, `browser_click` returns an actionable
caller-state warning; it never force-clicks through overlays. Unrelated browser
timeouts (including unresponsive Chromium) remain genuine errors.

`BROWSER_DEVELOPER_SYNC_TIMEOUT_MS` (default `7500`) bounds the optional
Chromium extension/userScripts synchronization during initial CDP attach.
A stalled Chrome extension API is reported in `browser_status.user_scripts_sync_error`
instead of holding the browser Hand's startup lock indefinitely. Browser
agent/developer authorization checks remain enforced independently.

`BROWSER_STARTUP_TIMEOUT_MS` (default `45000`, range 5000–180000) bounds
shared CDP startup including registration of existing tabs. A failed startup
clears the partial CDP session without restarting Chromium or modifying its
persistent profile. Unresponsive tabs and CDP timeouts remain observable errors;
no tabs are silently omitted from the reported browser status.

After a Hand-only rollout, verify attachment with `browser_pages`; a passive
`browser_status` probe alone does not establish a CDP session.

Browser Operator closed-tab history is bounded to 20 individually closed tabs.
Close and restore transitions serialize across operators. A failed close does
not create a history entry, and a failed restore retains the original entry
and closes only its failed replacement. The replacement restores the recorded
label and agent-access policy before navigation. A successful restore consumes
one entry; a browser profile reset clears the history. This recreates a tab at
its recorded URL, not a full Chromium back/forward history or unsaved form state.
The operator state advertises `can_reopen_closed_tab` and `correlated_restore`;
an optional restore `request_id` is echoed in success/error responses.

## Operator frame delivery

The operator uses a dedicated page CDP socket per selected tab, separate from
the shared browser control connection. It enables focus/visibility emulation
on that stream before starting the screencast: hidden Chromium renderers can
otherwise delay pointer acknowledgements and subsequent frames despite a
successful initial screenshot. Closing the stream connection releases its
emulation; this does not physically activate tabs, change the browser profile
or require a Chromium restart. Concurrent streams retain their own leases.
A bounded latest-frame channel keeps
frame delivery independent of serialized input/navigation commands. If a
static tab does not produce a screencast event promptly, capture one viewport
JPEG and then continue the normal stream. The fallback runs concurrently
with incoming screencast events; a live frame cancels a pending capture so
slow background renderers cannot delay a ready frame. Frame metadata follows
the selected target's effective viewport. A confirmed viewport change increments
the target revision; refreshing operator state replaces only that screencast,
and frames from the previous revision cannot overwrite the confirmed dimensions. Selection cancels only the previous
stream; it does not disconnect Chromium. The `correlated_selection` capability
advertises optional `select_page.request_id` correlation: the state/error
response echoes that ID, and the selected state precedes its live frames. Each
stream also has a distinct `stream_id`: state, frames and stream failures
identify the same generation. Re-entering A after A/B cannot consume A's
old stream messages. `correlated_refresh` echoes optional refresh request IDs.
An unavailable inventory or failed renderer emits `state_unavailable` or
`stream_unavailable`; subsequent read-only state refresh can restore the
operator/stream without replaying input or restarting Chromium.

A single delayed browser-wide probe retains the shared CDP socket. Probes
are coalesced for one second; only sustained missing replies or actual
transport loss justify global recovery. Page attach/detach reply deadlines
are local failures. At most 64 unresolved attach replies are tracked, with
no duplicate outstanding attach for the same target; a known late successful
attachment is detached once on its original connection. Target detachment
invalidates that page's cached session, not other pages. Shared attachment
initialization survives cancellation of a waiting caller. No transmitted
user mutation is retried.

The operator accepts an optional `navigate.page_id` alongside `request_id`.
When provided, it must match the operator's selected target; a stale selection
is rejected before navigation, rather than navigating another tab. Legacy
clients can omit `page_id`. Completion echoes both target and request ID.

`connection_info` is an optional operator-only read of Chromium's visible
security state. It accepts a selected page ID, request ID and actual HTTPS
URL. A separate bounded target socket checks the committed frame/loader
identity before and after `Security.enable`; it returns only a bounded
certificate summary and security-state enum, or null if unavailable/stale.
No raw chain, safety-tip URL, certificate override or TLS policy mutation is
exposed. The response is a snapshot, not an independent site-security audit.

Foreground input reuses an existing authorized target session. Idle activity
registration is bounded and independent of the global inventory lock; tabs
without a working observer remain protected from idle closure. New Tab
creation uses Chromium's native target creation rather than a second
provisional navigation from about:blank.

A close is not complete until the target is absent from Chromium's inventory.
Closing the selected tab stops its own stream before target destruction.
When closing the final physical page, create and confirm an inert internal
`about:blank#briareus-v1-idle` page first, so Linux Chromium does not exit.
This reserved page is excluded from the managed inventory, operator selection,
idle cleanup, tab limits and MCP page operations. An empty inventory is a
connected state, not a reconnect error; connecting an operator does not
implicitly open a tab. On explicit creation/restoration of a real page,
retire the internal page only after its replacement exists. The marker is
recognized after a Hand redeploy. Actual CDP failures and explicit process
stop retain their existing semantics.
The native New Tab aliases reported by Chromium are normalized on restore;
a locked restored tab is registered only after its access policy is persisted.

## Native validation and rollout

From the repository root:

```sh
cargo fmt --check --manifest-path services/hands/web/playwright/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/web/playwright/Cargo.toml -- -D warnings
cargo test --locked --manifest-path services/hands/web/playwright/Cargo.toml
docker build -f services/hands/web/playwright/Dockerfile -t briareus-v1-playwright:local .
```

The native contracts cover the actual HTTP MCP service, CDP and Supervisor
transports, operator authorization and stream, external upstream session,
workspace containment and browser behavior. The opt-in real Chromium test
requires an isolated browser/profile/workspace/transfer directory; see
[validation](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/web/playwright/tests/README.md). Never run it against the deployed browser.

Replace only the existing Playwright resource. Keep Chromium and the existing
workspace, browser-profile and browser-transfers mounts unchanged. Confirm
`browser_pages` after rollout and check the private operator/CDP routes.

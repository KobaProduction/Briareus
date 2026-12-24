# Playwright

One browser provider with internal and external modes at `/mcp`. Internal browser tools
and the Browser Operator attach to the independent Chromium dependency. External mode
adapts an explicitly configured, user-managed official Playwright MCP to the same public tools.
The provider owns Browser Operator `/operator/ws` and private `/cdp/page/{target_id}` routes.
The native CDP transport does not require Google's Chrome DevTools MCP package. Internal `browser_screenshot` and `browser_snapshot` capture the selected authorized target through a short-lived, dedicated page CDP socket rather than the shared browser-wide control connection. Full-page screenshots retain explicit CSS document dimensions and the existing 100-million-pixel and 32-MiB publication bounds. Both browser operations retain their existing per-page serialization, policy and active-tab protection; failures never silently fall back, restart Chromium or replay an uncertain capture. All Playwright MCP failures preserve severity and attach fixed `mcp.failure.stage` and `mcp.failure.category` labels to the existing single OTLP error event and span; no page content, URL, selector or raw exception text is exported. Each admitted MCP invocation also produces correlated INFO logs and stage spans in SigNoz (`body=Playwright MCP flow`, attributes `mcp.flow.id`, `mcp.flow.route`, `mcp.flow.session_id`, `mcp.tool`, `mcp.flow.stage`, `mcp.flow.outcome`, `mcp.flow.detail`). Traced stages include routing, Valkey history, global creation admission, upstream MCP initialization, catalog lookup, tab inventory and actual upstream tool method/result. Only allowlisted route/stage data and bounded protocol identifiers are exported, never request bodies, authentication credentials, URLs, selectors or page content.

Browser downloads share `SERVER_MOUNT_PATH/browser/downloads` with Server. Browser profile
volumes remain unchanged. The unnamed external-browser runtime policy now belongs to
`playwright_hand.configuration` in the same PostgreSQL used for managed sessions;
its URL is distinct from the existing endpoint configured for named sessions.
Neither connection fetches runtime authorization from Control Panel. The retired
HTTP `PolicyClient` that queried `/internal/runtime-settings/browser` is
removed; external MCP integration contracts now load and mutate only disposable
Playwright owner-store policies, including negative and recovery scenarios. Transfer the existing Panel policy using
`migrations/0002_external_owner_policy.sql` before the cutover. The migration
preserves sessions, rights, prompt, and the original encrypted launcher token;
it does not copy secret token material into the owner policy. Missing or invalid
owner policy causes a conservative error rather than a permissive Panel fallback.
The Panel remains an administrative client of the Hand's revisioned private API.

Page navigation and lifecycle observations are delivered on bounded per-CDP-session
queues. A busy unrelated tab cannot overflow another tab's `browser_wait`
queue; a real lag of the selected session still returns `event_loss` as a
transport error, without inventing success or retrying navigation.

The internal idle reaper never initiates a CDP connection or recovery. Real
background failures use the Hand's shared OTLP logger, with fixed component
and failure-category labels; recurring identical failures are reported at
most once per five minutes until the cleanup succeeds. Caller-selected page
navigation and load deadlines remain visible rejections, while CDP transport
failures retain infrastructure-error severity. Managed-session lease cleanup
uses a distinct owner-store category without logging credentials or sessions.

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

A named External session uses a stable Briareus `session_id` (`bs_...`) and its own
upstream MCP client, page handles, snapshot references, and operation lock.
The default for every browser tool **without** `session_id` is the independent
Internal Chromium. The agent's English guidance is editable in Control Panel
and available via MCP `prompts/get(browser_workflow)` and relevant tool descriptions:
only use External when the user explicitly asks for or mentions an external
browser session. This is guidance, not an extra operator authorization gate.

1. `browser_sessions()` lists named sessions and connection state; it cannot enumerate
   arbitrary physical groups owned by other Chrome Extension clients.
2. The **agent**, not the user, calls `browser_session_create({})` when a
   new External session is required. New sessions have generated labels and
   all six technical rights enabled. Creation is admitted only if the global
   `agent_session_creation_enabled` switch is on, a server-issued five-minute
   `creation_window_until` has not expired, or an MCP client has obtained
   explicit consent from the user. If consent is unsupported or declined,
   creation is denied; never interpret ordinary instructions as approval.
3. `browser_connect({"session_id":"bs_..."})` reuses an existing upstream
   connection or reconnects the named session. **No additional Briareus
   creation approval is needed for an existing named session.**
   Upstream Chrome Extension approval is independent.
4. Poll `browser_status({"session_id":"bs_..."})` and list tabs using
   `browser_pages({"session_id":"bs_..."})`. Pass the same session ID
   to every later operation. `browser_open` with a page ID navigates that tab;
   without a page ID it deliberately creates a tab in the selected session.
5. `browser_disconnect({"session_id":"bs_..."})` affects this connection only.
   Multiple agents can deliberately select the same session and accept tab
   contention; separate sessions do not share their MCP clients or refs.

### Owner-managed configuration and permissions

The Playwright Hand owns its `playwright_hand.configuration` record in the
existing node PostgreSQL. It contains English agent guidance, endpoint, session labels, per-session rights,
optional tab overrides, and connection mode. The agent guidance is saved via
`PUT /internal/playwright/administration/prompt` with only `prompt_english`;
no revision is required from the caller. The Hand retries competing policy
updates against the latest owner snapshot and preserves rights and sessions.
Other configuration and session policy updates remain revision-checked.
The schema is initialized lazily when the first managed operation needs it.
Control Panel API is an authenticated management client of the Hand's private
`/internal/playwright/administration` endpoints; it does not own this data.
The Hand works with both Control Panel applications offline. Failed policy
reads or corrupt payloads block managed operations, but not Internal Chromium.

The stored `external_runtime_policy` object is retained, validated and preserved
across legacy administration writes for data compatibility. This does **not**
reinstate the retired unnamed External connector or grant rights to named
sessions. Missing or unknown policy fields never authorize an External caller.

New sessions use **Read, Navigate, Interact, Developer, Files and Unsafe Code,
all enabled**. A previously saved restrictive global `session_defaults`
record is retained for data compatibility but does not silently restrict new
sessions. Already stored rights of existing sessions are **not broadened** by
creating or editing another session. Individual session/tab rights can be
disabled, and tab rights are bounded by their parent session grants.
Unsafe code still requires Read, Interact, Developer and Unsafe Code on the
target; ordinary JS evaluation requires Read, Interact and Developer.

Control Panel lists existing sessions in a stable table. There is **no** manual
Create or Refresh button. Its English agent prompt appears first, followed
by the global agent-creation toggle and a single operator-issued five-minute
creation window when the toggle is off. Session View/Edit opens label, six
rights and tab overrides only; there are no per-session connection grant
switches. GET/PUT/DELETE for a specific session check the PostgreSQL revision
and return conflicts rather than replacing concurrent edits. Deleting a
session disconnects its MCP client but never closes physical Chrome tabs.
Per-tab overrides follow the opaque `ext_...` handle in the named session.
Hand-owned navigation preserves a handle only when identity is verified.
When an externally modified tab loses verified identity, the session's
agent operations fail closed until the administrator rebinds/removes its
stale override; neither session-level rights nor newly created tabs can bypass
that restriction. The official extension exposes positional indices and
URLs/titles, not immutable physical tab IDs.

The Hand uses existing Valkey (`VALKEY_*` settings) for Chrome attempt history,
bounded one-time MCP consent challenges and domain event notifications. Global
agent-creation permission and per-session rights are durable in the Hand-owned
PostgreSQL schema. A five-minute grant stores a server-generated absolute UTC
Unix deadline; every PostgreSQL CAS create attempt checks it against server
time, independently of Control Panel uptime. Valkey is RAM-backed on V1;
missing invalidation events are corrected from an authoritative snapshot after
WebSocket subscription/reconnection. It never becomes authorization authority
or a persistent MCP transport.
The Hand uses the shared `POSTGRES_HOST`, `POSTGRES_PORT`,
`POSTGRES_DATABASE`, `POSTGRES_USERNAME`, and `POSTGRES_PASSWORD`.
Existing Coolify Shared Variables supply passwords. No new database,
service, feature flag or Playwright-only secret is introduced.
`PLAYWRIGHT_DATABASE_BACKEND=sqlite` and `PLAYWRIGHT_SQLITE_PATH`
are limited to isolated test fixtures. The historical typed
`external_runtime_policy` data can remain in existing records for lossless
migration, but no unnamed External client or Legacy Control Panel operation
can be reached in the current runtime.

### Session events and MCP user consent

The Hand publishes allowlisted create/update/delete/connection/admission changes
as bounded JSON on `{VALKEY_NAMESPACE}:playwright:{DEPLOYMENT_ENVIRONMENT}:sessions:events`.
Control Panel API is a subscriber, **not** a required runtime dependency.
It validates the events and dispatches topic `browser.sessions` through its
existing realtime WebSocket, authenticated/proxied by Gateway at
`/api/realtime`. The UI subscribes with `eventBus` and refreshes the
Hand-owned configuration on each invalidation and after reconnect; it keeps
its table mounted, retains unsaved drafts, uses a loading skeleton only on
first entry, and neither polls nor offers a Refresh button.

When automatic creation is disabled and the five-minute window is closed,
`browser_session_create` requests MCP user confirmation where the client
supports it: `elicitation/create` for older negotiated protocol versions, or
`input_required` for protocol 2026-07-28 and later. The modern retry uses a
unique server-side Valkey challenge with five-minute expiry and atomic
`GETDEL`, bound to the exact original MCP arguments. Decline, cancel,
missing/altered input, expiry, replay and missing client support **deny**
creation. The client decides how to present approval; generating an MCP
request does not prove that the ChatGPT UI displayed a confirmation button.
The Panel's five-minute access window is the fallback.

### Chrome Extension approval is independent of Briareus session policy

The global agent-session creation policy applies only to **new sessions**,
not reconnecting existing ones. Older stored `auto_connect` and
`connection_armed` fields are retained for lossless schema compatibility and
ignored for connection authorization. It does **not** bypass permissions
enforced by Chrome or its official extension.
Automatic browser-side approval requires configuring the separately
launched upstream `playwright-mcp --extension` process with its supported
`PLAYWRIGHT_MCP_EXTENSION_TOKEN` and compatible extension version.
Briareus does not automatically pass a Control Panel token to that independent
process or take control of unrelated existing tabs. Where supported, upstream
`--resume-session --session-name` can reclaim a compatible, free gray group
with appropriate token/version/profile conditions. Otherwise a new group or
browser confirmation may still be necessary. Never delete or close user tabs
to hide old groups. A fresh named MCP connection after Hand restart cannot
be called a seamless continuation of the old transport.

Local unit tests cannot prove the installed extension version's behavior.
Validate two agents/two groups, global creation policy, five-minute expiry,
MCP user elicitation (when the client supports it), restart/resume, and browser-side approval separately against a real Chrome
Extension before claiming that end-to-end acceptance is complete.

### Browser lease versus agent work

**Accepted contract; partial implementation, not yet production-accepted.**
An agent's request, conversation or MCP caller connection is not a browser session.
The Hand must separate four identities and lifetimes:

1. **Agent work/caller:** short-lived authenticated MCP invocations or tasks.
   Several authorized agents may explicitly select the same `bs_...` browser
   session; an agent may use more than one session. A supplied session ID alone
   never grants access. Ending a request, losing a caller connection, or an
   agent pausing to think must not disconnect Chrome.
2. **Hand-owned managed browser session (`bs_...`):** durable identity and
   permission record in PostgreSQL, plus a separate *runtime lease* for the
   period of browser use. The Hand arbitrates shared actions and owns the idle
   deadline and lifecycle. The persisted record may outlive a closed lease.
3. **Upstream MCP transport:** one live client connection per active managed
   browser lease, retained and reused across agent calls. Multiple such clients
   may connect to the **same** long-running local `npx @playwright/mcp` HTTP
   server. Starting one local NPX process per group is not a requirement, and
   closing a lease must never stop that operator-owned server or Chrome.
4. **Chrome Extension tab group:** browser-visible set of tabs owned by the
   particular upstream client. A group is not an agent session and not the
   local server process. Only this owned group may be released.

**Normal lifecycle:** establish the runtime lease on first authorized use;
keep its upstream MCP connection alive while agents are active or temporarily
idle; refresh a per-lease activity deadline on admitted browser operations,
not on caller heartbeats, ordinary chat messages, passive status or panel
refreshes. Protect pending operations and concurrent agents sharing the
lease. The default comes from the existing Internal Chromium tab policy;
the operator can independently change the external session idle timeout within
the same validated input range (30–86400 seconds) in Control Panel. When no operation is in flight
and the deadline expires, atomically mark the lease draining and prevent
new actions from racing cleanup. Release debugger/tab ownership and **ungroup
only that lease's tabs**, preserving the actual tabs, windows, cookies and
navigation state. Verify the group release with the browser-side owner;
only then close that lease's upstream MCP transport, mark the runtime lease
closed and publish the existing session-change event. Reuse is permitted
before expiry, and an authorized subsequent use may create a fresh lease
without resurrecting the retired group.

**Critical upstream gap:** in the current installed upstream/extension flow,
disconnecting an MCP client may leave a *gray Chrome group* and does not
acknowledge the requested tab ungrouping. The public Playwright MCP tool
catalog has no scoped `ungroup_owned_tabs` operation. `--close-tabs-on-disconnect`
is not an acceptable substitute because it closes user tabs. A browser-side
capability (or separately reviewed device-local extension integration) must
provide narrowly scoped release and positive acknowledgement before automatic
idle cleanup can claim success. If unavailable, report `cleanup_pending`,
retain durable ownership evidence and do **not** create another group
implicitly. Never ungroup unrelated user groups or treat a guessed title
or URL as group identity. Token-based automatic extension approval is a
separate requirement from agent-creation consent.

**Abnormal failures:** if the Hand, NPX process, Chrome relay or transport
crashes, a preserved TCP/MCP session cannot be assumed. Detect the failure,
invalidate stale references and reconcile group ownership before any new
attempt; report unreconciled groups explicitly. `resume-session` may be an
optional recovery mechanism after an unexpected loss but is **not part of
normal idle management** and is not required merely because an agent stopped
speaking. Manual recovery must never silently seize a group owned by another
client. PostgreSQL owns rights, not Chrome's live connection; Valkey attempt
history cannot prove release or ownership.

**Implemented in Hand / API / Panel:** `Sessions::connection` retains one
upstream client per `bs_...`, while `Sessions::call` serializes operations
across agents. The external lease policy is stored in the separate
`playwright_hand.lease_configuration` PostgreSQL table (SQLite equivalent
in tests); this does not add fields to the strict legacy configuration JSON,
so rollback remains possible. It is revision-checked, editable through the
same numeric/switch controls as Internal tab idle policy, and is read on each
existing cleanup tick without requiring a service restart. Authorized browser
operations renew a lease; agent chat, status, and administrator tab reads do
not. A draining lease holds its per-session action lock; active operations
cannot be interrupted. Session events expose `group_release_pending`
through the existing authorized API and WebSocket invalidation.

**Remaining external capability:** the owner may advertise a private
`browser_release_group` MCP tool returning
`{"released":true,"preserved_tabs":true}` for **only the invoking MCP client's
group**. The Hand requires this positive acknowledgement before closing that
client. Official `@playwright/mcp@0.0.86` and Playwright Extension 0.7.0 do
not currently advertise such a tool. On that provider the Hand reports
`group_release_pending` and retains the transport rather than leaving a
new gray orphan. A concrete provider-side extension implementation and live
Chrome acceptance are still necessary for automatic group dissolution.
`browser_disconnect` and session deletion retain their separately documented
existing semantics; they are not proofs of safe group ungrouping.
Do not describe full lifecycle cleanup as deployed until real-extension tests
verify exact-group release without tab closure, failures, unexpected upstream
loss, and independent recovery.


## Backend routing

The 29 public MCP tools use Internal by default and explicitly selected named
External sessions via `session_id`. `mode=external` without a session ID,
including knowledge of an `ext_...` page ID by itself, is rejected with
an actionable `browser_sessions` instruction. There is no process-global
External selector, unnamed connection, Legacy Control Panel Connect/Reset,
or implicit fallback from External failures to Internal.

Page selection, verification and an upstream action are serialized for each
named session. An External handle belongs to its session; ambiguous title/URL
pairs cannot be targeted. Unchanged unique tabs preserve handles across
unrelated inventory changes; verified Hand-owned navigation preserves the
selected handle. Element references are snapshot-scoped and invalidated on
inventory changes. Never replay a mutation with an unknown outcome.

Named External sessions advertise the common operations and provider-specific
capabilities supported by their currently connected upstream. The
`browser_capability` operation uses only advertised upstream operations;
its output is the provider's actual result. Opaque element refs or explicit
`selector:` prefixes target elements. The provider's unsafe code operation
is not silently substituted for ordinary DOM actions. Unsupported native CDP
operations (process controls, workspace upload/download, native viewport,
load-state wait) must return explicit errors, not browser-side fallbacks.
Inline PNG screenshot bytes are required for publishing in the shared Server
workspace; a remote screenshot path remains an upstream remote path.

The extension grants selected Chrome tabs/groups to a specific upstream MCP
client, not a global list. It exposes no reliable `list_groups`,
`reattach_group`, `ungroup_orphan` or stable physical tab ID through
its public tab inventory. Independent clients cannot automatically commandeer
one another's active groups. The source-owned Valkey attempt marker is for
history, not for granting or reconstructing such ownership.

### External connection continuity

Repeated named `browser_connect(session_id)` calls reuse the same in-process
connection while it is active/initializing. A transient tool error never
blindly replays an unknown mutation or reinitializes the upstream without a
deliberate call. Reconnecting an existing session is admitted independently
of the global permission for creating **new** sessions; a lost upstream MCP
transport cannot be reconstructed merely from Valkey history.
The official Chrome Extension may keep disconnected groups gray; connection
history is observable but cannot restore its transport. Browser-side resume
requires the separate upstream token/session-name configuration described
above. If a browser debugger detaches or an extension relay fails, diagnose
the upstream rather than silently replacing the user's selected tab.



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

## Background cleanup and failure classification

The periodic idle reaper only cleans an already attached CDP transport; it never attaches or reconnects the browser. Foreground browser operations own CDP attachment and recovery. Page navigation failures and page-load deadlines remain visible to callers but are classified as operation rejections. CDP deadlines, disconnects, event loss and worker failures remain infrastructure errors.

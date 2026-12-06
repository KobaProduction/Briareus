# Playwright

One browser provider with internal and external modes at `/mcp`. Internal browser tools
and the Browser Operator attach to the independent Chromium dependency. External mode
proxies the explicitly configured official Playwright MCP under the `external` namespace.
The provider owns Browser Operator `/operator/ws` and private `/cdp/page/{target_id}` routes.
The native CDP transport does not require Google's Chrome DevTools MCP package.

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
image. The original 28 internal MCP tools keep their schemas. External tools,
resources, resource templates and prompts retain the `external` namespace and
are visible only after an explicit upstream connection.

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

# Briareus · Chrome Groups

A companion Chrome extension for the official Microsoft Playwright Extension
(0.6.0). It makes tab groups visible and provides controlled *ungroup-only*
cleanup of disconnected clients. It does **not** replace Microsoft's extension,
change Playwright MCP, attach to the Chrome debugger, read websites, or close
tabs.

This is a **local operator UI**, not a new MCP Hand or remotely accessible
group-control API. The browser's group list is visible to the person using
Chrome. The existing remote Briareus Playwright Hand still sees only tabs
approved through its upstream Playwright Extension connection. There is no
claim of cross-agent group inventory or automatic session reconnection until
a separately authenticated browser-to-Hand bridge exists.

## Interface

The popup lists the default `Playwright · <client>` groups. **All groups**
shows custom names, including Playwright's `--session-name` labels.
Every entry displays the group title, Chrome window identifier, tab count
and color. Gray is a **visual indicator**, not cryptographic proof that a
Playwright client has disconnected.

Choose **Take under management** to enroll exactly one selected group.
New groups and groups with a matching title are **never** enrolled
automatically. Enrollment saves its group ID, window, title and its tab IDs
locally in Chrome. Automatic cleanup is enabled for a newly enrolled group
but only starts when the extension observes an *active-colored → gray*
transition. An already-gray group can be cleaned only with the explicit
**Ungroup** confirmation. A group that returns to any active color
automatically cancels pending cleanup.

The default delay is **90 seconds**. After that, a still-gray, previously
enrolled and identity-matched group is ungrouped with
`chrome.tabs.ungroup()`. This removes the Chrome grouping while leaving
the tabs themselves, their history, cookies and login state intact.
No `chrome.tabs.remove()`, extension reload, new group creation, proxy
reconnect, or browser process restart is performed.

A failed automatic cleanup is recorded as **Needs attention** in the popup;
it does not silently replay a possibly committed group operation. The operator
can inspect the group and explicitly retry or disable tracking.

Auto cleanup can be disabled or enrollment revoked per group. Pending
cleanup uses Chrome's one-shot alarms, so it survives extension service
worker suspension. Browser restart grants another full grace period.

**Limitations:** Chrome does not expose an atomic "ungroup only if still
gray and owned" operation. A user manually recoloring a managed active
group gray can be indistinguishable from disconnection; keep Playwright
group colors under the official extension's control. If a group's identity,
window, original tabs or permissions change unexpectedly, the companion
fails closed rather than touching a possibly unrelated group. It cannot
force Chrome to reattach a debugger or guarantee continuity of a
`playwright-mcp` session across service restarts.

## Build and installation

Prerequisites: Bun 1.4.x for the build and Chrome 120+ (Windows, Linux or macOS)
for installation.

From the Briareus repository root:

```sh
cd clients/chrome-groups
bun install --frozen-lockfile
bun run check
bun run pack
```

The self-contained result is `dist/` or
`briareus-chrome-groups-0.1.0.zip`. Unzip it to a permanent local
directory; Chrome cannot load the ZIP directly. Open `chrome://extensions`,
enable **Developer mode**, select **Load unpacked**, and choose the
unpacked `dist/` folder. Pin Briareus Chrome Groups to the toolbar.
Leave the official Playwright Extension installed and enabled. This
companion has a **different extension ID** and does not interfere with
Microsoft's signed extension.

To upgrade, replace the files in the same unpacked directory and click
**Reload** on the Briareus Chrome Groups extension. Do not copy anything
into Chrome's signed extension installation or replace the official
Playwright MCP executable.

The extension requests only the `tabGroups`, `storage` and `alarms`
permissions. It has no debugger access, host permissions, background
network transport, native messaging, injected content scripts or
remote account credentials.

## Tests

```sh
cd clients/chrome-groups
bun install --frozen-lockfile
bun run check
```

The Bun tests use an isolated fake Chrome API, covering group enrollment,
orphan detection, duplicate events, canceled cleanup, service worker
restart, recycled IDs, storage tampering, permission failure and
tab preservation. `bun run check` also type-checks strict TypeScript
and builds both entrypoints. These tests are not a substitute for
**operator installation and live Chrome acceptance**. Do not enable
cleanup of production Chrome groups before reviewing the companion's
permissions and locally confirming behavior.

The browser-side package is intentionally outside `services/` so its
updates **do not trigger a Playwright Hand container rollout**.

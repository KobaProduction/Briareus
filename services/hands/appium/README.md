# Appium — Rust Hand for virtualized Android/iOS device testing (#558)

An independent, private V1 MCP Hand at `/virtualization/appium/mcp`. The Hand is
**Rust** and talks directly to operator-configured **W3C WebDriver/Appium
servers** over HTTP(S). It does not run `appium-mcp`, a Node.js MCP
intermediary, a JavaScript driver, a simulator, Android SDK, Xcode or a
device farm inside the Briareus container. The standard Appium Server and
UiAutomator2/XCUITest drivers remain on their respective device hosts.

This is a **device automation MCP Hand**, not a hypervisor, VM manager, or build orchestration engine. For an Android
AVD use a Windows/Android SDK host; for an iOS Simulator use a macOS/Xcode host.
Each needs an independently installed and running Appium server with a
compatible driver. The Briareus Gateway owns external OAuth and node access;
the Hand is reachable only through the private V1 network, not host ports.

## Trust and access

The operator, not the agent, selects each approved device and server.
For the first migration from the earlier immutable-file release, preserve
`/etc/briareus/appium/profiles.json` on the deployment host as a protected
operator-owned read-only file. Its contents are **imported into the Appium-owned
PostgreSQL schema once**. Later administrative changes persist in PostgreSQL
and are not overwritten on restart. The fixed path is retained for migration:
Coolify 4.7.10 rejects interpolation in volume-source paths. The original
file contains a UTF-8 JSON array, for example:

```json
[
  {
    "id": "android-test",
    "platform": "android",
    "server_url": "http://192.0.2.10:4723",
    "device_id": "emulator-5554",
    "device_name": "Android fixture",
    "app_id": "org.example.fixture",
    "activity": ".MainActivity"
  },
  {
    "id": "ios-test",
    "platform": "ios",
    "server_url": "https://ios.example.invalid:4723",
    "device_id": "operator-selected-udid",
    "device_name": "iOS fixture",
    "app_id": "org.example.fixture"
  }
]
```

These are **examples**, not configured hosts or working devices. Restrict
outbound device access with node firewall/routing rules and protect the file.
The Hand allows only explicit operator-configured `http://` or `https://`
origins, paths `/` or `/wd/hub`, no URL credentials, queries or redirects.
The agent cannot supply or override Appium URLs, capability maps, native
session IDs, app files, shell commands, drivers, executable paths, or install
actions. The fixed capabilities select UiAutomator2 or XCUITest, exact UDID,
the preinstalled app package/activity or bundle ID, `noReset=true` and
`fullReset=false`, with a fixed 30-minute Appium command-idle deadline.
On Android, slow AVDs also receive a fixed 120-second
`appium:uiautomator2ServerLaunchTimeout` (the upstream default is 30 seconds).
Only W3C new-session creation receives a 210-second HTTP deadline to cover
instrumentation startup and initialization; ordinary operations retain their
90-second deadline. These timeouts are Hand-owned constants, not arbitrary
agent-supplied capabilities. An ambiguous timeout still fences the device
until remote cleanup is independently verified. Agent
commands do not change app data without an explicit operation. Non-unique server/device pairs are rejected at startup.

The public tool catalog has eight small operations, not a second copy of
the upstream MCP catalog: `list_mobile_profiles`,
`create_mobile_session`, `close_mobile_session`, `get_mobile_ui`,
`get_mobile_screenshot`, `find_mobile_element`,
`tap_mobile_element`, and `mobile_back`. Every operation requires an
explicit `profile_id`; all but list/create also require a random Hand-issued
`lease_id`. The transport is stateless: switching downstream MCP clients
**does not implicitly delete a lease or switch the selected device**.
The lease is a capability protected by Gateway's node-level OAuth scope,
**not an authenticated per-human binding**. Do not share leases between
operators; stricter principal-scoped grants require a separate agreed API.
A caller can see approved profile names/platforms, but never remote server
URLs or native Appium session identifiers.

## Dynamic device and provider administration (no Hand restart)

The Control Panel **Virtualization & Emulation → Appium** page edits a
revisioned registry owned by the running Rust Hand. The Panel API forwards
a browser-session-authorized GET/PUT to the fixed private
`/internal/appium/profiles` endpoint using the node's existing
`BRIAREUS_SERVICE_TOKEN` shared private service credential. The Panel
validates the browser session before forwarding a management request; the
Hand independently checks the service Bearer token before changing its own
registry. No arbitrary public MCP tool can edit the catalog, and the Hand
never calls Control Panel to read its runtime profiles.

Each entry selects a trusted remote Appium Server, approved device UDID,
platform and installed test application. Up to **256** profiles can reside in
its bounded PostgreSQL registry. Adding a device immediately makes its
`profile_id` visible to the existing `list_mobile_profiles` MCP tool; the
agent may then explicitly create a session. No new ChatGPT connector or
Hand restart is required. There is no unsolicited remote-device discovery
or automatic session takeover. Server readiness is verified on actual
WebDriver interaction, not inferred from registration. The node firewall
remains the operator's enforcement boundary for reachable WebDriver hosts.

Adding and editing profiles in Control Panel use the same accessible, busy-aware
modal editor as provider accounts. For a new profile, or any change to the server URL, profile ID, platform,
device UDID, installed application or Android Activity, the operator explicitly
runs a real W3C verification: the Hand creates a
UiAutomator2/XCUITest session for the selected UDID/application, reads its UI,
and confirms deletion. A mere green `/status` response is **not** enough.
A successful verification issues a short-lived, exact-profile/revision proof;
the protected PUT rejects a missing, expired or changed proof with HTTP 422.
This prevents a stale frontend or direct private caller from registering an
unverified device. Deletions, unchanged profiles and **display-name-only changes** do not require
new proofs. A display-name edit preserves the exact remote target and active
lease, and can be saved with revision compare-and-swap even while the device
is in use. Any actual target change still needs verification and cannot
retarget a live or uncertain lease.

The Hand serializes the reservation claim with local device admission, then
releases unrelated devices while the remote handshake completes. It persists
in-flight verification fences in `appium_hand.probe_reservations` (same existing
PostgreSQL database, no new variable or container). An uncertain create/delete
outcome retains this fence across restarts. Clearing such a fence requires
independent confirmation of upstream cleanup; neither a retry nor a GET
`/status` can clear it. Existing MCP reservations remain separately protected
in the existing durable volume. Updating or deleting a profile with an active,
in-flight or crash-fenced reservation returns HTTP 409, without freeing the
lease or retargeting the session. New revisions use compare-and-swap; stale
edits must reconcile with the authoritative registry, never overwrite blindly.
Missing/unavailable PostgreSQL denies updates and fails cold-start, with no
implicit SQLite or stale-file fallback.

The Hand owns schema `appium_hand` in the existing node PostgreSQL database,
not a separate PostgreSQL server or a Control Panel table. Configure the
existing node `POSTGRES_HOST`, `POSTGRES_PORT`, `POSTGRES_DATABASE`,
`POSTGRES_USERNAME`, `POSTGRES_PASSWORD` and the existing shared
`BRIAREUS_SERVICE_TOKEN` on the Appium Coolify resource through protected
references. Control Panel API already uses that same credential for private
inter-service calls. The Hand uses it **only to authenticate inbound management
requests**; it does not depend on Control Panel availability or query its data.
`APPIUM_DATABASE_BACKEND` defaults
to `postgresql`; explicit file-backed SQLite is accepted **only when
`DEPLOYMENT_ENVIRONMENT=test`**, for disposable integration tests.

**First deployment procedure:** verify the existing read-only profiles file
and its reserved state volume, stage protected PostgreSQL and service-token
references on Appium, validate the target database permissions, then publish
the owner change. The Hand imports the file transactionally into an initially
empty schema, keeps its historical reservations and announces discovery only
after database migration succeeds. Do not remove the file or old volume prior
to the verified import. After verified import, `APPIUM_PROFILES_PATH` may be
omitted in a later deployment; a database restart will use only the persisted
profiles. Subsequent deployments preserve the database and do not reimport
a changed legacy file. Control Panel API and UI can be absent
while agents continue to use already configured devices.
The operator can request an explicit, short-timeout `GET /internal/appium/profiles/check?profile_id=...`
through the panel to verify the **stored, approved** provider server responds
`ready=true`; this does not create a session or search the network.

## Durable lifecycle

The container requires `APPIUM_STATE_PATH` on a writable persistent volume
(default Compose `/var/lib/appium-hand/reservations.json`). The state file
contains only a versioned set of **reserved profile IDs**, not credentials,
URLs, native WebDriver session IDs or lease tokens. Reserving a profile is
durably written and fsynced **before** sending W3C New Session. A successful
W3C Delete Session followed by completed transport cleanup removes the
reservation. Unknown outcomes, request cancellation, partial responses and
failed deletion **do not** free the device for another agent.

The state directory also has a lifetime file lock. Two overlapping Appium
Hand containers cannot concurrently manipulate the same state file.
A process crash or redeployment leaves previously reserved devices
**fenced** when the Hand restarts. It never silently claims a possibly live
remote Appium session, replays a command or deletes arbitrary host sessions.

**Operator reconciliation** is required for a fenced orphan: inspect the
appropriate remote Appium service, confirm the prior session ended (delete
it explicitly using the device-host administration tools if appropriate),
stop the Briareus Hand, remove **only the verified profile ID** from
`reservations.json` while preserving the version and other profile IDs,
then restart the Hand. Do not delete the entire state file or volume to hide
an uncertain outcome. A corrupt file, unknown profile reservation or second
concurrent Hand fails startup; it does not reset device ownership.

The Appium driver has its own new-command idle deadline; a remote device
session may expire while the Hand's local lease remains. This is not a
successful explicit close and does not permit automatic reuse.

## Deployment

The image is built entirely in Rust using the owner-specific `Cargo.lock`.
It runs as UID 10001, read-only root filesystem, a private persistent
Appium state volume, non-root/no-capabilities, and a private MCP network
without a published port. It has **no runtime dependency on Control Panel
UI/API**: Appium's Compose does not inherit the generic template's
`CONTROL_PANEL_URL` or `PANEL_API_URL`. Its own configuration
covers only operator-approved device profiles, durable device reservations,
private HTTP admission and optional Valkey discovery. Gateway remains the
public OAuth and MCP audit boundary; removal of the panel is not removal of
the Gateway or external identity provider. The operator must preserve the initial profile file for first migration
and ensure the node can reach the approved *private* host endpoints.
Coolify's
Appium owner Watch Path is `services/hands/appium/**`; it must not trigger
Playwright, Chromium, Gateway or other Hands.

The source-defined private service identity is `appium`, group `virtualization`,
public path `/virtualization/appium/mcp`. It relies on the existing Gateway OIDC
and service discovery. **A source entry is not a deployed service**;
the accepted release requires actual Coolify configuration, successful
device-host provisioning, connectivity and authenticated MCP acceptance.

### Android Windows host

Install the Android SDK, Java and the UiAutomator2 Appium driver on the
authorized host; select an AVD and boot it. Confirm `adb devices -l`
identifies the expected emulator ID. Install/start Appium Server bound to
a network interface available **only** to the Briareus node (or via an
authenticated private tunnel). Verify `GET /status` and explicitly
confirm its address/port matches the approved profile. Preinstall a test
application with the specified package and activity.

### iOS macOS host

Install Xcode, XCUITest Appium driver and the desired iOS Simulator on the
authorized macOS host. Boot the correct Simulator, confirm its UDID, run
the local Appium Server over private networking and preinstall a signed
test app with the approved bundle identifier. Do not attempt to run Xcode
or a Simulator inside the Linux Hand.

### Acceptance and tests

From the repository root:

```sh
cargo fmt --check --manifest-path services/hands/appium/Cargo.toml
cargo test --locked --offline --all-targets --manifest-path services/hands/appium/Cargo.toml
cargo clippy --locked --offline --all-targets --manifest-path services/hands/appium/Cargo.toml -- -D warnings
```

The test fixture uses isolated real HTTP endpoints implementing the
W3C WebDriver shape. It proves Rust-to-HTTP routing and session admission,
Android/iOS capability separation, XML source, an inline MCP PNG block,
element find/click/back, explicit delete, stale-lease denial, uncertain
action fencing, durable crash state, and lock exclusion. It does **not**
prove Appium itself or a physical/simulated Android/iOS device.

The Appium CI also runs the **actual native Appium executable** behind the
**actual native Gateway** with a disposable signed OIDC issuer and isolated W3C
WebDriver fixture. Both Control Panel endpoints are deliberately unreachable;
Appium starts with an empty environment apart from its own owned inputs. The
contract checks OAuth allow/deny, tool discovery, session create/UI/PNG/find/tap/
back/delete, and the Gateway-owned persisted invocation audit. It does not
replace a production Valkey/discovery, real Android/iOS device or Coolify
acceptance. This opt-in test requires `BRIAREUS_APPIUM_BIN` and is executed
explicitly by the Appium workflow after building its binary.

To accept a live host, call `list_mobile_profiles`, create a session,
inspect XML, find and tap a fixture control, capture an actual PNG, close
the session and confirm deletion on that Appium host. Repeat independently for Windows AVD and macOS Simulator **through the same
authenticated Briareus MCP URL** when the respective hosts are available.
The operator deferred macOS/iOS acceptance pending an authorized macOS
terminal; **Android must be independently accepted and may be released without
a macOS host**. This does not claim that a real iOS Simulator was tested. Denied/unknown profiles and offline hosts must produce
safe failures. Verify Coolify health and Gateway OAuth separately.

This file replaces the earlier Node-stdio `appium-mcp` pilot; those
upstream Node package files and test fixtures were removed, without
changing the host's Appium server installation.

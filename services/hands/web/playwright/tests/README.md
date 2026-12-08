# Native Playwright validation

From the repository root:

```sh
cargo test --locked --manifest-path services/hands/web/playwright/Cargo.toml
```

The default suite uses isolated HTTP, CDP/WebSocket, Supervisor and external
MCP fixtures and temporary files. It does not connect to any deployed browser.
The Control Panel consumes the disabled external-status fixture to verify the
same strict response shape tested by the Rust producer.
The unified-catalog HTTP contracts verify stable discovery before/after External
attachment, independent default routing for two callers, opaque handle/ref
validation, upstream navigation and interaction, error preservation, capability
boundaries, disconnect and reconnect. External fixtures implement the upstream
MCP wire contract. The named-session fixture verifies that per-tab restrictions
survive verified agent navigation, out-of-band identity changes block all
managed operations, an administrator can rebind a stale override, and removing
it restores parent session grants. These fixtures do not prove live compatibility
with a particular user-managed browser installation.

`real_chromium.rs` is an opt-in acceptance test of real Chromium, including
navigation, snapshot/ref actions, form input, overlay refusal, upload,
screenshot, download, viewport, network-idle, reload, native New Tab creation, repeated operator selections, first JPEG and measured viewport metadata, and independent process
ownership, including closing all managed tabs and opening a new tab without
losing the browser-wide CDP connection. Build it with `cargo test --locked --test real_chromium --no-run`.
Run the executable using `fixtures/run-isolated-chromium.sh` inside a disposable
Chromium dependency image with network disabled, empty tmpfs mounts at
`/browser`, `/workspace`, and `/tmp`, and the test binary and script mounted
read-only at `/native-test` and `/fixture.sh`. The fixture expects UID 1000,
`BRIAREUS_ISOLATED_BROWSER_TEST=1`, a fixture-only `BROWSER_CONTROL_TOKEN`,
`BROWSER_CDP_URL=http://127.0.0.1:9222` and
`BROWSER_CONTROL_URL=http://127.0.0.1:9001/RPC2`. When the test executable was
built with Server's custom GCC toolchain, mount its corresponding runtime
library directory read-only at `/native-libs`; the script uses its loader.

Do not attach existing browser or workspace volumes to this test. Production
acceptance separately checks the actual Hand, MCP route, and unchanged
Chromium process after replacement.

# Control Panel API validation

Use the native quality gate from the repository root:

```sh
cargo run --locked --manifest-path scripts/quality-native/Cargo.toml -- --native-only services/control-panel/api/Cargo.toml
```

This checks format, Clippy and Rust tests, including actual HTTP/MCP/WebSocket
fixtures, SQLite schema adoption, encrypted credentials, owner policies,
atomic removal of retired invocation/logging and owner-compatibility tables, and active snapshot preservation,
and provider wire contracts. It does not claim PostgreSQL acceptance.

Production defaults to PostgreSQL. SQLite is explicitly selected with
`CONTROL_PANEL_DATABASE_BACKEND=sqlite` and
`CONTROL_PANEL_SQLITE_PATH`, including `:memory:` for a single-process
fixture. There is no implicit fallback. Both engines use the same logical
native baseline and validate existing tables before adoption.

For PostgreSQL, provision disposable local `initdb` and `pg_ctl` binaries
and set `BRIAREUS_TEST_PG_BIN_DIR`. The test creates a private Unix-socket
cluster and explicitly named fixture databases, not production connections.

```sh
cargo test --locked --manifest-path services/control-panel/api/Cargo.toml --test native_postgres -- --ignored
```

The aggregate gate selects `BRIAREUS_TEST_DATABASE_BACKEND=sqlite`,
`postgresql` or `both`. PostgreSQL and both require the real native
PostgreSQL test; a missing toolchain or failed test cannot produce a receipt.
The [native Gateway/API runtime contracts](../../../gateway/tests/native_control_panel_runtime.rs)
exercise the built native API and Gateway with isolated identity fixtures.
See [migration ownership](../migrations/README.md) and
[database/recovery](../../../../docs/operations/database-and-recovery.md).

## Ghidra editor integration

Run the HTTP fixtures with `cargo test --locked --manifest-path services/control-panel/api/Cargo.toml --lib acceptance::editor:: acceptance::workbench::`.
The opt-in test below also starts the authenticated API fixture and connects it
to a **dedicated disposable** Rust Hand and native Ghidra worker. It writes
comments and evidence, renames a function and saves the project. Use a fresh
fixture per run. Never point either service at a user's projects.

In an isolated shell, set `GHIDRA_INSTALL_DIR` and `CP` for the matching native
Ghidra build. The classpath must include the main and test classes/resources,
Ghidra runtime jars, JUnit 4 and Hamcrest. Use absolute paths. From this
repository's root, build the local Hand and provision the synthetic project.

```bash
cargo build --locked --manifest-path services/hands/ghidra/Cargo.toml
export GHIDRA_MCP_PROJECT_ROOT="$(mktemp -d /tmp/ghidra-panel-XXXXXXXX)"
export GHIDRA_MCP_FILE_ROOT="$(mktemp -d /tmp/ghidra-files-XXXXXXXX)"
export GHIDRA_MCP_AUTH_TOKEN="$(openssl rand -hex 32)"
export GHIDRA_PROJECTS_ROOT="$GHIDRA_MCP_PROJECT_ROOT"
fixture_home="$(mktemp -d /tmp/ghidra-home-XXXXXXXX)"
java_opts=(-Djava.awt.headless=true "-Duser.home=$fixture_home" -cp "$CP")
java "${java_opts[@]}" com.xebyte.core.EditorProjectFixture
java "${java_opts[@]}" "-Dghidra.home=$GHIDRA_INSTALL_DIR" \
  com.xebyte.headless.GhidraMCPHeadlessServer --bind 127.0.0.1 --port 19889 &
worker_pid=$!
```

Wait for the worker to listen before starting the Hand. Use a clean runtime
environment without production credentials or network discovery.

```bash
GHIDRA_MCP_WORKER_URLS=http://127.0.0.1:19889 GHIDRA_MCP_EXCLUSIVE_WORKERS=true \
  RUST_MCP_DISCOVERY_ENABLED=false BIND_HOST=127.0.0.1 PORT=19890 \
  PRIVATE_MCP_ALLOWED_HOSTS=127.0.0.1:19890 \
  "${CARGO_TARGET_DIR:-services/hands/ghidra/target}/debug/briareus-ghidra" &
hand_pid=$!
```

Once both processes are listening, run the test and stop those two processes.

```bash
GHIDRA_EDITOR_TEST_MCP=http://127.0.0.1:19890/mcp \
  cargo test --locked --manifest-path services/control-panel/api/Cargo.toml \
  --lib acceptance::editor_live:: -- --ignored --nocapture
kill "$hand_pid" "$worker_pid"
unset GHIDRA_MCP_AUTH_TOKEN
```

The test checks for exactly one available `editor.gpr` under the temporary
root before writing. It follows calls from `/Boot/program.bin` into
`/Library/program.bin`, exercises stale edits and checks persistence after
release and reopen. Remove only the three temporary directories created above
after both processes exit.

### Event-driven Ghidra coverage

The API listens once per node to
`{namespace}:ghidra:{environment}:statistics:events`. Validate the Hand's
project ID and exact module paths before forwarding ephemeral hints to the
authenticated `management.events` WebSocket topic. There is no API snapshot
cache entry or second Valkey fanout for a hint. A disconnect reports
`analysis.statistics.unavailable`. Reattaching sends
`analysis.statistics.changed` with `full=true` to repair gaps.

`GET /admin/api/analysis/projects/{id}/statistics` accepts up to 64 exact
paths separated by LF in the `paths` query parameter. A response with
`incremental=true` describes **only** those modules, including its totals,
version and timestamps. Its journal counts still apply to the project.
Deduplication requires a complete request. The `live_available` field
reports the API's subscription state.

The disposable editor fixture above also supports an end-to-end live test.
Start with a fresh project for this test instead of running the editor
mutation scenario first. Use a disposable loopback Valkey with authentication
and a private PostgreSQL database for the Hand. Set `POSTGRES_HOST`,
`POSTGRES_PORT`, `POSTGRES_PASSWORD`, `POSTGRES_DATABASE`, and
`POSTGRES_USERNAME` for that database. Before starting the Hand, set
`VALKEY_PASSWORD` to the disposable password and configure both processes.

```bash
export GHIDRA_STATS_TEST_PORT=19893
export GHIDRA_STATS_TEST_NS="ghidra-coverage-test-$(openssl rand -hex 8)"
export GHIDRA_STATS_TEST_PASSWORD="$VALKEY_PASSWORD"
export VALKEY_URL="redis://127.0.0.1:$GHIDRA_STATS_TEST_PORT/0"
export VALKEY_NAMESPACE="$GHIDRA_STATS_TEST_NS" VALKEY_USERNAME=default
export DEPLOYMENT_ENVIRONMENT=test BRIAREUS_SERVICE_TOKEN=fixture-service
export GHIDRA_MCP_JOB_ROOT="$(mktemp -d /tmp/ghidra-jobs-XXXXXXXX)"
export GHIDRA_EDITOR_TEST_MCP=http://127.0.0.1:19890/mcp
```

With the Hand and worker listening, run the two scenarios separately.

```bash
for case in project_statistics_live_edit_refreshes_one_module project_statistics_reconnect_after_subscription_loss; do
  cargo test --locked --manifest-path services/control-panel/api/Cargo.toml \
    --lib "acceptance::statistics::live::$case" -- --ignored --exact --nocapture
done
```

The first test writes through the Ghidra MCP tool directly, receives the
invalidation through the API socket and compares an exact-module request
against a fresh full snapshot. The second cuts only its own subscriber link
and verifies the unavailable and repair events. Stop the disposable services
after the tests and remove their temporary data.

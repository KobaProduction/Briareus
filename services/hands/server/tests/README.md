# Briareus service validation

Run from the repository root:

```sh
cargo test --locked --manifest-path scripts/local-native/Cargo.toml
cargo test --locked --manifest-path scripts/compose-native/Cargo.toml
```

Service-local behavior belongs in this directory. Cross-service authority, telemetry and deployment contracts are owned by `tests/integration/contracts`; test helpers are in `tests/support`. The runner resolves each service and shared module from its independent source root.


## Native Server integration acceptance

Run the focused Server contracts locally against disposable fixtures:

```sh
cargo fmt --check --manifest-path services/hands/server/Cargo.toml
cargo clippy --locked --all-targets --manifest-path services/hands/server/Cargo.toml -- -D warnings
cargo test --locked --manifest-path services/hands/server/Cargo.toml
cargo build --locked --manifest-path services/hands/server/Cargo.toml
cargo test --locked --manifest-path services/hands/server/Cargo.toml --test native_wire
cargo run --locked --manifest-path scripts/compose-native/Cargo.toml -- --check
```

The `native_wire.rs` Rust integration test starts the actual Server binary on
loopback with disposable workspace/home/cache directories and a disposable
native PostgreSQL cluster containing the `server_hand` terminal policy.
Set `BRIAREUS_TEST_PG_BIN_DIR` to a directory containing `initdb` and `pg_ctl`
(or install PostgreSQL development tools exposing `pg_config`). The test never
connects to production Postgres or reads real secrets. It uses synthetic
Valkey/OTLP only for discovery and telemetry, not for terminal permission
fallback. The synthetic OTLP collector rejects any unexpected administrative
HTTP callback; runtime terminal policy is read exclusively from its PostgreSQL
owner store. Runtime policy writes use the Server private, authenticated CAS API.
The dedicated Server CI workflow uses only native Rust tools and does not install Python or uv. It
verifies the 31 captured tool schemas, tool dispatch, Skills/resources,
prompt and fallback, Server Hand PostgreSQL terminal policy updates,
stale revision rejection, dynamic shared policy and process admission,
discovery lease registration/withdrawal, audit metadata and all three OTLP
signals. Native tests exercise real local Git publication, PTY/process
cleanup, retained job metadata, shared mount behavior, symlink races, and
streamed HTTPS attachments against an isolated TLS fixture. The fixture
resolver does not change the production public-address validation.

The Server CI runs the owner suite and builds the Server image without compiling
the Control Panel API. The separate Server and Control Panel Integration CI
exercises the native administrative router against an isolated real Server,
including overview, job status/tail, cancellation, deletion, cleanup and
workspace deletion. Run the same focused integration locally with the
disposable PostgreSQL toolchain:

```sh
cargo test --locked --manifest-path services/hands/server/Cargo.toml --test native_wire server_control_panel_admin_integration -- --ignored --exact
```

The native regression suites are the Server acceptance authority; the Panel
consumer check does not create a production dependency on the Panel.
`native_toolchains.rs` exercises the compiled original-name decorator with
isolated native executable fixtures: argv/exit/JSON passthrough, explicit
overrides, managed Cargo build-dir, cleanup leases, private Files paths, native Cargo ownership records,
collision refusal, missing and unregistered owners, read-only inventory,
active lease evidence and symlink rejection.
Real toolchain hardlink/build and container mount/group checks remain
separate live acceptance; mock fixtures alone do not prove physical deduplication.
The native library tests exercise age/owner boundaries, dry-run, exclusive
Server/native locks, actual process-reference checks, symlink rejection,
rollback before deletion and interrupted-quarantine retention. Run the
opt-in real Server startup and CLI fixture in a Linux Server namespace
with inspectable same-UID processes:

```sh
cargo test --locked --manifest-path services/hands/server/Cargo.toml --test native_cache_lifecycle -- --ignored --nocapture
```

This fixture ages only disposable synthetic cache files and uses an
independent loopback Server with no production credentials. It verifies
that dry-run retains data, apply removes only the aged orphan, and the
automatic startup pass and orderly shutdown work. Real sccache acceptance
must check independent native output trees, actual compiler cache hits,
explicit overrides and release of the original workspace lease.
Run `services/hands/server/tests/cache_mounts.sh <built-server-image>` for
opt-in Docker acceptance. It creates a disposable volume, verifies the
actual image entrypoint, repeated startup, same-mount hardlinks, native
decorator output and rejection of an unsafe cache parent. It never uses the
production workspace or network.
The fixture also verifies Gradle and Maven cache relocation by inode, preserved
private settings, and repeat startup. Native process tests cover JDK/SDK
detection, Gradle Wrapper environment defaults, explicit overrides, and
CMake's ccache launcher defaults. Decorator tests distinguish compiler
`-c` from ccache maintenance `-c` and exercise concurrent compiler calls.
Live build acceptance should separately demonstrate Gradle Wrapper
dependency reuse offline and native FROM-CACHE tasks, Maven offline
compilation, CMake/Ninja and Makefile builds and compiler-cache hits.
Android APK acceptance requires the actual project and its SDK/NDK.
Process regressions additionally verify timer-free empty-group completion,
TERM-resistant descendants, event-driven deadline precision, concurrent
log/completion observers and observer cancellation without job cancellation.
The suite also verifies stable truncated EOF when a descendant retains an
output descriptor beyond the drain deadline. Run the isolated latency sample
with:
```sh
cargo test --locked --manifest-path services/hands/server/Cargo.toml --test native_process short_exec_latency_sample -- --ignored --nocapture
```
The sample measures local process-runtime latency, not Gateway/network latency.
The canonical route is `/infrastructure/server/mcp`; preserve the stable
service ID, private endpoint and existing volume mounts across releases.

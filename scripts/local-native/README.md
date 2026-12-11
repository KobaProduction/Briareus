# Native local V1 orchestration

For Control Panel frontend work, the dedicated [isolated real API + Vite/HMR rig](../../docs/operations/local-ui-development.md) avoids Docker, ZITADEL and OAuth. It is compile-time feature-gated and never changes production authorization.

This Rust CLI replaces the legacy Python local launcher and the local-only
ZITADEL bootstrap glue. All commands work against the existing canonical
repository and its ignored `.local/briareus-v1` state. No service is started
by installing, building or testing this crate.

```sh
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- status
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- init
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- dependencies
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- identity-test
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- identity-bootstrap
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- build [owner]
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- up [owner]
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- stop [owner]
cargo run --locked --manifest-path scripts/local-native/Cargo.toml -- config [owner]
```

`init`, `up`, `build`, and `identity-test` are explicit, not performed during
source validation. `status` only queries Docker. The launcher refuses
non-development Compose operations, unchanged old writer containers, retired
credential aliases, unsafe state paths and unauthorized workspace/home volume
migration. Existing secret bytes are preserved; generated local secrets and
state use private 0600 files. The isolated test identity issuer is restricted
to the `.localhost` authority on port 18081 and cannot connect to an external
identity provider or import operator credentials.

The Rust contracts use a mocked Docker command runner and in-memory identity
API; they do not start containers. See `docs/operations/deployment.md` and the
repo root `AGENTS.md` for deployment and publication boundaries. The native
Compose crate under `scripts/compose-native` owns the service catalog and
Cargo dependency graph; this crate does not maintain a second registry.

# Briareus git

This Rust crate owns the common source-control domain, application and MCP
contracts. Consumers: GitHub and GitLab Hands. Service-owned manifests and
Cargo locks remain independent; there is no cross-provider source dependency.

## Ownership

- `application.rs`, `domain.rs`, `read.rs`, `provision.rs`: typed provider operations,
  selected-account resolution, repository/project creation and fork contracts.
- `accounts.rs`, `ci.rs`, `collaboration.rs`, `review.rs`, `mutation.rs`, `files.rs`:
  common command models, validation and binary/text contracts.
- `local_git.rs`: checkout, account/remote-bound authorization, protected branches,
  publication and bounded credential refresh signaling. Git remains the local transport.
- `policy.rs`: current policy fetched from the private Control Panel API.
- `mcp.rs`, `workflow.rs`, `runtime.rs`: native MCP handlers, embedded resources/prompts,
  explicit local/private launch and shared discovery, audit and telemetry composition.

Provider-specific REST/GraphQL behavior stays in the owning Hand. Shared HTTP,
account resolution, credential-scoped pools, bounded downloads, telemetry and
audit are owned by `shared/hand-core`; private HTTP by `shared/mcp-runtime`.
Control Panel remains the sole account and persistent data authority. The common
layer never replaces provider authorization. Coolify watches only the existing
service-owner directory, while CI checks its actual shared dependencies.

## Validation

From the repository root:

```sh
cargo test --manifest-path shared/hand-core/Cargo.toml
cargo test --manifest-path shared/git/Cargo.toml
cargo test --locked --manifest-path services/hands/svc/github/Cargo.toml
cargo test --locked --manifest-path services/hands/svc/gitlab/Cargo.toml
```

The provider tests exercise the real adapters against local HTTP fixtures:
72 GitHub / 62 GitLab business tools, full catalog metadata, workflow resources,
57 GitHub / 49 GitLab provider wire cases, dynamic policy, selected-account
revocation and audit acceptance. Shared native tests cover real Git checkout,
publication/lease, binary encoding, and authorization guards. JSON contract
fixtures are independent test data, not a second executable implementation.

The migration's isolated real Gateway/Panel SQLite/Valkey acceptance was run
before production cutover (see issue #569). The generic cross-service tests
remain with their owners. The modern MCP Gateway mismatch is tracked separately
in #571; this crate does not own public ingress or Gateway protocol adaptation.
Actual deployment, upstream rights and authenticated consumers must be checked
separately from local fixture tests.

# Briareus git

This leaf owns the common source-control capabilities: the currently deployed
Python module `briareus_git` and its in-place replacement crate `briareus-git`.

Consumers: github, gitlab.

The service-owner directories alone define Coolify Watch Paths; CI checks
this shared dependency for both consumers. Category directories are not
source packages or broad deployment watches. Service configuration fields live
with their service/capability; dependencies contain no imports from this module.

## Provider contracts

Both source-control Hands consume the same capability layer:

- `accounts.py`: revision-aware client caching and public-account projection.
- `provider_tools.py`: shared MCP registrations and structural interfaces for
  account, checkout, issue, fork and repository operations.
- `local_transport.py`: one local Git authorization and publication engine,
  including credential storage, remote/account binding and one bounded refresh.
- `collaboration.py`: shared issue payloads, comment validation and review-thread
  pagination/mutation contracts and advisory post-merge branch cleanup.
- `ci.py`: shared job-log, incomplete-run retry and cancellation contracts.
- `files.py`: structural repository-file interface, text/base64 encoding,
  binary results with byte length and SHA-256.
- `tags.py`: structural tag interface and common MCP registration, with
  normalized tag names and commit IDs.
- `downloads.py`: bounded, credential-free public HTTPS redirect downloads,
  with DNS/IP checks and TLS hostname verification.
- `workflow_guard.py`: common local-first middleware and mutation policy;
  each provider supplies its own tool groups and instructions.

REST/GraphQL endpoints, account resolution, provider-native review and CI
models, and provider-side authorization stay in their respective Hands.
The common layer never substitutes its own permission for provider permission.

## Native migration checkpoint

The native domain, application and MCP boundaries share one implementation
for both providers. They reuse `shared/hand-core` account resolution, HTTP,
audit and telemetry, and `shared/mcp-runtime` for private Streamable HTTP.
Native dispatch now covers all 72 GitHub and 62 GitLab business tools.
The workflow surface adds `read_project_workflow`, `project_workflow`, four
resources and two resource templates to each native Hand. Default/`--local`
launch is restricted to loopback endpoints; owner images use explicit
`--private` mode with canonical Panel and Valkey addresses and discovery.
The owner image recipes now select Rust, but production is not changed by
this local source migration. Do not introduce a second service alias.

The provider owner crates live in the existing github/gitlab directories.
Their frozen MCP catalogs in `tests/mcp_catalog.json` capture the 72/62
business tools from the existing Python MCP transport, including descriptions,
input/output schemas and annotations. The shared loopback MCP regression
compares every implemented tool to the exact baseline, checks selected-account
resolution and fail-closed handling of revoked accounts and malformed input.
The policy implementation has tests for all three-switch combinations. Native
provider fixtures exercise the existing Control Panel resolve route, exact
metadata projections, pagination, public read restrictions and byte-preserving
file reads. GitLab raw binary reads are pinned to metadata commit IDs and
check size. Public download redirects use the shared bounded downloader;
private-address redirects are rejected. Creation fixtures verify the existing
private defaults, provider-specific owner/namespace routing, no blind POST
replay, and rejection of mismatched responses. Live redirected downloads remain a
cutover acceptance item.

Local acceptance includes 57 GitHub and 49 GitLab Python-derived HTTP replay
cases, full native MCP catalog and workflow comparison, dynamic policy
changes, account-scoped HTTP pool and installation-token invalidation, and
local OTLP parent/child HTTP trace verification. These are fixture-based
results, not proof of every provider response or production admission path.

Reproduce the reference and native runtime checks from the repository root:

```sh
python shared/git/tests/generate_reference.py
cargo test --locked --manifest-path shared/hand-core/Cargo.toml
cargo test --locked --manifest-path shared/git/Cargo.toml
cargo test --locked --manifest-path services/hands/svc/github/Cargo.toml
cargo test --locked --manifest-path services/hands/svc/gitlab/Cargo.toml
export CARGO_TARGET_DIR="$PWD/.local/cargo-target"
cargo build --locked --manifest-path services/hands/svc/github/Cargo.toml
cargo build --locked --manifest-path services/hands/svc/gitlab/Cargo.toml
python shared/git/tests/runtime_acceptance.py
cargo build --locked --manifest-path services/gateway/Cargo.toml
BRIAREUS_TEST_GATEWAY_BINARY="$CARGO_TARGET_DIR/debug/briareus-gateway" \
BRIAREUS_TEST_VALKEY_BINARY=/path/to/valkey-server \
BRIAREUS_TEST_GATEWAY_PROTOCOL=2025-11-25 \
python shared/git/tests/gateway_acceptance.py
```

Use the project's Python environment with web and quality dependencies for
these tests. The integrated acceptance starts the actual native Gateway,
Control Panel with SQLite, both Hands and an isolated Valkey server (validated
with 9.1.2). External OIDC and provider HTTP are isolated fixtures. It checks
Gateway routing, selected account credentials, denial after account revocation,
lease renewal and withdrawal, audit persistence and Panel restart. The legacy MCP
protocol check uses the unchanged Gateway. The default modern-protocol run
is retained as a reproducer for the Gateway protocol mismatch tracked in #571;
it requires a separate fix. Do not deploy Gateway as part of this migration.

Remaining rollout gates: real provider and production OIDC smoke tests,
provider diagnostics/redirect behavior beyond the recorded fixtures, image
build and runtime acceptance, and rollback verification. Preserve existing
image resource identities, private DNS aliases, service IDs and public paths.
Remove the Python reference only after full acceptance.

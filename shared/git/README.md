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
- `policy.rs`: deployed GitHub/GitLab read current policy directly from their
  revisioned owner-local PostgreSQL tables; account directory fixtures are
  in-process and reject legacy Panel callbacks; there is no runtime Panel policy HTTP fallback.
- `mcp.rs`, `workflow.rs`, `runtime.rs`: native MCP handlers, embedded resources/prompts,
  explicit local/private launch, discovery and telemetry composition.

Provider-specific REST/GraphQL behavior stays in the owning Hand. Shared HTTP,
account resolution, credential-scoped pools, bounded downloads and telemetry
are owned by `shared/hand-core`; private HTTP by `shared/mcp-runtime`.
Gateway owns public MCP invocation audit, not the Git Hands or Control Panel.
Runtime authority is owner-local PostgreSQL for GitHub/GitLab.
The Panel remains an optional administrative client and a retained legacy
recovery source, not a mandatory account or policy endpoint. The common layer
never replaces actual provider authorization. Coolify watches only the existing
service-owner directory, while CI checks its actual shared dependencies.

## Local Git transport

The native GitHub/GitLab images do not contain Python or uv. They own the
selected provider account, checkout, credential binding and reserved-branch
policy. Local-mode fixtures execute Git locally; private deployments select
the executor before each publication using GIT_PUSH_EXECUTOR:

- auto (default): use the optional Server if its private push route is
  reachable and advertises POST; otherwise use native Git on nodes without
  Server, with an old Server, or when the read-only probe cannot connect.
- native: run Git directly in the Rust Hand, without contacting Server.
- server: require the compatible Server route; fail before push if unavailable.

The native path is fully functional on a standalone Git Hand, including
checkout, credential binding, project hooks, reserved branches and remote-ref
verification. It requires the tools that the repository's own hooks need;
a missing tool fails the push rather than skipping a check. No Python or uv
is added to the native provider image. The optional Server uses its existing
toolchain, process limits and bounded output. Provider credentials remain in
the authorized common Git directory; no credential value or arbitrary shell
command is sent to Server. The provider verifies the selected account for each
managed push. Server independently rechecks the repository binding, both remote
URLs, HEAD and the effective hook digests before execution and verifies the
intended remote ref after success.

Selection uses a read-only GET to the fixed, node-local POST-only route
(405 with Allow: POST). A missing route (404) or connection/timeout failure
during this probe can select native execution in auto mode. An unexpected
response is an explicit preflight error. Once a delegated POST is attempted,
there is never an automatic retry via the native executor, including after
transport failure, rejection or an uncertain result. Verify the remote ref
before retrying an ambiguous push. The result identifies the execution_backend
as native or server. Native child processes receive only a limited operating
environment, not the Hand's private service credentials.

For the default hooks directory, an exact Briareus wrapper preserves an existing
executable project pre-push hook byte-for-byte, runs the current provider guard
and the project hook with the original argv and independently replayed stdin,
and never removes the project hook when reserved-branch policy changes.
Repeated authorization refreshes only the credential binding and changed
guard; it does not replace a project hook by marker matching. Unknown
compositions and unsafe paths fail closed. Safe project-owned custom hooksPath
directories are retained unchanged when no additional reserved-branch policy
is required; otherwise explicit integration is necessary. Linked worktrees
reuse their checked common Git directory and shared credential binding.
`authorize_local_git` pins `user.name`/`user.email` and the explicit author
and committer defaults to the administrator-configured selected-account commit identity when present, or
the identity resolved from the selected provider account otherwise, enables `user.useConfigOnly`, and checks both `git var` identities
before reporting `authorized=true`. The result includes `git_identity` with
name, email, verified author/committer flags, source (`account_settings` or `provider_account`)
and common-directory scope.
It does not alter global Git configuration or existing commits. Explicit Git
command/environment overrides remain the caller's responsibility. Selected account UUIDs are **not pinned** in Git configuration. Reauthorization
replaces an expired credential or a reconnected MCP account even when the
checkout has linked worktrees; it also removes the old account-ID key if
present. Each managed push first resolves the selected provider account,
verifies its current policy and identity, and refreshes its credential. Remote
repository verification, protected-branch policy and project hooks continue
to be enforced. Worktree-specific identity/credential overrides are rejected
rather than overwritten. Concurrent authorizations in one Hand are serialized;
separate arbitrary Git configuration edits are not part of this transaction. The policy is read on each authorization/refresh;
no MCP argument can override it. The private policy endpoint supports an
opt-in account-scoped projection (`include_commit_identity=true&account_id=<selector>`),
with the immutable account ID checked against credential resolution. A nonempty
legacy provider-wide pair without an account binding is rejected by new Hands.
The legacy three-flag response remains available for old Hands. A policy fetch/validation failure
blocks local authorization and managed push rather than guessing identity.
Authorize before committing; settings do not rewrite previous commits or
provide a cryptographic signature, and do not alter provider permissions.

Failures distinguish authentication, project hook rejection, remote-ref
rejection, execution timeout, spawn failure and uncertain remote state.
Untrusted hook output is never forwarded verbatim; use Server diagnostics
for authorized detailed investigation. Do not retry an uncertain push before
checking its remote ref. The private push timeout is bounded by the Server
policy (request budget 600 seconds); longer tasks use the normal authorized
Server job workflow.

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

Selected provider resource/credential rejections can be classified as
caller errors without changing the HTTP status, tool result or authorization.
A failed public fallback with a real dependency error is not masked as the
original access denial. Local filesystem, missing execution dependencies and
unknown Git execution failures remain ERROR; known hook/ref rejections retain
their existing caller-facing diagnostics. Mandatory identity-policy
unavailability is a runtime failure, not invalid input.

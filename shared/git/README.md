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
The native dispatch implements fork, branch/tag/commit reads, file reads,
comparison, directory/tree and code-search operations, plus GitLab project
listing/status and explicit repository/project creation (10 GitHub and 12
GitLab tools). The active provider Hands still
run the complete Python catalog. Do not deploy the
partial native surface or route it through a second service alias.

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

Before cutover, implement and test the remaining operations, workflow Skill
resources/prompt, policy fetching/invalidation, native token caching and local
Git transport; retain branch/review protections, safe provider request-ID and
rate-limit diagnostics, HTTP error spans and audit parity. The final images,
private DNS aliases, service IDs and public paths replace their existing
owners without a second implementation-specific directory/resource name.
Remove the superseded Python implementation only after full acceptance.

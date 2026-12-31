# Briareus V1 Gitlab

Independent GitLab MCP Hand. Its production runtime resolves accounts
and mutable Git policy from the `gitlab_hand` PostgreSQL schema. It does not
contact Control Panel API or access another Hand's schema to authorize a call.

Deploy this owner with `docker-compose.yaml` or the generated
`docker-compose.coolify.yaml`. Use the common environment Destination/network.

The Dockerfile installs this directory's frozen dependency lock and copies its
owned source plus explicitly consumed shared capability packages. The
Dockerfile-specific ignore file excludes all other repository content.

## MCP workflow guidance

The GitLab Hand embeds `src/skills/gitlab-repository-workflow/SKILL.md`
with its own copy of the publishing skill in `src/skills/source-control-publishing`. The native MCP
runtime publishes the Skill text and manifest as resources, plus the
`project_workflow` prompt and `read_project_workflow` read-only tool.
Clients can read `skill://gitlab-repository-workflow/SKILL.md` without a
separate Skills extension or external workflow repository.

The workflow requires inspecting Server's canonical checkout first; nested
GitLab namespaces can have identical project basenames, so ambiguous collisions
require an explicit decision rather than a dated clone directory. The existing
checkout API does **not** yet enforce this behavior.

The advertised MCP version is `git-<12 hex characters>` derived from the
deployed `SOURCE_COMMIT`, or a deterministic `src-<hash>` fallback when it is
not available. The Cargo package version is independent.

## Local publishing guidance

This Hand publishes the shared Briareus-owned `source-control-publishing` Skill
alongside its provider-specific Skill. `read_project_workflow` combines both
texts for clients without Skills support. Actual repository branch policy,
permission checks, canonical Server checkout rules and operator requirements
remain authoritative.

No external workflow repository or build-time Markdown download is required.
Universal Git and multi-agent engineering Skills, when desired, are provided
by the independently installed AI Agent Workflow marketplace.

## Provider capability parity

GitLab exposes native merge request approvals and reviewer assignment, change
requests, draft/ready state, discussions (including pinned diff positions),
note lifecycle, rebase, pipelines and jobs, commit statuses, job artifacts,
repository tags, and text/binary file access.

The Hand uses the shared repository-file/tag interfaces, binary codecs,
download transport and local-first middleware in `shared/git`, alongside
GitHub. Shared account, checkout, issue, file-read, branch, commit, tag,
review-thread and CI operations use `repository` (a project ID or namespace
path), `number` for issue/MR numbers, and `run_id` for shared CI run controls.
For shared issue updates, use `body` and `state="open"|"closed"`; the adapter
maps these to native GitLab fields. Shared branch creation uses `from_branch`,
commit lookup uses `ref`, and review listing uses `cursor` / `next_cursor`.
Local push also uses `repository` and retains its optional lease.
Replace `add_issue_note` and `add_merge_request_note` with
`add_note(project, target, iid, body)` (plus `account_id`), choosing
`target="issue"` or `"merge_request"`. Refresh the MCP catalog after deployment.
Other native operations retain their provider-specific inputs. File operations accept
`encoding="utf-8"` or `encoding="base64"`. Artifact downloads return the
exact bytes as base64 with their size and SHA-256.

Approvals, approval rules and GraphQL review actions depend on instance
version, tier and account permissions. Rebase checks the expected source HEAD
before queueing, but GitLab does not make that precheck atomic. Poll the merge
request for completion. Native approval rules and merge status remain
authoritative.

Use the canonical local checkout and authenticated Git transport for branch
rename, fast-forward, reset, history rewrite and cross-ref file copies.
GitLab push supports an explicit expected remote SHA for force-with-lease.
The Hand does not emulate GitHub-specific ref APIs using unsafe multi-step
remote mutations.

## Forks and source-branch retention

Use `fork_repository(account_id, repository, namespace, name)` with an explicit
destination. GitLab resolves the exact namespace and requests private visibility.
Check import status before checkout; acceptance does not imply completion.
Namespace lookup and submission failures identify their phase, bounded
provider request ID and available rate-limit evidence. Service accounts
require an eligible group destination; the native provider determines
effective permissions. An accepted but failed import remains not ready.
Creation without an explicit namespace verifies the authenticated user's
identity before submission and checks the returned full destination.
Project status and project lists omit runner registration credentials and
raw import URLs/errors, including nested fork-parent metadata.
PR/MR creation and merge return advisory cleanup guidance; no implicit branch
deletion is performed by that guidance. Check actual merged state before cleanup.

## Credential modes

See the [credential matrix](../../../../docs/hands/source-control.md#credential-types-and-actual-authority).
CI job tokens verify through GET /job and expose only a bounded job identity
and explicitly supported reads/checkout; they cannot authorize local commits
or managed push. Named account-level requests never silently become public reads.
A repository fallback on 403/404 is labeled public_read_fallback; a 401 is an error.

## Local Git identity

Local Git identity is derived from the authenticated `/user` result. The
provider commit email takes precedence, then primary or public email when
no commit email is supplied. Missing or unusable email is an explicit
authorization error; no GitLab.com noreply address is guessed for self-managed
instances or private email selections.
`authorize_local_git` configures and verifies the default author and committer
in the existing checkout, and returns `git_identity`. The selected account's name
and email in Control Panel → Version Control → Accounts → Edit account override
these metadata defaults when both are configured. Empty fields use the
identity resolved from that account. Authorize before creating commits, and reauthorize existing checkouts
after a policy change; credentials and provider permissions remain independent. See the
[common Git authorization contract](https://github.com/KobaProduction/Briareus/blob/v1/shared/git/README.md#local-git-transport)
for linked-worktree conflict checks and credential scope.

## Rust module boundaries

`src/provider.rs` owns GitLab transport credentials and the explicit provider
contract; it does not depend on Control Panel runtime availability. The
`accounts` owner keeps public/PAT/job-token capability evidence separate from
project membership permissions. `read` handles project-scoped reads, project
listing and exact binary file retrieval, pinning raw bytes to the confirmed
commit and preserving the explicit, bounded public-read fallback. `ci` and
`collaboration` own pipeline/job and issue/note lifecycle respectively; their
operation-specific modules reuse the selected-account transport rather than
introducing another HTTP client or MCP surface. `review` owns merge requests,
thread checks, approvals and reviewer operations. `mutation` owns branch, tag,
file, commit-action and MR-rebase writes with explicit branch/SHA guards.
`local_git` owns checkout, selected identity authorization and bounded push
refresh; `provision` owns namespace selection and create-project receipts.

Test fixtures in `src/provider/tests.rs` and `src/provider/read/tests.rs`
exercise encoded project/namespace routes, Panel account-resolution
wire contracts, selected credentials, job-token isolation, HTTP rejections,
public fallback and immutable results. Operation-local tests cover strict
input/path validation. Provider-independent DTOs, Git publishing, local Git
safety and transport policy remain in `shared/git` and `shared/hand-required/hand-core`.
Every source refactor must retain upstream request/response semantics and
never retry an ambiguous GitLab mutation automatically.

## Native runtime and tests

The owner Dockerfile builds the Rust executable from the frozen `Cargo.lock`
and starts it in explicit `--private` mode. Default/`--local` launch is
loopback-only. The Compose service ID, private DNS alias, workspace volume,
account IDs and public path remain unchanged. The provider uses the shared
`briareus-git`, `briareus-hand-core` and `briareus-mcp-runtime` crates.

The immutable JSON test fixtures capture the 62 business-tool schemas,
workflow resources and 49 upstream request/response cases. All provider
regressions execute the native Rust implementation, including policy changes,
revoked account rejection, audit acceptance and local Git authority. The
retired adapter is not needed to run tests. See [shared git](https://github.com/KobaProduction/Briareus/blob/v1/shared/git/README.md).

Run from this owner directory:

```sh
cargo fmt --check
cargo test --locked
cargo clippy --locked --all-targets -- -D warnings
```

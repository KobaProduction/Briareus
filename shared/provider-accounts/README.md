# V1 external provider accounts — issues #594 and #612

This is a reusable Rust implementation, not a new service or a shared database.
Each of the five provider Hands binds a closed `ProviderHand` identity to its own
PostgreSQL schema: coolify_hand, github_hand, gitlab_hand, grafana_hand,
or signoz_hand. Grafana's existing tool-policy tables are not replaced.

The crate `briareus-provider-accounts` contains provider account metadata,
encrypted credential persistence, credential verification and private
administration. It does **not** implement human/OIDC login or provide a
separately deployed database/service. `ProviderHand` denotes the fixed service
owning a provider's account schema and private endpoint, not the human owner
of an account.

The established PostgreSQL `owner_accounts` table and private HTTP
`/internal/owner-accounts/v1` prefix remain unchanged compatibility contracts;
Rust and package symbol names are not wire/storage migrations.

## Storage, authority and handoff

- ProviderAccountStore::prepare_empty is an explicit migration operation, never a
  startup fallback. Runtime uses ProviderAccountStore::new with the exact owner
  search_path. A missing, inactive or corrupt schema cannot resolve accounts.
- All five owner stores and the Control Panel API consume the same protected
  `BRIAREUS_ENCRYPTION_KEY` Fernet key from the node's approved Shared secret
  scope. This is a consciously shared cryptographic trust boundary, **not**
  shared table access: Hands must not read Panel-owned tables, Panel HTTP
  endpoints or Valkey authorization caches during account resolution.
- Preserve a database and source-key backup before transfer. For the operator-approved
  static nine-account Tambov set, use direct, verified transfer without adding a
  permanent legacy write-fence mechanism. Recheck the source rows and decrypted
  credentials before activation; abort on drift. Import exact UUID, alias,
  timestamps, revision, TLS metadata and commit identity. Each owner immediately
  encrypts the credential under the same existing `BRIAREUS_ENCRYPTION_KEY`
  used to decrypt legacy Panel rows; no key rotation is performed, and
  plaintext is never returned.
- Stage retries of identical records succeed; conflicting retries fail.
  Sealing requires the exact account count and deterministic complete
  public-metadata digest. A partially imported set stays inactive.
- AccountDirectory::sources returns public metadata only. Every resolve
  hits owner-local durable storage; disabled accounts and invalid keys
  fail closed. ProviderAccountStore::revoke applies revision-checked soft revocation.
- **Operator-approved Tambov configuration:** all five Hands reuse the existing
  PostgreSQL principal `postgres`, without new user accounts or new server
  containers. Fixed per-Hand `search_path` isolates application queries by
  convention, **not PostgreSQL privileges**; compromise of this shared
  principal would expose other schemas. This is an explicit trust trade-off.

## Current implementation boundary

Provider Hand-local account resolution, revision-checked policies and
fixed-destination administrative clients are integrated into shared `v1`.
The accepted #594 migration transferred provider accounts and retired the
former Panel compatibility account/policy tables through
`0009_retire_panel_compat`, after checking owner-local coverage. The historical
one-off `migrate_live` executable was retired because its `public.*_accounts`
source tables no longer exist; it was not a runtime dependency. A historical
Panel account table is not a runtime fallback; the Control Panel administers
the owning Hands through private authenticated contracts.

The #594 rollout was accepted with a documented qualification: physical
cold startup with both Panel applications absent and the extended
outage/revocation/recovery matrix remain unverified. Do not equate published
source, owner schemas or healthy deployments with that missing evidence.

## Private management HTTP contract (mounted in owner Hands)

The library exports `provider_accounts_router(store, service_token)`, intended
for **only** the existing Hand's private listener and network, never the
Gateway public MCP router. It independently enforces the exact canonical
private Host for its fixed Hand identity and validates the service bearer
with constant-time comparison. It rejects
missing/duplicate/invalid Authorization headers, and marks responses
`Cache-Control: no-store`. JSON bodies are limited to 256 KiB; the HTTP
service never returns plaintext or encrypted credentials.

| Method | Path (`/internal/owner-accounts/v1` prefix) | Result |
| --- | --- | --- |
| GET | `/state` | Whether the Hand has an activated owner store and its generation |
| GET | `/manifest` | Current staged account count and SHA-256 digest of complete public metadata; no credential |
| POST | `/stage` | Stage one typed account before activation; HTTP 204, identical retries allowed |
| POST | `/activate` | Atomically accept a matching `{count,digest}`; HTTP 204 |
| GET | `/accounts` | Active owner account public metadata; HTTP 503 before activation |
| PUT | `/accounts/{id}` | Revision-checked update/create, exact path ID, no credential in response |
| POST | `/accounts/{id}/revoke` | Revision-checked durable revocation, retains ID and history |
| POST | `/accounts/{id}/verify` | Provider verification by the owning Hand, returning bounded safe status without credential or provider body |
| GET/PUT | `/git-policy` | Owner-local Git mutation policy with revision CAS (GitHub/GitLab only) |
| GET/PUT | `/signoz-policy` | Owner-local SigNoz alert grants with revision CAS (SigNoz only) |

Provider URLs, keys, credentials and SQL errors are never copied into error
bodies. Invalid changes fail 422, stale writes or aliases fail 409, absent
accounts return 404, and unavailable/unencrypted state fails 503. All routes
require private service authorization, including state and manifest readers.
Authentication does **not** authorize exposing these endpoints on the public
Gateway or bypassing the operator-approved data transfer procedure. Activation
is an explicit single-shot maintenance operation; its count/digest verification
must be combined with a fresh source-state and secret comparison, not treated
as proof that all legacy writers were disabled.

The existing PostgreSQL CI acceptance fixture now exercises the HTTP contract
in a disposable Unix-socket cluster with a loopback-only HTTP listener;
production databases, real credentials and live account mutations are not used.

## Fixed-destination Panel administration client

The library also provides `ProviderAccountAdminClient::new(owner, private_token)`, a
closed-provider HTTP client that targets exactly the selected Hand's private
Compose hostname and `/internal/owner-accounts/v1` routes. It cannot forward a
caller-supplied URL, account provider `base_url`, absolute path, redirect or
proxy. The service token is a sensitive HTTP header; requests have bounded
connection/response deadlines and responses are size-limited and validated
against the exact owner identity. It exposes typed state/manifest, public list,
import, activation, CAS update and durable revocation, with no generic forward
or raw secret response. The released `v1` Panel API delegates PostgreSQL account administration to
this owner-local client. SQLite remains an explicit local/test backend, not a
production fallback. Legacy Panel compatibility tables were retired in
revision `0009_retire_panel_compat`; independent cold-start and extended-outage
acceptance remain separate from this source contract.

# V1 provider-owned account storage — issue #594

This is a reusable Rust implementation, not a new service or a shared database.
Each of the five provider Hands binds a closed Owner identity to its own
PostgreSQL schema: coolify_hand, github_hand, gitlab_hand, grafana_hand,
or signoz_hand. Grafana's existing tool-policy tables are not replaced.

## Storage, authority and handoff

- OwnerStore::prepare_empty is an explicit migration operation, never a
  startup fallback. Runtime uses OwnerStore::new with the exact owner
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
  fail closed. OwnerStore::revoke applies revision-checked soft revocation.
- Database roles must be scoped to each Hand schema. There must be no
  blanket permissions to public Panel tables or other owner schemas.

## Current implementation boundary

The owner-local private transfer routes are implemented and mounted by the
five Hands in the unpublished-to-`v1` feature branch `feat/v1-owner-accounts-594`.
Their production deployments still run the previously accepted Panel-backed
revisions. Wiring the typed client into Panel API administration, actual lossless
account transfer, scoped PostgreSQL grants, per-provider production cutover and
remaining runtime-policy migration are not completed.
PostgreSQL transaction and recovery acceptance uses an isolated Unix-socket
CI cluster; that is not acceptance of production data.
Do not select this store in a live Hand or turn off
the Panel until each stage is verified. This library introduces no
legacy fallback, process feature toggle or implicit production migration.

## Private management HTTP contract (mounted in feature-branch Hands)

The library exports `owner_accounts_router(store, service_token)`, intended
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

The library also provides `OwnerAdminClient::new(owner, private_token)`, a
closed-provider HTTP client that targets exactly the selected Hand's private
Compose hostname and `/internal/owner-accounts/v1` routes. It cannot forward a
caller-supplied URL, account provider `base_url`, absolute path, redirect or
proxy. The service token is a sensitive HTTP header; requests have bounded
connection/response deadlines and responses are size-limited and validated
against the exact owner identity. It exposes typed state/manifest, public list,
import, activation, CAS update and durable revocation, with no generic forward
or raw secret response. The Panel API does **not** call this client yet; its
management wiring and migration write fence must be implemented together.

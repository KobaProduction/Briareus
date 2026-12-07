# V1 provider-owned account storage — issue #594

This is a reusable Rust implementation, not a new service or a shared database.
Each of the five provider Hands binds a closed Owner identity to its own
PostgreSQL schema: coolify_hand, github_hand, gitlab_hand, grafana_hand,
or signoz_hand. Grafana's existing tool-policy tables are not replaced.

## Storage, authority and handoff

- OwnerStore::prepare_empty is an explicit migration operation, never a
  startup fallback. Runtime uses OwnerStore::new with the exact owner
  search_path. A missing, inactive or corrupt schema cannot resolve accounts.
- The Hand uses its own Fernet key; it does not read Panel encryption keys,
  Panel-owned tables, Panel HTTP endpoints or Valkey authorization caches.
- First freeze legacy Panel account writes, preserve a database and key
  backup, then stage typed accounts with exact UUID, alias, timestamp,
  revision, TLS metadata, commit identity and plaintext credential via a
  separately authenticated private transfer. The owner encrypts the
  credential immediately under its key; plaintext is never returned.
- Stage retries of identical records succeed; conflicting retries fail.
  Sealing requires the exact account count and deterministic complete
  public-metadata digest. A partially imported set stays inactive.
- AccountDirectory::sources returns public metadata only. Every resolve
  hits owner-local durable storage; disabled accounts and invalid keys
  fail closed. OwnerStore::revoke applies revision-checked soft revocation.
- Database roles must be scoped to each Hand schema. There must be no
  blanket permissions to public Panel tables or other owner schemas.

## Current implementation boundary

The owner-local private transfer routes are implemented and tested but not
mounted into active Hands. The legacy Panel write fence, wiring the provided client into Panel API
and its admin proxy, actual lossless data transfer, scoped PostgreSQL role
grants and per-provider runtime cutover remain separate unimplemented steps.
PostgreSQL transaction and recovery acceptance uses an isolated Unix-socket
CI cluster; that is not acceptance of production data.
Do not select this store in a live Hand or turn off
the Panel until each stage is verified. This library introduces no
legacy fallback, process feature toggle or implicit production migration.

## Private management HTTP contract (not yet mounted in active Hands)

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
The authentication requirement is **not** an authorization to expose these
endpoints on the public Gateway or to bypass operator approval and Panel write
fencing. Activation is an explicit single-shot maintenance operation and does
not itself prove the legacy Panel was frozen.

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

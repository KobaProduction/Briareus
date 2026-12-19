# Private Chromium controller (disabled staging scaffold)

Build the dedicated `resource-controller` target from the repository root Docker context using `services/control-panel/resource-controls/owner/Dockerfile.resource-controller`. This is a separate image target, not a change to the default Panel image or Git watchers. `compose.staging.yaml` describes only an inert profile: no profile is active by default, activation is disabled unless explicitly enabled, and it cannot pull any image. It has no network, published ports, extra capabilities, privileged mode, Git credentials or host Docker socket. No deployment configuration was changed.

## Binding and independently trusted authorities

A new deployment owner must provision one service instance/node. Mount a reviewed `scope.json` matching `scope.schema.json`, with the exact Gateway node id, site, and pinned reviewed recipe digest. Before setting any activation flag, provision the site-specific mount permissions and independent authority services; they are not supplied by this manifest. The Panel caller already requires a node admin session.

Five separate PEM files, outside Git, open only within the configuration mount: `panel-verify.pem`, `panel-reply-sign.pem`, `owner-sign.pem`, `publisher-verify.pem`, and `observer-verify.pem`. Dedicate keys to this deployment and to their roles. The publisher and observer must not share signing keys or privileges. Input/output logs must not contain requests, source bodies, or keys. Uploading or signing credentials in the Panel is not supported.

The socket parent must be an owner-prepared directory owned by the controller user (1000); 0700, or 0750 with an independently controlled group. The controller creates only `control.sock`, mode 0660, and removes only its own socket on clean shutdown. The other services use one separately provisioned socket each. Do not mount an arbitrary host directory or daemon socket into these volumes. An unowned/existing control socket fails binding rather than being replaced.

## Broker protocol v1

The owner connects over fixed Unix sockets, to HTTP path `/v1/chromium`. Each message is a bounded JSON string wrapping an EdDSA JWT. A 35s maximum validity, direction-specific issuer/audience, exact node/target and a fresh correlated nonce are mandatory. The request issuer is `briareus-chromium-resource-owner-v1`; separate audience-and-response issuers are `briareus-chromium-gitops-publisher-v1` and `briareus-chromium-runtime-observer-v1`. Every operation is fixed to `ArthurKoba/infrastructure`, `refs/heads/main`, and the approved site Chromium Compose path. No user URL, desired YAML, command, secret, or arbitrary target crosses the write interface.

- `source`: publisher sends the exact tracked recipe, source HEAD and independently determined commit that deployed that recipe, its current four literals, latest accepted revision and flags proving an exclusive watch path, enabled Auto Deploy and a held rollout admission gate. Reject output that includes actual secrets.
- `observe`: independent owner returns typed effective Docker limits, timestamp, health, full running container ID and the commit actually stamped by the deployment. Its binding echoes the expected source head and exact scope. A stale/failed observation or deployment mismatch cannot authorize a write or verify running state.
- `compare_write`: publisher receives only numeric limits, exact node/site/ref, authenticated actor, operation nonce, fenced Git head, prior accepted revision and runtime generation. It must reread the tracked recipe and reapply the same pinned fixed-field planner, revalidate the independent runtime gate, and enforce atomic Git CAS plus durable audit/idempotency. The new Git receipt is not a Docker receipt. Publish via the existing Git-based Auto Deploy only.

HTTP 409 means the CAS fence rejected; reload before any new action. Other rejected/missing/untrusted responses fail closed as unavailable and are not automatically repeated. If a valid write succeeded but its response was lost, reconcile the durable publisher receipt and fresh independent runtime readback. Do not infer success from a returned commit alone.

The first live setup remains a Tambov-only no-value-change parity rollout described in `../../api/RESOURCE_CONTROLS.md`; no staging fixtures issue credentials or contact real services.

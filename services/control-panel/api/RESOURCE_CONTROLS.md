# Node container resource editor

Panel → Settings → Container resources exposes Chromium, Hand Server and Serena drafts for the authenticated Gateway node. A node admin's browser session is required. PUT and POST verify Origin. The node and actor come from Gateway, never from a browser-supplied path, query or body.

## Persistence and presentation

- PUT requires all four finite validated integers: CPU millicores (1,000 per CPU), memory MiB, PIDs and /dev/shm MiB. It records actor, timestamp, node, target and revision. It never writes runtime state. A stale revision yields 409.
- PostgreSQL uses `control_panel_resources.drafts`, isolated from core schema 0009. Creation is transactional and refuses to change the effective PostgreSQL search path. SQLite uses a separate file beside the configured Panel DB.
- The effective state is separate from the draft. Hand Server can supply partial authenticated cgroup readback. Missing/unknown is not unlimited or zero.
- Apply requires a selected saved revision and expected source head. Its receipt means accepted, not deployed. A verified status requires a fresh healthy observation with the same deployment commit and all four matching settings; otherwise the Panel indicates pending or drift. A transport timeout is ambiguous: reload status, do not automatically re-submit.

## Chromium private controller contract (not provisioned)

The API defaults to off. It only dials `/run/briareus-resource-controller/control.sock` when `BRIAREUS_RESOURCE_CONTROL_ENABLED=1` and dedicated `BRIAREUS_RESOURCE_PANEL_SIGNING_PEM` / `BRIAREUS_RESOURCE_CONTROLLER_VERIFY_PEM` are correctly configured. No HTTP port, DNS or proxy connects the panel to the controller. Restrict the dedicated socket's parent and peer ACL; do not put Docker sockets, terminal utilities, repositories or credentials in the Panel. The two directions have distinct Ed25519 keys, a fixed issuer/audience, short expiry and node/target/request correlation. The controller checks Gateway node binding explicitly and accepts only Provider Chromium.

Deployment wiring must supply `ChromiumAuthority` before calling `serve_chromium_owner`. It must independently prove:

1. Exact service bindings for `ArthurKoba/infrastructure` main, only `deploy/<approved-site>/chromium/docker-compose.coolify.yaml` on each node. Auto Deploy stays on. No unrelated consumer may match these directory paths.
2. Current effective four Docker settings, the exact approved Compose source and rollout admission/health evidence. Capture the effective values separately at Tambov and Morshansk; do not infer them from current environment entries, memory defaults or an old commit. Each node needs independent readback.
3. Before allowing applies, introduce the controller marker and four literal values already in effect, make the first Git-based deployment without deleting the former variables, then verify all effective values, status, profile and routing. No actual cutover is performed here. The exact approved non-resource file text is bound to the planner, which rejects interpolated/modified inputs and only rewrites four scalars. No Compose definitions except those four may change; memory swap explicit overrides, mounts, images, routing, profiles and authentication remain untouched.
4. Implement a repository-and-path-scoped atomic Git ref CAS plus idempotent audit and monotone draft admission. Revalidate the bound deployment generation / rollout gate, source revision, target and previous accepted revision at commit. A conflict terminates, never blindly retries. Rollout is via existing Auto Deploy (including SHM recreate). Retain prior config and allow a deliberate, verified rollback through the same bounded authority.
5. Clean up an old resource variable only after every consumer and deployment variant is proven to no longer read it. Existing env complements unrelated to these resource fields are out of scope.

The implementation supplies the wire, owner handler and a deterministic fixed-field patch planner. Only the disposable acceptance fixture implements the writer in this repository. No existing legitimate restricted remote Git CAS or Docker readback service was available for installation. Until a real owner grants/provisions that authority (and passing source parity), Apply remains disabled and there is no production deployment. Server and Serena actuation require their separate owner-specific authority; draft saving does not imply they are configurable in runtime.

## First-site handoff: Tambov only

The deployment owner needs a dedicated writer for exactly the Tambov path and ref named above and a separate read-only observation of only the Tambov Chromium container. That service, its entrypoint/deployment manifest, and its production keys are not in this candidate. Do not mount a host or Docker socket into the Panel or give it the writer's credentials. Provisioning is distinct from posting source for CI.

The first candidate is a one-site parity deploy, not a limit change. Take an authorized Docker read of CPU, RAM, PIDs and SHM, plus existing memory/swap policy, independently on Tambov. Verify the source is the currently tracked recipe and exactly one deployment consumes the file. Render the marker and literals with all four original values; an unrepresentable or unknown original value blocks the cutover. Compare rendered effective fields, then let normal Git-based Auto Deploy act. Accept only if the replacement remains healthy, the exact four limits and swap still match, and Playwright's existing routing and the retained profile still work. Leave the other site's source and all old variables alone until the owner proves that no remaining consumer needs them.

The optional local Git fixture can be run with `cargo test --locked --offline --test resource_git_cas` from this API directory. It uses a real disposable bare Git repository without remotes. Two writers race using the exact same expected branch/audit state; only one atomic update can win. A separate rejected transaction proves that a divergent audit ref cannot partially change the infrastructure branch. This does not certify real production permissions or deployment readback.

### Preservation of existing defaults

The readback protocol distinguishes declared Docker CPU without a quota (explicit null) from missing readback. For PIDs it distinguishes an inherited/omitted declaration, explicit `0`, explicit `-1`, and finite child limits; it does not normalize one into another during adoption. The effective cgroup PIDs count can be constrained by a parent and must not be copied as a Docker declaration. The first seed planner only replaces a byte-pinned deployed recipe when all four resolved legacy values and the actual Docker configuration independently agree. It preserves inherited or unbounded existing fields, never changes swap, and refuses unknown measurements instead of substituting numbers. New user-requested caps remain finite and bounded.

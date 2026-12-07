# Serena Engine — private upstream utility

This independently deployed Python runtime owns the pinned upstream Serena
distribution, its stdio MCP children and the language-server process groups.
It is not a Briareus Hand or public MCP server. The Rust
[Serena Hand](../../services/hands/serena/README.md) owns the registry, public
tool catalog, authorization, audit and telemetry. A Hand-only build never
installs the Engine's Python dependencies; an Engine-only build never compiles
Rust.

The supervisor preserves the upstream stdio wire. Its private Unix socket
`/var/lib/briareus/serena/.engine.sock` accepts only same-UID peers (0600),
and the persistent-volume lock prevents concurrent engines from owning the
same HOME directories. Version 1 accepts a bounded start header containing
only a session identifier and a canonical project selector, then relays
bounded newline-delimited MCP frames. It does not expose a TCP port,
arbitrary executable, command-line argument, environment or shell interface.
The Hand filters the public catalog and calls. The socket volume is trusted
private transport; never mount it into arbitrary consumers or expose it
through a filesystem Hand. Each project has one owned process group; duplicate
project IDs/folders and capacity overflow fail before dispatch. Cleanup is
confirmed before another session may use the same project. An ambiguous
mutation is never automatically replayed.

The pinned source commit and frozen artifact recipe live in this directory's
Dockerfile. The upstream runtime lock keeps artifact hashes; separately pinned
PEP 517 build wheels are verified against `upstream-build-wheels.txt`.
The build retrieves the pinned PEP 517 wheels with bounded socket timeouts
and retries, trying the resolved CDN addresses in turn rather than pinning
a particular address. Redirects are rejected and SHA-256 is checked before
installation. There is no package installation on Engine startup. Preserve
TLS and hash verification.
An upgrade must validate the exact upstream tool inventory and real LSP
behavior. Rust Hand image builds and Engine image builds have separate CI
workflows.

## Deployment and one-time cutover

Deploy the Engine as a private Coolify application from this directory.
Use `v1`, Base Directory `/engines/serena`, Compose Location
`/docker-compose.coolify.yaml`, Watch Paths `engines/serena/**` only,
and the same node/Destination as the existing Hand. No domain, port or MCP
discovery identity. The Hand's existing resource and public identity remain
unchanged. The generic `docker-compose.yaml` joins the existing private
network; Coolify uses its own Destination network.

**Verify the actual volume identities before deploying.** Both applications
must mount the same existing Serena state and workspace volumes with the same
internal paths and UID 1000. Set the required `SERENA_STATE_VOLUME` selector to the same verified existing
physical volume in both applications. Workspace uses the existing node-scoped
Compose name. Do not create a replacement volume to
resolve a missing-volume error. The Engine owns the existing project HOME
directories and socket, the Hand alone writes `projects.json` in the same
volume. Existing registry format and private homes require no conversion.
The Hand's workspace is read-only; the Engine's workspace is writable.

Before the first split deployment, confirm existing state and workspace,
back up registry/private state according to the operator's recovery policy,
and drain active Serena project calls. Start the new Engine without dispatching
project sessions; verify its same-UID socket health. Then replace only the
former embedded Hand. Ensure the old container is stopped before starting
any project child through the new Engine. Do not run two project-process
owners against the same HOME. Roll back by draining the new Hand, stopping
the Engine, and redeploying the former image with the same original volumes.
Never delete a volume merely to roll back.

The original `SERENA_MEMORY_LIMIT` controls the Engine and its descendants.
The Hand's independent memory limit defaults to 512 MiB. Configure
`SERENA_MAX_PROCESSES` consistently; existing Hand idle/eviction settings
stay with the Hand. No new shared secret is required for the local socket.
A Hand restart closes its old socket sessions without restarting the Engine.
An Engine restart terminates its workers and changes its boot identity;
the Hand refreshes the catalog and opens new sessions on subsequent calls,
without replaying an uncertain operation.

For isolated local operation, provision dedicated state/workspace volumes
and the existing private network before starting the Engine and Hand.
Use the same explicit state selector, deployment environment and workspace path.
Do not start a development instance against production volumes.

## Validation

```sh
python3 -m unittest discover -s engines/serena/tests -v
docker build -t briareus-serena-engine-contract engines/serena
cargo test --locked --features contract-fixture --manifest-path services/hands/serena/Cargo.toml
```

The Python tests check private socket ownership, exclusive volume lock,
bounded admission, duplicate and path rejection. Rust contracts exercise the
actual socket/stdio supervisor with a disposable upstream fixture, including
per-project serialization, busy limits, registry persistence, independent
restarts, descendant cleanup and no replay. The real upstream test uses the
pinned executable and operator-provisioned toolchains in an isolated
workspace; see the Hand's [test instructions](https://github.com/KobaProduction/Briareus/blob/v1/services/hands/serena/tests/README.md).
Container health and synthetic fixtures alone are not production acceptance.

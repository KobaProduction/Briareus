# Build inputs, Compose and Watch Paths — V1

Each resource in [`deploy/services.json`](../../deploy/services.json) is an independently deployable application. The catalog has four required core entries and eleven optional Hand entries; it contains the authoritative source/Compose/Watch Path selection. Hand images typically consume the shared `deploy/templates/mcp-service.yaml` settings.

## Generating and validating inputs

From the repository root:

```sh
python scripts/briareus_catalog.py --check
python scripts/briareus_dockerfiles.py --check
uv run --frozen --no-env-file --group quality python scripts/briareus_coolify.py --check
```

When changing actual imports or dependencies, regenerate the relevant catalog/Dockerfile/Coolify inputs with their corresponding scripts, review generated changes, then rerun `--check`. Validation of generated files does not update Coolify's saved Application variables or Watch Paths.

Each source owner owns its manifest, frozen dependency lock, Dockerfile and Compose entrypoints. Python images use their service-owned `uv.lock`; native Rust images use `Cargo.lock`. Production installs the **service-owned lock**, not an arbitrary resolution from root development dependencies. Dependency images must not copy shared Briareus application source.

## Watch Paths and isolation

Watch the owning service directory and the explicitly consumed **shared leaf packages**; do not Watch all of `shared/**` or the entire repository. MCP Hands also consume the shared deployment-template directory. Independent control-plane/Hand updates should not trigger a Dependencies rebuild or unrelated services.

Use the correct source Build/Base Directory and service-owned generated `docker-compose.coolify.yaml` for Coolify; actual saved values and parser behavior are independently verified. The public Gateway is one receiver; all internal resources attach to the same node's private Destination/network, not a host-level bridge with exposed PostgreSQL/CDP ports.

The operator may export a private Watch Path handout with:

```sh
python scripts/briareus_catalog.py --export .local/briareus-v1-coolify/watch-paths.txt
```

That export is ignored local state and should be deleted after use; it is not a source of truth for automatically saved Coolify settings. Do not create extra project clones or persistent ad-hoc workspaces for handouts.

See [deployment](deployment.md), [core sharing](../core/shared-and-discovery.md) and [Git/worktrees](git-and-worktrees.md).

## Native Skills versus MCP image builds

Each relevant Hand includes its own Briareus-specific `SKILL.md` in the source
tree. Its Dockerfile copies that Hand's source and the explicitly consumed
shared runtime. A build does **not** fetch external AI Agent Workflow documents.

The separate GitHub marketplace for AI Agent Workflow publishes reusable
engineering Skills independently. Updating those Markdown instructions does
not require rebuilding any Briareus image. Briareus itself publishes one
project-specific Skill through its own GitHub marketplace. A changed Briareus
MCP implementation or locally bundled provider Skill still requires the usual
scoped Hand build/deploy before the running MCP changes.

Skill discovery in ChatGPT and MCP Resources are independent client surfaces;
MCP `skills/list` may succeed even when a user has not installed a marketplace
Skill. Preserve permissions and the live deployment acceptance boundaries.

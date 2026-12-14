# SigNoz, Grafana and Coolify Hands — observability and controlled operations

**Catalog:** `signoz`, `grafana`, `coolify`. **Sources:** [SigNoz](../../services/hands/observability/signoz/README.md), [Grafana](../../services/hands/observability/grafana/README.md) and [Coolify](../../services/hands/infrastructure/coolify/README.md).

SigNoz provides telemetry and account-scoped alert management at `/observability/signoz/mcp`. Alert mutations and test notifications require separate, default-deny Control Panel grants and explicit confirmation.
Coolify is a separate infrastructure Hand at `/infrastructure/coolify/mcp`,
providing metadata, deployment/build journals, application runtime logs,
variable status and deliberately authorized restart/deploy actions. There is
no combined Observability MCP.

## Privacy and permission boundary

Coolify resolves the explicitly selected encrypted account from its own owner-managed PostgreSQL schema.
Container runtime logs require Coolify `read:sensitive`; they are bounded and
best-effort redacted, with their text omitted from invocation audit. Reading
configuration is more restricted:

- **Shared Variables:** only configured/presence, length and optional irreversible
  first-two/last-two mask; never raw values, never reveal locked values.
- **Application variables:** metadata by default. Full reading of one nonshared,
  unlocked variable requires separate prepare and confirm MCP calls, an
  operator permission assertion, and a short-lived single-use challenge.
- **Mutations:** restart one application/service or deploy one app only with
  `confirm=true`, selected resource scope and upstream `deploy` permission.

Coolify API permissions, resource scope and human/operator authority are
independent. Successful Coolify API authentication alone does not permit
agents to publish secrets or restart unrelated resources. No physical host
reboot is offered. See [exact endpoint and scope contract](../../services/hands/infrastructure/coolify/README.md), [deployment](../operations/deployment.md) and [configuration](../operations/configuration.md).

SigNoz logs/traces and Coolify deployment/container logs are different views.
Observability data and queued deployment responses are not evidence of complete
consumer acceptance. Do not expose plaintext secrets through logs or tool-call audit.

## Coolify workflow skill

The Coolify Hand publishes its Briareus-specific
`coolify-deployment-workflow` Skill from its own source. It documents account
selection, scoped permissions, log privacy, safe variable handling and explicit
authorization of individual deploy/restart operations. Clients without Skills
support can read the same local guidance using `read_project_workflow`.

Generic Docker Compose and deployment methodology is distributed by the
independent AI Agent Workflow marketplace. Neither Coolify MCP startup nor
its Docker build downloads those universal documents.

## SigNoz deployment

Use the [SigNoz Hand](../../services/hands/observability/signoz/README.md)
and its canonical service-owned Compose entrypoint. It serves the existing
`/observability/signoz/mcp` routes through Gateway using owner-managed accounts.
Keep only one active resource owning the private `signoz-mcp-hand` alias.
Verify the saved branch, base directory, Compose path, private network and
authenticated calls after changing a deployment. Check OTLP delivery and
audit persistence independently of MCP availability.

## Grafana

The [Grafana Hand](../../services/hands/observability/grafana/README.md) provides dashboard and datasource inspection, PromQL/LogQL, alert-rule reads and native dashboard/folder, annotation and snapshot operations. The Rust upstream port is incomplete. Administrator policy controls the published catalog and invocation admission by category, individual exclusion and write permission; see the linked Hand contract. The Grafana Hand owns policy in the existing node PostgreSQL; see the linked current policy and configuration contract.

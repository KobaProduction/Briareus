# Briareus V1 Control Panel API

Panel API, account configuration and encrypted integration credentials. PostgreSQL schema is managed by packaged Alembic revisions.

Gateway is the sole OIDC authority. API has no OIDC configuration, verifier, provider token exchange or provisioning credential. It uses the authenticated private Gateway identity contract and checks node, role and expiry before protected operations. Its source image includes only the provider-neutral identity contract. GitHub App authentication for selected integrations remains a separate provider-specific responsibility.

External clients can supply an access bearer; Gateway converts browser session context into a private ticket. API WebSockets receive a verified bearer/ticket from Gateway and preserve the `briareus.v1` protocol. Machine-only internal routes use `BRIAREUS_SERVICE_TOKEN`. Start Gateway before API. See [OIDC](../../../docs/oidc.md).

Deploy this owner with its service-owned generic or generated Coolify Compose on the common node network. Preserve the existing PostgreSQL data and encryption key.

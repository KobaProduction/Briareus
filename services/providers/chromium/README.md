# Provider / Chromium

This owner is a private, isolated preflight for the Chromium split out of
Dependencies. It reuses the tracked Docker build under
`services/dependencies/chromium`. Do not remove the legacy service or change
Playwright endpoints in this phase.

Keep one Coolify application per local destination. Configure the repository
`v1`, base directory `/services/providers/chromium`, generated Compose
`/docker-compose.coolify.yaml`, and the repository checkout needed for the
relative Docker build context. Watch `services/providers/chromium/**` and
`services/dependencies/chromium/**`. Verify the resolved build context and
private network on each destination before deploying. Leave domains and
published ports empty.

Provide `DEPLOYMENT_ENVIRONMENT`, the existing site-scoped secret reference for
`BROWSER_CONTROL_TOKEN` (never copy a value), and independently confirmed
`CHROMIUM_CPU_LIMIT`, `CHROMIUM_MEMORY_LIMIT`, `CHROMIUM_PIDS_LIMIT`, and
`CHROMIUM_SHM_SIZE`. The external network, browser profile, transfers, and
workspace volumes named in Compose must be dedicated new resources in that
destination. Do not mount live Playwright storage for preflight.

The only planned ingress is on the isolated private network:
`chromium-provider-<deployment-environment>` on 9222 (CDP) and 9001 (control).
Before a later consumer cutover, independently verify private scope, drain
in-flight sessions/transfers, preserve the known-good provider and profile with
one writer, and prepare rollback to both old URLs together.

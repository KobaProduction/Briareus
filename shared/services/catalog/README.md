# MCP identity and onboarding

Gateway and Control Panel read the live Valkey inventory and require the matching environment, lease and readiness probe. A new Hand declares its own validated `ServiceIdentity` and uses `DiscoveryRegistry` to announce, renew and withdraw its lease. It does not edit a centralized list, require another Hand's image, or obtain authorization from discovery. Never register another owner's ID.

## Trusted private routes

Gateway and Panel API reserve pre-discovery identities for old clients and private administration. Leave this compatibility set frozen. It is never consulted by the Hands themselves. The live inventory comes from Valkey. Unregistered services disappear after the lease expires and the next snapshot refreshes. Invalid inventory data is ignored per entry. Transport or protocol failures deny access.

New Hands can serve authenticated MCP traffic through discovery alone. To grant a new trusted endpoint access to private management calls, set the optional `BRIAREUS_TRUSTED_ROUTES_JSON` in Gateway and Control Panel API to a reviewed JSON array of `{"id","name","group"}` objects. For example, `[{"id":"fixture-cloud","name":"Fixture","group":"svc"}]` reserves that identity. Only grant this to an operator-controlled private origin. Apply the environment by recreating those containers with the same image. An ordinary process restart does not replace Docker environment variables. No image rebuild is required. Invalid, duplicate or retired trust settings fail startup. Keep the prior settings to roll back. Never derive private admission from a lease alone.

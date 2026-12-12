# Shared MCP tool permissions

`briareus-tool-permissions` is a small, transport-independent decision kernel
for independently owned MCP Hands. Its typed `deny / ask / allow` values
and `ToolAccess` separate **discovery** from **invocation**:

- Enabling a module publishes its tools, including denied or Ask-mode writes.
- Tool exclusions and missing dependencies prevent execution without hiding
  individual tools from the enabled module.
- `Allow` executes, `Ask` delegates to the owner's supported consent path,
  and `Deny` refuses. Re-evaluate the **current** policy at every invocation.

The owning Hand classifies tools, provides current policy and dependencies,
handles consent and provider RBAC, and retains its own persistence. There is
no global permissions service, account store, shared runtime grant, new
configuration secret, or mandatory Control Panel dependency.

A user-turn inline approval for an agent's current chat and bounded work window
is separate from a Hand's invocation permission. Shared tool admission must
never interpret chat prose as a policy change. Grafana is the first consumer;
other Hands may opt in to this kernel without inheriting Grafana prompts.

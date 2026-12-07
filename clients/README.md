# Optional browser clients

Browser-only companions are kept outside the server-owned `services/`
deployment directories. They do not define new MCP services or modify
server-side deployment Watch Paths.

- [Briareus Chrome Groups](chrome-groups/README.md) — a separate,
  explicitly installed Chrome extension for listing local Playwright tab
  groups and safely ungrouping enrolled orphaned groups without closing
  tabs. It does not replace the official Playwright Extension or provide
  a remote MCP group inventory.

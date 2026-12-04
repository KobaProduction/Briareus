# Briareus V1 Ghidra

Briareus-owned adapter exposing the native tool vocabulary of the same
Analyzer-G router at `http://analysis-g-mcp-hand:8000/native/mcp`.
The engine remains external Java Ghidra, built separately from its pinned
repository. The migration candidate removes the separate Python MCP Bridge;
this adapter does not own worker assignments or open projects independently.
It exposes only the native endpoints already supported by Analyzer-G, not
an unrestricted direct connection to Java. Full tool parity and coordinated
cutover acceptance remain required before deployment. Accounts and authority come from the private Control Panel API; this service does not access the panel database directly.

Deploy this owner with `docker-compose.yaml` or the generated
`docker-compose.coolify.yaml`. Use the common environment Destination/network.

The Dockerfile installs this directory's frozen dependency lock and copies its
owned source plus explicitly consumed shared capability packages. The
Dockerfile-specific ignore file excludes all other repository content.

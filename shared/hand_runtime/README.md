# Briareus hand runtime

This leaf owns the `briareus_hand_runtime` module.

Consumers are the remaining Python MCP owners (Server, Playwright, analysis-g, Ghidra, radare2 and Serena where their Python runtimes are selected). Native provider Hands use the Rust shared hand-core and mcp-runtime instead.

Its deployment watch is `shared/hand_runtime/**`. Category directories are not
source packages or broad deployment watches. Service configuration fields live
with their service/capability; dependencies contain no imports from this module.

# Ghidra Hand validation

Run `cargo test --locked --manifest-path services/hands/ghidra/Cargo.toml`
for the native project, routing, fence, job, script and transfer fixtures.
The full two-Hand Java acceptance lives in
[Analyzer-G tests](../../analysis-g/tests/README.md); both private MCP
endpoints must be separate, and Ghidra alone owns the disposable engine
and storage. Never use live project roots for the fixture.

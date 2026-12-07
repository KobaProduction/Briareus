# Canonical service catalog — native Rust

The single source of built-in MCP identities and public route metadata is
[`src/briareus_service_catalog/catalog.json`](src/briareus_service_catalog/catalog.json).
The Rust crate validates it with `ServiceIdentity` and exposes `builtin_services()`
to Gateway, Control Panel and native Hands. No Python catalog or separate
catalog server remains. Keep canonical identities and reserved-group checks in
the native Rust contracts; this library is not a deployment owner.

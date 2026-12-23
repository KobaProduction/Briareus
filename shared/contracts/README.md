# Shared native contracts

This directory groups shared native Rust contracts. It is not an importable
package or independent deployment resource. The service-owned
[Grafana policy contract](../../contracts/grafana/README.md) and
[Skills Manager wire contract](../../contracts/skills/README.md) live separately.
Legacy Python models and policy/transport wrappers have been retired;
actual authorization, audit and session contracts belong to their Rust owners.
See [build inputs and Watch Paths](../../docs/operations/build-and-watch-paths.md).

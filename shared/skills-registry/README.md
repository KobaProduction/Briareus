# Skills Manager current-content registry

The Hand-owned SQLx library stores one active, immutable-in-flight GitHub
content tree per source in `skills_manager.skill_sources`. Columns hold
source ID, generation, current digest, normalized metadata and current
`snapshot_json`. Historical revisions, local drafts, edit grants and archive
exports are not persisted or exposed. A GitHub refresh performs a validated
atomic replacement with a generation check; reading uses the stored content,
not a GitHub request. The digest only rejects stale multi-chunk reads.

The import boundary is split by responsibility under `src/import/`: `github.rs`
uses the fixed public GitHub SHA/archive endpoints with bounded no-proxy,
no-redirect responses; `archive.rs` accepts one-root regular tar entries in
memory without extracting files; `frontmatter.rs` bounds YAML and rejects
aliases, anchors, tags and invalid skill identity; `package.rs` validates
consistent local-plugin manifests, exact file-tree paths and shared global
skill/content budgets. Neither an archive path nor imported markdown is
executed or treated as authority. Only a fully validated snapshot may reach
the existing atomic owner-store replacement flow.

`skill_webhook_configs` retains signed webhook configuration (write-only
secret), while `skill_webhook_deliveries` is a bounded technical delivery
retry queue, not a user-facing action history. `skill_poll_configs` persists
per-source reconciliation interval and latest result. A polling failure does
not overwrite the previously valid content.

Schema `0002_current` is initialized directly for new databases. PostgreSQL
`0001_registry` receives a one-way transactional cleanup: retained current
GitHub contents are copied into source rows; old revision and delegation
tables are dropped. See the [owner procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover).

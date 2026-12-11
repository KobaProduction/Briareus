# Skills Manager registry

Hand-owned PostgreSQL domain and persistence for imported GitHub libraries.
The Control Panel is an optional authenticated client; MCP reads require no
Control Panel connection or GitHub request. The schema and digest identifiers
remain compatible with the legacy registry transfer (migration 0006).

A GitHub source has **one current, fully validated active snapshot**. On a new
commit, Skills Manager replaces that snapshot transactionally; superseded
imported versions and legacy drafts are removed during a successful sync.
The SHA-256 digest and generation are concurrency/integrity tokens, **not**
an editable history, publication workflow, or user-facing version catalog.
GitHub remains the sole source of historical versions and authoring.

A per-source owner-local schedule (default 60 minutes) checks the selected
GitHub branch even when a webhook delivery is missed. `skill_poll_configs`
keeps only the interval, next due time and latest check status; it is not an
action log. The signed webhook inbox remains a bounded technical retry queue
for delivery idempotency, not a publication history. Both update mechanisms
operate independently of the Control Panel. Agents can only read the active
snapshot; no editing, export, delegated permissions or publish APIs are exposed.

See the [Skills Manager owner contract](../../services/hands/skills-manager/README.md)
and [registry cutover](../../services/hands/skills-manager/README.md#existing-registry-cutover).

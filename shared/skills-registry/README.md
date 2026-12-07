# Skills Manager registry

Hand-owned domain and persistence library, extracted from the former Control
Panel registry. Its only production consumer is Skills Manager. Control Panel
uses the library as a dev-dependency for an independent HTTP fixture and
legacy database transfer tests, never for runtime storage or domain operations.

The immutable snapshot format and revision identifiers remain compatible
with Control Panel migration 0006. The owner uses the existing PostgreSQL connection settings with a fixed
`skills_manager` schema and an atomic first-start transfer. It authenticates
its private management router independently of the panel. See the [owner cutover procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover).
The separate Cargo lock supports reproducible native domain tests.

The owner also builds bounded local skill-only ZIP exports from active
approved snapshots, with generation checks, explicit private-content consent
and original file SHA-256 verification. Export has no publication side effect.

Delegated writes use the same domain store, snapshot validation and source
generation CAS as operator writes. The additive owner-local delegation table
and commit-time permission/audit transaction are described by the
[Hand's delegation contract](../../services/hands/skills-manager/README.md#delegated-administration-591).

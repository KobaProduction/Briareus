# Skills Manager registry

Hand-owned domain and persistence library, extracted from the former Control
Panel registry. Its only production consumer is Skills Manager. Control Panel
uses the library as a dev-dependency for an independent HTTP fixture and
legacy database transfer tests, never for runtime storage or domain operations.

The immutable snapshot format and revision identifiers remain compatible
with Control Panel migration 0006. The owner provisions its own database,
initializes or transfers explicitly, and authenticates its private management
router. See the [owner cutover procedure](../../services/hands/skills-manager/README.md#existing-registry-cutover).
The separate Cargo lock supports reproducible native domain tests.

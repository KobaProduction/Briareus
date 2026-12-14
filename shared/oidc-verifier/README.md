# Shared Rust external OIDC resource verifier

`briareus-oidc-verifier-rs` verifies externally issued asymmetric JWT access
tokens or (when explicitly configured) opaque access tokens through RFC 7662
introspection. It enforces exact issuer/audience, required node role and
client identity, timestamps, signatures/JWKS in JWT mode and active status
in introspection mode. Concurrent misses for one token share a bounded
issuer exchange; successful principals retain the existing 30-second TTL and
absolute expiry check. Failed exchanges do not populate the principal cache.
Keys/metadata and opaque-token principal caches are
bounded, short-lived; opaque-token cache identifiers are SHA-256 digests.
It never issues tokens, stores refresh tokens or owns user accounts.

Principal admission now lives in `src/principal.rs`: an explicit sequence checks
exact issuer, nonmixed audience, `exp`/`iat`/`nbf`, `sub`, client ID/`azp`,
scoped node-role grants and optional profile labels **after** JWT signature
verification or active RFC 7662 introspection. Claim values do not become
provider authority. `KeyRefresh` differentiates ordinary cached JWKS reads from
a forced read after an unknown key ID; unknown outcomes do not authorize a
fallback to another issuer. Introspection cache keys are typed SHA-256 token
fingerprints (never bearers); one token shares a bounded in-flight exchange,
and cached principals remain subject to absolute expiration on readback.

The configured asymmetric allowlist matches Python: RS256, RS384, RS512,
ES256, ES384, ES512 and EdDSA (Ed25519). The existing JWT SDK verifies six
algorithms; ES512 uses AWS-LC P-521/SHA-512 verification with fixed-width
JOSE coordinates and signatures. All access
token modes share issuer, audience, timestamp, client and node-role checks.
Synthetic issuers provide independent signatures, key-policy denials and
JWKS rotation tests. This is a shared library, not a deployment.

Introspection uses the RDC-compatible ZITADEL application key JSON and a fresh
RS256 RFC 7523 client assertion, valid for 60 seconds. The machine key is
independent of user access tokens. The introspection endpoint must share the
issuer origin; redirects and Basic-auth fallback are disabled.

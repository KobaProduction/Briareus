# Briareus cache

This leaf owns the `briareus_cache` module.

Consumers: control-panel-api, gateway, github, gitlab, web, server, analysis, ghidra, observability.

Its deployment watch is `shared/cache/**`. Category directories are not
source packages or broad deployment watches. Service configuration fields live
with their service/capability; dependencies contain no imports from this module.

## Native read-side

The native `briareus-cache` crate shares the existing private Valkey
namespace and JSON wire representation with the Python cache owner. Server
reads `<namespace>:system:runtime:terminal` for every process admission;
there is no stale in-process policy cache. Misses, malformed JSON and
transport errors fall back to the existing Control Panel API. The Panel owns
policy writes and TTLs, so Server does not redundantly rewrite policy values
after reading them. The existing typed-policy default on validation/API
failure remains unchanged.

The native reader reuses an authenticated connection, but reads the current
value on every admission. Connection acquisition and I/O share the existing
connect-plus-socket deadline. Failed or cancelled exchanges discard the socket;
transport errors retain the existing failure backoff. Separate Valkey
credentials and bounded RESP replies remain mandatory. This is a library,
not another deployed cache or authorization service.

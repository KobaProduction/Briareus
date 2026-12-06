# Briareus cache

This leaf owns the native `briareus-cache` crate used by Server and the
retained Python `briareus_cache` module for compatibility tests. Follow
[shared dependency and Watch Path ownership](../../docs/operations/build-and-watch-paths.md);
this library has no independent deployment watch.

## Native read-side

The native `briareus-cache` crate shares the existing private Valkey
namespace and JSON wire representation with the retained Python compatibility module. Server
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

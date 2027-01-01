# Ghidra Control Panel: direct REST and native cache ownership

The Control Panel uses the authenticated `/internal/ghidra/v1/` HTTP owner
routes on Ghidra Hand. It does not open MCP sessions or submit panel reads to
agent tool-call queues. Only the Hand talks to the Java provider, and native
mutations retain the same project leases, durable journal and generation checks
as agent operations.

## Reads

- `GET projects` is a short-lived, in-memory read-through projection of the
  configured Ghidra project root, not a replicated project database. `?refresh=true`
  bypasses the ten-second cache. Project lifecycle events invalidate the cache
  synchronously. An in-flight scan whose revision changed is discarded.
- `POST project`, `POST project-session`, `POST project-statistics`, and
  `POST editor/read` use bounded selectors and generation-scoped caches. Cache
  keys include project, program and session generation. Read misses use a
  non-queuing native lease; a busy worker produces an unavailable/pending
  response. The editor can return HTTP 503 when the uncached data requires a
  busy worker. The project view returns `refreshing` and `programs_refreshing`
  during a cold load. A subsequent `analysis.project.contents` event updates
  the selected folder. The editor sends the current `session_generation` and
  the observed `file_id` where the native operation provides one.
- The Hand's optional Valkey cache is ephemeral, bounded and TTL-controlled;
  it is not an authoritative database. The native Ghidra project remains the
  source of truth. Closing, reopening, mutating or replacing a worker generation
  invalidates relevant cached views. The Panel's legacy overview snapshot is
  only a dashboard compatibility projection. Normal panel list reads go to
  the Hand even before the first dashboard refresh.

## Invalidation and delivery

- The first request schedules one transient statistics task for the live
  project generation. Concurrent readers share its ID and immutable result.
  The authenticated management stream sends `analysis.statistics.task` with
  project ID, session generation, task ID, revision, state, completed module
  count (`processed`), manifest size (`total_modules`, when available) and
  `functions_scanned`. Partial pages advance progress without publishing
  incomplete coverage. The HTTP response includes the same task state so reconnects
  do not rely on replay. The panel ignores progress for another generation.
- States are queued, waiting, running, completed, failed and cancelled.
  The internal authenticated provider route `POST /worker/statistics`
  partitions one sorted manifest between up to two read-only cursors.
  Each page checks the project marker and pins its lifetime through the read.
  Closed files use independent read-only handles outside the command queue.
  Open files are reported as busy and revisited under the normal live session
  lease after the closed-file projection has been published. A provider without
  the route (HTTP 404 on manifest creation) uses the existing serialized scan.
  Release wakes a waiting task without an agent command or an HTTP poll. A separate
  `analysis.statistics.changed` event carries paths ready for reading.
  Coalescing preserves phase changes and combines progress within a phase.
  A locked native file can yield a partial snapshot and a bounded retry.
- After 90 seconds without readers, edits accumulate until the next request.
  Five minutes without readers retires the cache on the next sweep. A running
  task is kept while it continues to deliver pages within that window.
  A new read after five minutes requests a complete reconciliation. Session
  changes and closure retire the projection, recent deltas and cached views.
  The task is disposable and never stored in the native mutation journal.
- View entries expire after 300 seconds. A generation or revision change
  rejects late responses immediately and schedules Valkey UNLINK. A failed
  cache write uses bounded process memory. No tree, function or history tables
  are required. The cache holds at most 2,048 entries, 96 MiB overall and
  12 MiB per entry per Hand process.
- Project contents and job events carry only a project ID. The owner sends
  catalog invalidations without project data. The API validates the message
  types and forwards scoped changes over the authenticated management channel.
  Subscription recovery or buffer overflow triggers a full reconciliation.
  Missed events never authorize a write.

## Commands and forced recovery

- `POST commands/{action}` and `POST native-commands/{action}` accept only
  explicit allowlisted actions. They share domain-level admission, journaling
  and native project ownership with agent operations, but not MCP transport.
- Ordinary supervisor restart first verifies a project save and requires an
  available worker slot. Emergency recovery requires explicit confirmation of
  discarded unsaved state, a matching assignment token and a durable pending
  native operation.
- A busy emergency recovery disables new routing, cancels waiting requests,
  preserves the interrupted operation in the durable fence, and uses the
  supervisor to prove a new JVM PID and idle readback. The response is
  `pending=true, recovered=false` until the old session releases its lock;
  background reconciliation then clears the old assignment and refreshes the
  native catalog. No interrupted native call is replayed.
- If supervisor confirmation fails, the worker stays disabled and is
  quarantined once the in-flight call releases its lock. An operator must
  resolve the uncertain outcome; the panel must never treat an HTTP timeout
  or command dispatch as proof of successful recovery.

The REST routes are private and must be protected by the same service-token
boundary as other Ghidra Hand owner routes. No arbitrary native URL or MCP
method can be forwarded through these endpoints.

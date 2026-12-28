# Hand-owned scheduler

A Hand opts in by opening its own queue and starting a Tokio worker. No scheduler
daemon or central jobs schema is required. The Panel is optional. Only the Hand
creates jobs, owns policy and performs external work.

| Hand | PostgreSQL schema | Concurrent jobs | Operations |
| --- | --- | ---: | --- |
| Playwright | `playwright_hand` | 4 | Site cookies, idle tabs, idle external connections |
| Ghidra | `ghidra` | 1 | Save and close a confirmed, unused project |
| Serena | `serena` | 1 | Stop an idle project process |

## Storage and recovery

Startup uses the existing `POSTGRES_*` settings and creates
`scheduled_jobs` and `scheduled_job_runs` in the owner's schema. The scheduler
pool uses at most three connections per process. Schema selection is fixed in
`src/db.rs`. Deployments require PostgreSQL. Standalone fixtures without a
deployment environment or database password can use the original in-memory
cleanup logic. The first rollout cannot recover timers held only in the old
process's memory.

A short PostgreSQL transaction serializes decisions within a Hand, locks the
job row, checks concurrency and creates an attempt. A worker renews its 60 s
lease every 20 s. Completion must match the lease token, revision and expiry.
External work runs outside the transaction. A worker can retry an expired
attempt. Handlers must tolerate duplicate attempts or persist an effect
checkpoint before work that would be unsafe to repeat.
Overdue jobs run on recovery. A recurring job computes the next UTC cron or
interval deadline after completion, without replaying every missed occurrence.
Retry delays back off. Exhausting attempts ends that occurrence of a recurring
job. The next occurrence remains scheduled. The queue retains up to 100 finished runs per job
after normal completion.

Idle timers include the process instance and resource generation. The owner
renews a 90 s scope lease every 25 s while there is work. If it disappears,
peers suspend local timers instead of executing them against their own sessions.
The original process can resume its timers after a database outage. A restarted
process gets a different UUID and arms its own resources on activity. Suspended
timers can be cancelled in the Panel. An explicit cancellation is independent
of a custom timeout. A queued manual request stays manual through deferrals
and retries. A busy resource costs no attempt and does not erase earlier
failures. After six confirmed failures, an idle job returns to automatic
cleanup with a five-minute delay. A replaced resource invalidates the request.

Ghidra reserves a project against new managed work while saving and closing.
An active or unconfirmed job on either end of a copy prevents the reservation.
If the native outcome is unknown, the job fails with `native_outcome_unknown`
and requires operator inspection before another attempt.

During Playwright profile reset a separate transaction reserves the cookie
schedule and holds the affected rows until profile recreation succeeds. A
failed reset rolls back pending cancellations. Each cookie timer also checks
the UUID in `.briareus-scheduler-profile` inside the Chromium profile directory.
A missing or replaced marker invalidates the old timer even if the process
crashed between directory recreation and commit.

Before sending the first cookie deletion, Playwright records a pending effect
in PostgreSQL. Once Chromium confirms every deletion, the worker checkpoints
the reload phase. A retry then only reloads tabs, preserving any new login.
If the worker loses confirmation or its lease while deletion is pending, the
job fails with `effect_unconfirmed`. Check the current login before requesting
another run. Editing the schedule starts a new occurrence.

After a commit, local workers are notified immediately. Valkey uses the existing
`VALKEY_*` settings and deployment environment. It caches the nearest deadline
for 300 s and broadcasts invalidations. Only a timestamp, instance UUID or
change marker crosses this boundary. PostgreSQL decides whether a job is due.
An empty queue waits for notification. Startup and Valkey reconnection reread
PostgreSQL. The publisher records a heartbeat in Valkey. Peers reconcile when
a publisher disappears between commit and publication. Pub/Sub remains
best effort. Cache entries and heartbeats never grant a job lease.

With `VALKEY_URL` configured, a writer needs a publisher heartbeat less than
45 seconds old to add a shared deadline, edit a schedule or request a run.
If registration fails, the writer rejects that change before committing it.
Cancellation, local idle updates and recovery of committed work can continue.

Playwright rereads the PostgreSQL session policy before releasing a session.
After a failed policy write or publication, one repair task reconciles the
latest revision with backoff. It sleeps when there is no repair to perform.

## Operator controls

The Panel reads authenticated Hand snapshots through `/admin/api/scheduler`
and subscribes to `scheduler.jobs`. Each owner lists at most 2,000 rows, with
active deadlines first. History and commands use the owner and job UUID.
Commands require the current revision. A stale revision or running job
rejects the change. Session release follows the browser lease policy. A
cancelled idle timer may be armed again by new activity. If the Panel loses
confirmation of a command, check its history before sending it again.

## Verification

The `scheduler-contracts` job in the [Playwright workflow](../../.github/workflows/playwright.yaml)
defines a disposable loopback PostgreSQL database named
`briareus_scheduler_test` and an isolated Valkey instance. With that environment
set, run from this directory:

```sh
cargo test --locked -- --include-ignored --test-threads=1 --skip valkey_reconnect_reads_committed_work
```

For the separate reconnect check, use a dedicated disposable Valkey instance.
Run `BRIAREUS_TEST_VALKEY_RESTART=1 cargo test --locked valkey_reconnect_reads_committed_work -- --ignored`
and restart that instance after the first scheduler subscription. The test
writes a due job during the outage and checks recovery without a publisher.

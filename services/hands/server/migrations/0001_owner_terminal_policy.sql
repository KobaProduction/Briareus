-- One-time, idempotent server-policy transfer from legacy Panel data.
-- Execute while the old Panel writer remains unchanged and before deploying
-- the Server Hand which reads server_hand.terminal_policy exclusively.
BEGIN;
SELECT pg_advisory_xact_lock(1831647271, 736006);
CREATE SCHEMA IF NOT EXISTS server_hand;
CREATE TABLE IF NOT EXISTS server_hand.terminal_policy (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  revision BIGINT NOT NULL CHECK (revision > 0),
  max_concurrent_processes INTEGER NOT NULL CHECK (max_concurrent_processes BETWEEN 1 AND 256),
  max_exec_timeout_seconds INTEGER NOT NULL CHECK (max_exec_timeout_seconds BETWEEN 1 AND 86400),
  max_job_runtime_seconds INTEGER NOT NULL CHECK (max_job_runtime_seconds BETWEEN 1 AND 604800)
);
INSERT INTO server_hand.terminal_policy
  (id,revision,max_concurrent_processes,max_exec_timeout_seconds,max_job_runtime_seconds)
SELECT 1,1,terminal_max_concurrent_processes,terminal_max_exec_timeout_seconds,
       terminal_max_job_runtime_seconds
FROM public.runtime_settings WHERE id=1
ON CONFLICT (id) DO NOTHING;
DO $check$
BEGIN
 IF (SELECT count(*) FROM server_hand.terminal_policy) <> 1
    OR (SELECT count(*) FROM public.runtime_settings WHERE id=1) <> 1
    OR NOT EXISTS (
      SELECT 1 FROM server_hand.terminal_policy own
      JOIN public.runtime_settings old ON own.id = old.id
      WHERE own.id = 1
        AND own.max_concurrent_processes = old.terminal_max_concurrent_processes
        AND own.max_exec_timeout_seconds = old.terminal_max_exec_timeout_seconds
        AND own.max_job_runtime_seconds = old.terminal_max_job_runtime_seconds
    ) THEN
    RAISE EXCEPTION 'Server owner policy transfer mismatch; no change committed';
 END IF;
END $check$;
COMMIT;

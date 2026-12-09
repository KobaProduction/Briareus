-- Idempotent one-time transfer of effective external browser settings into
-- the already-owned, revisioned playwright_hand.configuration record.
-- Preserves the separately configured named-session endpoint, session rights,
-- session prompts, and legacy Panel ciphertext.
-- Execute before the Playwright/Panel cutover; old Panel remains the writer
-- until that coordinated release. This migration prints no secrets.
BEGIN;
SELECT pg_advisory_xact_lock(1831647271, 736005);
DO $check$
BEGIN
 IF (SELECT count(*) FROM public.browser_runtime_settings WHERE id=1) <> 1
    OR (SELECT count(*) FROM playwright_hand.configuration WHERE id=1) <> 1 THEN
    RAISE EXCEPTION 'Source or Playwright owner policy missing';
 END IF;
END $check$;
WITH source AS (
  SELECT external_enabled,external_mcp_url,call_timeout_seconds,
         auto_disconnect_enabled,idle_timeout_seconds,profile_dir_name,
         (length(encrypted_extension_token) > 0) AS extension_token_configured
  FROM public.browser_runtime_settings WHERE id=1
)
UPDATE playwright_hand.configuration own
SET revision = own.revision + 1,
    payload = jsonb_set(
      jsonb_set(own.payload::jsonb,
        '{external_runtime_policy}',
        jsonb_build_object(
          'external_enabled',source.external_enabled,
          'external_mcp_url',source.external_mcp_url,
          'call_timeout_seconds',source.call_timeout_seconds,
          'auto_disconnect_enabled',source.auto_disconnect_enabled,
          'idle_timeout_seconds',source.idle_timeout_seconds,
          'profile_dir_name',source.profile_dir_name,
          'extension_token_configured',source.extension_token_configured
        ),true),
      '{revision}',to_jsonb(own.revision+1),true)::text
FROM source
WHERE own.id=1 AND NOT (own.payload::jsonb ? 'external_runtime_policy');
DO $check$
BEGIN
 IF NOT EXISTS (
 SELECT 1 FROM playwright_hand.configuration own
 JOIN public.browser_runtime_settings old ON old.id=own.id
 WHERE own.id=1
 AND (own.payload::jsonb ->> 'revision')::integer = own.revision
 AND (own.payload::jsonb -> 'external_runtime_policy') = jsonb_build_object(
   'external_enabled',old.external_enabled,
   'external_mcp_url',old.external_mcp_url,
   'call_timeout_seconds',old.call_timeout_seconds,
   'auto_disconnect_enabled',old.auto_disconnect_enabled,
   'idle_timeout_seconds',old.idle_timeout_seconds,
   'profile_dir_name',old.profile_dir_name,
   'extension_token_configured',(length(old.encrypted_extension_token)>0))
 ) THEN
   RAISE EXCEPTION 'Playwright owner policy transfer mismatch; no change committed';
 END IF;
END $check$;
COMMIT;

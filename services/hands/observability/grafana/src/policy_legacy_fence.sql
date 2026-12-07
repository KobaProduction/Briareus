-- The original policy is retained in the Grafana-owned recovery snapshot.
-- The old public row has been neutralized. Never reopen the legacy writer
-- while the Grafana-owned authority is active.
CREATE FUNCTION grafana_hand.reject_legacy_write() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION USING ERRCODE = '55000',
        MESSAGE = 'Grafana tool policy has moved to Grafana Hand';
END;
$$;
CREATE TRIGGER grafana_policy_moved
BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON public.grafana_runtime_settings
FOR EACH STATEMENT EXECUTE FUNCTION grafana_hand.reject_legacy_write();

-- Retain historical public tables for rollback evidence; stop old writers.
-- The owner schema and these fences commit with the verified transfer.
CREATE FUNCTION skills_manager.reject_legacy_write() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
    RAISE EXCEPTION USING ERRCODE = '55000',
        MESSAGE = 'Skills registry has moved to Skills Manager';
END;
$$;
CREATE TRIGGER skills_registry_moved
BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON public.skill_sources
FOR EACH STATEMENT EXECUTE FUNCTION skills_manager.reject_legacy_write();
CREATE TRIGGER skills_registry_moved
BEFORE INSERT OR UPDATE OR DELETE OR TRUNCATE ON public.skill_revisions
FOR EACH STATEMENT EXECUTE FUNCTION skills_manager.reject_legacy_write();

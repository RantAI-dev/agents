-- 0055 created prism_current_version without granting EXECUTE to the app role, and 0005
-- revoked the PUBLIC default for functions rantai_migrator creates. Every prism list and
-- detail read as rantai_app therefore failed with permission denied on a fresh database.
GRANT EXECUTE ON FUNCTION prism_current_version(UUID, UUID) TO rantai_app;

ALTER TABLE github_accounts ADD COLUMN commit_name TEXT;
ALTER TABLE github_accounts ADD COLUMN commit_email TEXT;
ALTER TABLE gitlab_accounts ADD COLUMN commit_name TEXT;
ALTER TABLE gitlab_accounts ADD COLUMN commit_email TEXT;
-- Preserve the previously configured provider-wide identity on existing accounts.
-- New accounts start in automatic mode; no ongoing provider fallback is applied.
UPDATE github_accounts SET commit_name=(SELECT commit_name FROM github_runtime_settings WHERE id=1), commit_email=(SELECT commit_email FROM github_runtime_settings WHERE id=1);
UPDATE gitlab_accounts SET commit_name=(SELECT commit_name FROM gitlab_runtime_settings WHERE id=1), commit_email=(SELECT commit_email FROM gitlab_runtime_settings WHERE id=1);

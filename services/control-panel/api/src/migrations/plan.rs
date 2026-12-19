use anyhow::{Result, anyhow, ensure};

use super::schema::{
    ACCOUNT_IDENTITY, ANALYZER_R, AUDIT_HEAD, BASELINE, COMPAT_HEAD, HEAD, MARKER, NO_MCP_TIMEOUT,
    PREVIOUS_HEAD, PREVIOUS_MARKER, PROVIDER_COMMIT_IDENTITY, SIGNOZ_POLICY, SKILLS_REGISTRY,
};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum DatabaseOrigin {
    Fresh,
    Existing,
    Adopt,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum MigrationRevision {
    Baseline,
    NoMcpTimeout,
    AnalyzerR,
    ProviderCommitIdentity,
    AccountIdentity,
    SkillsRegistry,
    SignozPolicy,
    AuditHead,
    CompatHead,
    Head,
}

pub(super) struct MigrationPlan {
    pub(super) origin: DatabaseOrigin,
    pub(super) revision: MigrationRevision,
}

impl MigrationPlan {
    pub(super) fn resolve(origin: DatabaseOrigin, versions: &[String]) -> Result<Self> {
        let revision = match origin {
            DatabaseOrigin::Fresh => fresh_revision(versions)?,
            DatabaseOrigin::Adopt => adopted_revision(versions)?,
            DatabaseOrigin::Existing => existing_revision(versions)?,
        };
        Ok(Self { origin, revision })
    }
}

pub(super) fn classify(tables: &[String]) -> Result<DatabaseOrigin> {
    let native = tables.iter().any(|table| table == MARKER);
    let predecessor = tables.iter().any(|table| table == PREVIOUS_MARKER);
    match (native, predecessor) {
        (true, false) => Ok(DatabaseOrigin::Existing),
        (false, true) => Ok(DatabaseOrigin::Adopt),
        (false, false) if tables.is_empty() => Ok(DatabaseOrigin::Fresh),
        _ => Err(anyhow!(
            "unversioned or ambiguous Control Panel schema; explicit recovery required"
        )),
    }
}

fn fresh_revision(versions: &[String]) -> Result<MigrationRevision> {
    ensure!(
        versions.is_empty(),
        "fresh schema unexpectedly has a version marker"
    );
    Ok(MigrationRevision::Baseline)
}

fn adopted_revision(versions: &[String]) -> Result<MigrationRevision> {
    require_version(versions, PREVIOUS_HEAD)?;
    Ok(MigrationRevision::Baseline)
}

fn existing_revision(versions: &[String]) -> Result<MigrationRevision> {
    let [version] = versions else {
        return Err(anyhow!("unsupported Control Panel schema version"));
    };
    revision_for(version)
}

fn require_version(versions: &[String], expected: &str) -> Result<()> {
    ensure!(
        versions.len() == 1 && versions[0] == expected,
        "unsupported Control Panel schema version; baseline adoption requires the fully migrated predecessor"
    );
    Ok(())
}

fn revision_for(version: &str) -> Result<MigrationRevision> {
    match version {
        BASELINE => Ok(MigrationRevision::Baseline),
        NO_MCP_TIMEOUT => Ok(MigrationRevision::NoMcpTimeout),
        ANALYZER_R => Ok(MigrationRevision::AnalyzerR),
        PROVIDER_COMMIT_IDENTITY => Ok(MigrationRevision::ProviderCommitIdentity),
        ACCOUNT_IDENTITY => Ok(MigrationRevision::AccountIdentity),
        SKILLS_REGISTRY => Ok(MigrationRevision::SkillsRegistry),
        SIGNOZ_POLICY => Ok(MigrationRevision::SignozPolicy),
        AUDIT_HEAD => Ok(MigrationRevision::AuditHead),
        COMPAT_HEAD => Ok(MigrationRevision::CompatHead),
        HEAD => Ok(MigrationRevision::Head),
        _ => Err(anyhow!("unsupported Control Panel schema version")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rows(values: &[&str]) -> Vec<String> {
        values.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn fresh_database_starts_at_baseline() {
        let plan = MigrationPlan::resolve(DatabaseOrigin::Fresh, &[]).unwrap();
        assert_eq!(plan.revision, MigrationRevision::Baseline);
    }

    #[test]
    fn predecessor_adoption_requires_exact_head() {
        assert!(MigrationPlan::resolve(DatabaseOrigin::Adopt, &rows(&[PREVIOUS_HEAD])).is_ok());
        assert!(MigrationPlan::resolve(DatabaseOrigin::Adopt, &rows(&[BASELINE])).is_err());
    }

    #[test]
    fn existing_revisions_are_explicit() {
        let plan = MigrationPlan::resolve(DatabaseOrigin::Existing, &rows(&[AUDIT_HEAD])).unwrap();
        assert_eq!(plan.revision, MigrationRevision::AuditHead);
    }

    #[test]
    fn unknown_and_multiple_revisions_fail_closed() {
        assert!(MigrationPlan::resolve(DatabaseOrigin::Existing, &rows(&["unknown"])).is_err());
        assert!(
            MigrationPlan::resolve(DatabaseOrigin::Existing, &rows(&[BASELINE, HEAD])).is_err()
        );
    }

    #[test]
    fn ambiguous_schema_markers_fail_closed() {
        let tables = vec![MARKER.to_owned(), PREVIOUS_MARKER.to_owned()];
        assert!(classify(&tables).is_err());
    }
}

use anyhow::{Result, anyhow, ensure};
use serde::Deserialize;

pub const HEAD: &str = "0010_workspace_admission";
pub(super) const COMPAT_HEAD: &str = "0009_retire_panel_compat";
pub(super) const CREATE_WORKSPACE_ADMISSION: &str =
    include_str!("../../migrations/0010_workspace_admission.sql");
const WORKSPACE_SCHEMA: &str = include_str!("../../migrations/workspace-admission-schema.json");

pub(super) const BASELINE: &str = "0001_initial";
pub(super) const NO_MCP_TIMEOUT: &str = "0002_remove_mcp_timeout";
pub(super) const ANALYZER_R: &str = "0003_analyzer_r_identity";
pub(super) const PROVIDER_COMMIT_IDENTITY: &str = "0004_git_commit_identity";
pub(super) const ACCOUNT_IDENTITY: &str = "0005_account_commit_identity";
pub(super) const SKILLS_REGISTRY: &str = "0006_skills_registry";
pub(super) const SIGNOZ_POLICY: &str = "0007_signoz_alert_policy";
pub(super) const AUDIT_HEAD: &str = "0008_retire_panel_audit";

pub(super) const RETIRE_COMPAT: &str =
    include_str!("../../migrations/0009_retire_panel_compat.sql");
pub(super) const RETIRE_AUDIT: &str = include_str!("../../migrations/0008_retire_panel_audit.sql");
pub(super) const CREATE_SIGNOZ_POLICY: &str =
    include_str!("../../migrations/0007_signoz_alert_policy.sql");
pub(super) const CREATE_SKILLS: &str = include_str!("../../migrations/0006_skills_registry.sql");
pub(super) const ADD_ACCOUNT_COMMIT_IDENTITY: &str =
    include_str!("../../migrations/0005_account_commit_identity.sql");
pub(super) const ADD_COMMIT_IDENTITY: &str =
    include_str!("../../migrations/0004_git_commit_identity.sql");
pub(super) const RENAME_ANALYZER_R: &str =
    include_str!("../../migrations/0003_analyzer_r_identity.sql");
pub(super) const REMOVE_MCP_TIMEOUT: &str =
    include_str!("../../migrations/0002_remove_mcp_timeout.sql");

pub(super) const MARKER: &str = "control_panel_schema";
pub(super) const PREVIOUS_MARKER: &str = "alembic_version";
pub(super) const PREVIOUS_HEAD: &str = "0004_grafana_policy";
pub(super) const CREATE_MARKER: &str =
    "CREATE TABLE control_panel_schema (version VARCHAR(32) NOT NULL PRIMARY KEY)";
pub(super) const RETIRED_COMPAT_TABLES: &[&str] = &[
    "browser_runtime_settings",
    "coolify_accounts",
    "github_accounts",
    "github_runtime_settings",
    "gitlab_accounts",
    "gitlab_runtime_settings",
    "grafana_accounts",
    "grafana_runtime_settings",
    "runtime_settings",
    "signoz_accounts",
    "signoz_runtime_settings",
    "skill_sources",
    "skill_revisions",
];

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Table {
    pub(super) name: String,
    pub(super) columns: Vec<Column>,
    pub(super) indexes: Vec<Index>,
}

#[derive(Clone, Debug, Deserialize)]
pub(super) struct Column {
    pub(super) name: String,
    pub(super) kind: String,
    pub(super) sqlite_kind: String,
    pub(super) nullable: bool,
    pub(super) pk: bool,
    pub(super) serial: bool,
}

#[derive(Clone, Debug, Deserialize, PartialEq, Eq)]
pub(super) struct Index {
    pub(super) name: String,
    pub(super) columns: Vec<String>,
    pub(super) unique: bool,
}

pub(super) struct SchemaStates {
    pub(super) baseline: Vec<Table>,
    pub(super) native: Vec<Table>,
    pub(super) provider_identity: Vec<Table>,
    pub(super) account_identity: Vec<Table>,
    pub(super) skills: Vec<Table>,
    pub(super) signoz: Vec<Table>,
    pub(super) audit: Vec<Table>,
    pub(super) compat: Vec<Table>,
    pub(super) current: Vec<Table>,
    pub(super) predecessor: Vec<Table>,
}

struct OwnerSchemaStates {
    skills: Vec<Table>,
    signoz: Vec<Table>,
    audit: Vec<Table>,
    compat: Vec<Table>,
    current: Vec<Table>,
}

impl OwnerSchemaStates {
    fn assemble(
        self,
        baseline: Vec<Table>,
        identity: (Vec<Table>, Vec<Table>, Vec<Table>),
        predecessor: Vec<Table>,
    ) -> SchemaStates {
        let (native, provider_identity, account_identity) = identity;
        SchemaStates {
            baseline,
            native,
            provider_identity,
            account_identity,
            skills: self.skills,
            signoz: self.signoz,
            audit: self.audit,
            compat: self.compat,
            current: self.current,
            predecessor,
        }
    }
}

pub(super) fn schema_states() -> Result<SchemaStates> {
    let baseline = expected_with(marker(MARKER, "version"))?;
    let identity = identity_schema_states(&baseline);
    let account_identity = &identity.2;
    let owner = owner_schema_states(account_identity)?;
    let predecessor = expected_with(marker(PREVIOUS_MARKER, "version_num"))?;
    Ok(owner.assemble(baseline, identity, predecessor))
}

fn identity_schema_states(baseline: &[Table]) -> (Vec<Table>, Vec<Table>, Vec<Table>) {
    let native = without_tables(baseline, &["mcp_runtime_settings"]);
    let provider = add_commit_identity_columns(
        &native,
        &["github_runtime_settings", "gitlab_runtime_settings"],
    );
    let account = add_commit_identity_columns(&provider, &["github_accounts", "gitlab_accounts"]);
    (native, provider, account)
}

fn owner_schema_states(account_identity: &[Table]) -> Result<OwnerSchemaStates> {
    let skills = extend_schema(
        account_identity,
        include_str!("../../migrations/skills-schema.json"),
    )?;
    let signoz = extend_schema(
        &skills,
        include_str!("../../migrations/signoz-policy-schema.json"),
    )?;
    let audit = without_tables(&signoz, &["invocations", "management_config"]);
    let compat = without_tables(&audit, RETIRED_COMPAT_TABLES);
    let current = extend_schema(&compat, WORKSPACE_SCHEMA)?;
    Ok(OwnerSchemaStates {
        skills,
        signoz,
        audit,
        compat,
        current,
    })
}

fn schema() -> Result<Vec<Table>> {
    Ok(serde_json::from_str(include_str!(
        "../../migrations/schema.json"
    ))?)
}

fn marker(name: &str, column: &str) -> Table {
    Table {
        name: name.into(),
        columns: vec![Column {
            name: column.into(),
            kind: "character varying(32)".into(),
            sqlite_kind: "varchar(32)".into(),
            nullable: false,
            pk: true,
            serial: false,
        }],
        indexes: vec![],
    }
}

fn expected_with(marker: Table) -> Result<Vec<Table>> {
    let mut tables = schema()?;
    tables.push(marker);
    tables.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(tables)
}

fn without_tables(tables: &[Table], excluded: &[&str]) -> Vec<Table> {
    tables
        .iter()
        .filter(|table| !excluded.contains(&table.name.as_str()))
        .cloned()
        .collect()
}

fn add_commit_identity_columns(tables: &[Table], targets: &[&str]) -> Vec<Table> {
    tables
        .iter()
        .cloned()
        .map(|mut table| {
            if targets.contains(&table.name.as_str()) {
                add_commit_identity_columns_to_table(&mut table);
            }
            table
        })
        .collect()
}

fn add_commit_identity_columns_to_table(table: &mut Table) {
    table
        .columns
        .extend(["commit_name", "commit_email"].map(commit_identity_column));
    table
        .columns
        .sort_by(|left, right| left.name.cmp(&right.name));
}

fn commit_identity_column(name: &str) -> Column {
    Column {
        name: name.into(),
        kind: "text".into(),
        sqlite_kind: "text".into(),
        nullable: true,
        pk: false,
        serial: false,
    }
}

fn extend_schema(base: &[Table], additional_schema: &str) -> Result<Vec<Table>> {
    let mut tables = base.to_vec();
    tables.extend(serde_json::from_str::<Vec<Table>>(additional_schema)?);
    tables.sort_by(|left, right| left.name.cmp(&right.name));
    Ok(tables)
}

pub(super) fn mismatch(table: &str) -> anyhow::Error {
    anyhow!("Control Panel schema differs from revision: {table}")
}

pub(super) fn validate_table_names(actual: &[String], expected: &[Table]) -> Result<()> {
    let expected_names = expected
        .iter()
        .map(|table| table.name.clone())
        .collect::<Vec<_>>();
    ensure!(
        actual == expected_names,
        "Control Panel table set differs from revision"
    );
    Ok(())
}

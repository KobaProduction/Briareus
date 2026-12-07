//! Typed Skills Manager wire and verified delegation contracts.
mod delegation;
pub use delegation::*;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct FileInfo {
    pub path: String,
    pub size: usize,
    pub sha256: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Encoding {
    Utf8,
    Base64,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ReadChunk {
    pub revision: String,
    pub path: String,
    pub sha256: String,
    pub total_bytes: usize,
    pub offset: usize,
    pub next_offset: Option<usize>,
    pub encoding: Encoding,
    pub data: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Applicability {
    All,
    Service { id: String },
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct SkillSummary {
    pub source: String,
    pub package: String,
    pub package_version: String,
    pub name: String,
    pub description: String,
    pub revision: String,
    pub commit: Option<String>,
    pub parent_revision: Option<String>,
    pub public: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct RequiredSkill {
    pub skill: SkillSummary,
    pub priority: i16,
    pub scope: Applicability,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Bootstrap {
    pub generation: u64,
    pub skills: Vec<SkillSummary>,
    pub mandatory: Vec<RequiredSkill>,
    /// Equal-priority rules have deterministic order, not an implied authority.
    /// No server claim is made about semantic contradictions or model compliance.
    pub advisory_only: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct EnabledSource {
    pub source: String,
    pub revision: String,
    pub generation: u64,
}

/// Archive responses are allowed only on the explicit authenticated export route.
pub const MAX_SKILL_EXPORT_BYTES: usize = 32 * 1024 * 1024;

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum ExportTarget {
    Skill { package: String, name: String },
    Package { package: String },
    Marketplace,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ExportRequest {
    pub generation: u64,
    pub revision: String,
    pub target: ExportTarget,
    /// Explicit local download consent for any non-public skill. Does not publish.
    #[serde(default)]
    pub allow_private: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct UpstreamCommit {
    pub generation: u64,
    pub commit: String,
}

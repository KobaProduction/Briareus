//! An ordered, versioned set of user-authored data, never server instructions.
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Deserialize, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Kind {
    Prompt,
    Hint,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Item {
    pub name: String,
    pub kind: Kind,
    pub text: String,
    pub enabled: bool,
}

#[derive(Clone, Default, Serialize, Deserialize)]
pub struct Snapshot {
    pub revision: i64,
    pub entries: Vec<Item>,
}

pub fn valid(entries: &[Item]) -> bool {
    let mut names = BTreeSet::new();
    entries.len() <= 8
        && entries.iter().all(|item| {
            let name = &item.name;
            let text = &item.text;
            !name.is_empty()
                && name.len() <= 96
                && name.trim() == name
                && !name.chars().any(char::is_control)
                && names.insert(name.to_lowercase())
                && !text.trim().is_empty()
                && text.len() <= 4096
                && !text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        })
        && entries.iter().map(|x| x.text.len()).sum::<usize>() <= 8192
}

pub const OWNER_HEADER: &str = "x-briareus-guidance-owner";
pub const ADMIN_PATH: &str = "/internal/analysis-g/v1/guidance";

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Selection {
    pub tool: Option<String>,
    pub operation: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct ToolChoice {
    pub name: String,
    pub operations: Vec<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Developer {
    pub instructions: String,
    pub guide: String,
    pub description: Option<String>,
}

#[derive(Serialize, Deserialize)]
pub struct Profile {
    pub developer: Developer,
    pub user: Snapshot,
    pub tools: Vec<ToolChoice>,
}

/// Only personal entries can be submitted. Caller identity comes from the
/// authenticated administrative session, independently of this payload.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserUpdate {
    pub expected_revision: i64,
    pub entries: Vec<Item>,
}

//! An ordered set of user-authored data, never server instructions.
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
                && !text
                    .chars()
                    .any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        })
}

pub const OWNER_HEADER: &str = "x-briareus-guidance-owner";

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
    pub base: Snapshot,
    pub user: Snapshot,
    pub max_chars: usize,
    pub base_used: usize,
    pub user_used: usize,
    pub tools: Vec<ToolChoice>,
}

/// Only personal entries can be submitted. Caller identity comes from the
/// authenticated administrative session, independently of this payload.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct UserUpdate {
    pub entries: Vec<Item>,
}

#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LimitSettings {
    pub max_chars: usize,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ToolGuidanceRow {
    pub name: String,
    pub base: Snapshot,
    pub user: Snapshot,
}

#[derive(serde::Serialize, serde::Deserialize)]
pub struct ToolGuidanceTable {
    pub tools: Vec<ToolGuidanceRow>,
}

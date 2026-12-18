//! MCP-native workflow resources, matching the existing Hand wire contract.
use crate::domain::Provider;
use rmcp::model::{Prompt, Resource, ResourceContents, ResourceTemplate, Tool};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

pub const TOOL: &str = "read_project_workflow";
pub const PROMPT: &str = "project_workflow";
pub const PROMPT_DESCRIPTION: &str =
    "Load the locally packaged Briareus workflow, independent of external Git.";
const SHARED: &str = include_str!("skills/source-control-publishing/SKILL.md");
fn own(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => "github-repository-workflow",
        Provider::GitLab => "gitlab-repository-workflow",
    }
}
fn skills(provider: Provider) -> [&'static str; 2] {
    [own(provider), "source-control-publishing"]
}
fn typed<T: serde::de::DeserializeOwned>(v: Value) -> T {
    serde_json::from_value(v).expect("static workflow wire contract")
}
pub fn instructions(provider: Provider) -> &'static str {
    match provider {
        Provider::GitHub => {
            "Use skill://github-repository-workflow/SKILL.md for repository discovery, checkout, review and publishing. Check accounts and existing Server projects first. Prefer direct push to main when permitted; use PR only on confirmed block or request. Use canonical projects/<repo>, never projects/<task>/repo."
        }
        Provider::GitLab => {
            "Use skill://gitlab-repository-workflow/SKILL.md for GitLab project discovery, checkout, review and publishing. Check account access and existing Server projects. Prefer direct push to main when permitted; use MR only on confirmed block or request. Use canonical projects/<repo>, never dated or duplicate clones."
        }
    }
}
pub fn guidance(own_text: &str) -> String {
    format!("{SHARED}\n---\n\n{own_text}")
}
pub fn tool() -> Tool {
    typed(json!({"name":TOOL,"title":"Read Briareus Hand workflow",
        "description":"Read the locally packaged Briareus-specific workflow for this MCP Hand.",
        "inputSchema":{"type":"object","additionalProperties":false,"properties":{}},
        "outputSchema":{"properties":{"result":{"type":"string"}},"required":["result"],"type":"object","x-fastmcp-wrap-result":true},
        "annotations":{"readOnlyHint":true,"openWorldHint":false},"_meta":{"fastmcp":{"tags":[]}}}))
}
pub fn resources(provider: Provider) -> Vec<Resource> {
    skills(provider).into_iter().flat_map(|name|[
        typed(json!({"name":format!("{name}/SKILL.md"),"uri":format!("skill://{name}/SKILL.md"),"description":format!("Skill: {name}"),"mimeType":"text/markdown","_meta":{"fastmcp":{"tags":[],"skill":{"name":name,"is_manifest":false}}}})),
        typed(json!({"name":format!("{name}/_manifest"),"uri":format!("skill://{name}/_manifest"),"description":format!("File listing for {name}"),"mimeType":"application/json","_meta":{"fastmcp":{"tags":[],"skill":{"name":name,"is_manifest":true}}}})),
    ]).collect()
}
pub fn templates(provider: Provider) -> Vec<ResourceTemplate> {
    skills(provider).into_iter().map(|name|typed(json!({"name":format!("{name}_files"),"uriTemplate":format!("skill://{name}/{{path*}}"),"description":format!("Access files within {name}"),"mimeType":"application/octet-stream","_meta":{"fastmcp":{"tags":[]}}}))).collect()
}
pub fn prompts() -> Vec<Prompt> {
    vec![typed(
        json!({"name":PROMPT,"title":"Briareus Hand workflow","description":PROMPT_DESCRIPTION,"arguments":[],"_meta":{"fastmcp":{"tags":[]}}}),
    )]
}
pub fn read(provider: Provider, own_text: &str, uri: &str) -> Option<ResourceContents> {
    // Exact allowlist, not a filesystem or arbitrary URI resolver.
    skills(provider).into_iter().find_map(|name| {
        let content = if name == own(provider) {
            own_text
        } else {
            SHARED
        };
        read_skill(name, content, uri)
    })
}

fn read_skill(name: &str, content: &str, uri: &str) -> Option<ResourceContents> {
    let (mime, body) = if uri == format!("skill://{name}/SKILL.md") {
        ("text/markdown", content.to_owned())
    } else if uri == format!("skill://{name}/_manifest") {
        ("application/json", skill_manifest(name, content))
    } else {
        return None;
    };
    Some(typed(json!({"uri":uri,"mimeType":mime,"text":body})))
}

fn skill_manifest(name: &str, content: &str) -> String {
    let hash = Sha256::digest(content.as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect::<String>();
    format!(
        "{{\n  \"skill\": \"{name}\",\n  \"files\": [\n    {{\n      \"path\": \"SKILL.md\",\n      \"size\": {},\n      \"hash\": \"sha256:{hash}\"\n    }}\n  ]\n}}",
        content.len()
    )
}

pub fn version(fingerprint: &str) -> String {
    let revision = std::env::var("SOURCE_COMMIT").unwrap_or_default();
    let revision = revision.trim();
    if (7..=40).contains(&revision.len()) && revision.bytes().all(|b| b.is_ascii_hexdigit()) {
        return format!(
            "git-{}",
            revision[..revision.len().min(12)].to_ascii_lowercase()
        );
    }
    fingerprint.to_owned()
}

#[cfg(test)]
mod resource_contract {
    use super::*;

    #[test]
    fn manifest_counts_bytes_of_the_exact_packaged_text() {
        let manifest = read(
            Provider::GitHub,
            "é",
            "skill://github-repository-workflow/_manifest",
        )
        .unwrap();
        let resource = serde_json::to_value(manifest).unwrap();
        let listing: Value = serde_json::from_str(resource["text"].as_str().unwrap()).unwrap();
        assert_eq!(listing["files"][0]["path"], "SKILL.md");
        assert_eq!(listing["files"][0]["size"], 2);
        assert!(read(Provider::GitHub, "é", "skill://unlisted/SKILL.md").is_none());
    }
}

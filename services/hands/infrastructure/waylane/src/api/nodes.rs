//! Node operation preflight and bounded outbound latency.
use super::{
    Action, Change, Latency, Panel, Result, WayLaneApi, WayLaneDirectory, fields, rows, uuid,
};
use briareus_hand_core::HandError;
use briareus_provider_accounts::WaylaneRuntimePolicy;
use reqwest::Method;
use serde_json::{Value, json};

fn require_node(profile: &WaylaneRuntimePolicy, node: &str, action: &Action) -> Result<()> {
    if profile.revision <= 0
        || !profile
            .nodes
            .get(node)
            .is_some_and(|actions| actions.iter().any(|key| key == action.key()))
    {
        return Err(HandError::Forbidden);
    }
    Ok(())
}

async fn require_xray_document(panel: &Panel, id: &str, revision: u32) -> Result<()> {
    let path = format!("/api/core-configurations/blazecore/{id}?compatibility=true");
    let document = panel.get(&path).await?;
    if document["id"] != id || document["revision"] != revision {
        return Err(HandError::UpstreamStatus(409));
    }
    if document["xray_compatible"] != true {
        return Err(HandError::Invalid(
            "select an Xray-compatible saved document".into(),
        ));
    }
    Ok(())
}

type Mutation = (Method, String, Value);
fn invalid() -> HandError {
    HandError::Invalid("required target or revision missing".into())
}

fn valid_name(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= 128 && !name.chars().any(char::is_control)
}
async fn rename(panel: &Panel, base: String, p: &Change) -> Result<Mutation> {
    panel.require("nodes", "update")?;
    let name = p
        .display_name
        .as_deref()
        .filter(|s| valid_name(s))
        .ok_or_else(invalid)?;
    let expected = p.expected_name.as_deref().ok_or_else(invalid)?;
    if panel.get(&base).await?["display_name"] != expected {
        return Err(HandError::UpstreamStatus(409));
    }
    Ok((Method::PATCH, base, json!({"display_name":name})))
}
async fn reconnect(panel: &Panel, base: String, p: &Change) -> Result<Mutation> {
    panel.require("nodes", "reconnect")?;
    let generation = p.expected_generation.ok_or_else(invalid)?;
    let path = format!("{base}/operation");
    if panel.get(&path).await?["generation"] != generation {
        return Err(HandError::UpstreamStatus(409));
    }
    Ok((
        Method::POST,
        path,
        json!({"action":"reconnect","expected_generation":generation}),
    ))
}
async fn assign_xray(panel: &Panel, base: String, p: &Change) -> Result<Mutation> {
    panel.require("nodes", "update_core")?;
    panel.require("cores", "read")?;
    let config = uuid(p.config_id.as_deref().ok_or_else(invalid)?)?;
    let revision = p.expected_revision.filter(|v| *v > 0).ok_or_else(invalid)?;
    let generation = p.expected_generation.ok_or_else(invalid)?;
    require_xray_document(panel, &config, revision).await?;
    Ok((
        Method::PUT,
        format!("{base}/xray/from-document"),
        json!({"config_id":config,"expected_revision":revision,"expected_generation":generation}),
    ))
}
async fn prepare(panel: &Panel, node: &str, p: &Change) -> Result<Mutation> {
    panel.require("nodes", "read")?;
    let base = format!("/api/node-registry/nodes/{node}");
    match p.action {
        Action::Rename => rename(panel, base, p).await,
        Action::Reconnect => reconnect(panel, base, p).await,
        Action::AssignXray => assign_xray(panel, base, p).await,
    }
}

fn invalid_tag(tag: &str) -> bool {
    tag.is_empty() || tag.len() > 128 || tag.contains('/') || tag.chars().any(char::is_control)
}

fn validate_latency(p: &Latency) -> Result<String> {
    let node = uuid(&p.node_uuid)?;
    if !matches!(p.engine.as_str(), "xray" | "blazecore")
        || p.expected_generation == 0
        || p.config_id.is_empty()
        || p.config_id.len() > 36
        || !(1..=4).contains(&p.tags.len())
        || p.tags.iter().any(|tag| invalid_tag(tag))
    {
        return Err(HandError::Invalid("invalid latency target".into()));
    }
    Ok(node)
}

async fn measure(panel: &Panel, node: &str, p: &Latency) -> Result<Value> {
    let body = json!({"engine":p.engine,"config_id":p.config_id,"expected_generation":p.expected_generation,"source_revision":p.source_revision,"tags":p.tags,"timeout":5});
    panel
        .submit(
            Method::POST,
            &format!("/api/node-registry/nodes/{node}/runtime/latency"),
            &body,
        )
        .await
        .map_err(|e| match e {
            HandError::UpstreamStatus(404 | 405) => {
                HandError::Invalid("node or outbound latency endpoint unavailable".into())
            }
            _ => e,
        })
}

impl<D: WayLaneDirectory> WayLaneApi<D> {
    pub async fn node_latency(&self, p: Latency) -> Result<Value> {
        let node = validate_latency(&p)?;
        let panel = self.panel(&p.account_id).await?;
        panel.require("nodes", "read")?;
        panel.require("nodes", "stats")?;
        panel.require("cores", "read")?;
        let response = measure(&panel, &node, &p).await?;
        let measures = rows(&response, "measurements")?
            .iter()
            .take(4)
            .map(|v| fields(v, "tag delay_ms"))
            .collect::<Vec<_>>();
        Ok(json!({"source":"node_outbound","measurements":measures}))
    }
    pub async fn node_change(&self, p: Change) -> Result<Value> {
        let node = uuid(&p.node_uuid)?;
        let panel = self.panel(&p.account_id).await?;
        let profile = self.policy(&panel).await?;
        require_node(&profile, &node, &p.action)?;
        let (method, path, body) = prepare(&panel, &node, &p).await?;
        if !p.confirm {
            return Ok(
                json!({"preview":true,"node_uuid":node,"method":method.as_str(),"path":path,"change":body}),
            );
        }
        let latest = self.recheck(&panel, profile.revision).await?;
        require_node(&latest, &node, &p.action)?;
        let result = panel.submit(method, &path, &body).await?;
        Ok(
            json!({"accepted":true,"node_uuid":node,"receipt":fields(&result,"status generation operation_id display_name"),"verify_with":"waylane_node_status"}),
        )
    }
}

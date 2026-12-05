//! Classic dashboard JSONPath and patch adaptation of upstream tools/dashboard.go.
//! Only deterministic property/index paths are accepted; no eval or wildcard mutation.
use crate::grafana::{DashboardWrite, GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::Value;

#[derive(Deserialize, JsonSchema)]
pub struct DashboardProperty {
    pub account_id: String,
    pub uid: String,
    #[serde(rename = "jsonPath")]
    pub json_path: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct DashboardEdit {
    pub account_id: String,
    pub dashboard: Option<Value>,
    pub uid: Option<String>,
    #[serde(default)]
    pub operations: Vec<Patch>,
    #[serde(rename = "folderUid", alias = "folder_uid")]
    pub folder_uid: Option<String>,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub overwrite: bool,
    #[serde(rename = "expectedResourceVersion")]
    pub expected_resource_version: Option<String>,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct Patch {
    pub op: PatchOp,
    pub path: String,
    pub value: Option<Value>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum PatchOp {
    Add,
    Replace,
    Remove,
}
#[derive(Debug, PartialEq, Eq)]
enum Part {
    Key(String),
    Index(usize),
    Append,
}
fn path(input: &str) -> Result<Vec<Part>, HandError> {
    let mut tail = input
        .strip_prefix('$')
        .ok_or_else(|| invalid("JSONPath must start with $"))?;
    let mut parts = Vec::new();
    if input.len() > 2048 {
        return Err(invalid("JSONPath too long"));
    }
    while !tail.is_empty() {
        if parts.len() >= 32 {
            return Err(invalid("JSONPath too deep"));
        }
        if let Some(rest) = tail.strip_prefix('.') {
            let n = rest
                .bytes()
                .take_while(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-'))
                .count();
            if n == 0 {
                return Err(invalid("invalid property path"));
            }
            parts.push(Part::Key(rest[..n].into()));
            tail = &rest[n..];
        } else if let Some(rest) = tail.strip_prefix('[') {
            let end = rest.find(']').ok_or_else(|| invalid("unclosed index"))?;
            let token = &rest[..end];
            if let Some(key) = token
                .strip_prefix('"')
                .and_then(|v| v.strip_suffix('"'))
                .or_else(|| token.strip_prefix('\'').and_then(|v| v.strip_suffix('\'')))
            {
                if key.is_empty() || key.contains(['\\', '\'', '"']) {
                    return Err(invalid("invalid quoted key"));
                }
                parts.push(Part::Key(key.into()));
            } else {
                parts.push(Part::Index(
                    token
                        .parse::<usize>()
                        .map_err(|_| invalid("invalid array index"))?,
                ));
            }
            tail = &rest[end + 1..];
        } else if tail == "/-" {
            parts.push(Part::Append);
            tail = "";
        } else {
            return Err(invalid("unsupported JSONPath syntax"));
        }
    }
    Ok(parts)
}
fn get<'a>(mut value: &'a Value, parts: &[Part]) -> Result<&'a Value, HandError> {
    for part in parts {
        value = match part {
            Part::Key(k) => value.get(k),
            Part::Index(i) => value.get(*i),
            Part::Append => None,
        }
        .ok_or_else(|| invalid("dashboard property not found"))?;
    }
    Ok(value)
}
fn get_mut<'a>(mut value: &'a mut Value, parts: &[Part]) -> Result<&'a mut Value, HandError> {
    for part in parts {
        value = match part {
            Part::Key(k) => value.get_mut(k),
            Part::Index(i) => value.get_mut(*i),
            Part::Append => None,
        }
        .ok_or_else(|| invalid("dashboard property not found"))?;
    }
    Ok(value)
}
fn apply(value: &mut Value, p: &Patch) -> Result<(), HandError> {
    let parts = path(&p.path)?;
    if parts.is_empty()
        || matches!(parts.first(),Some(Part::Key(k)) if matches!(k.as_str(),"uid"|"id"|"version"))
    {
        return Err(invalid("dashboard identity and root cannot be patched"));
    }
    let (last, parent) = parts
        .split_last()
        .ok_or_else(|| invalid("missing patch path"))?;
    let target = get_mut(value, parent)?;
    let replacement = || {
        p.value
            .clone()
            .ok_or_else(|| invalid("patch value required"))
    };
    match (last, &p.op) {
        (Part::Key(key), PatchOp::Add) => {
            let object = target
                .as_object_mut()
                .ok_or_else(|| invalid("patch target is not an object"))?;
            object.insert(key.clone(), replacement()?);
        }
        (Part::Key(key), PatchOp::Replace) => {
            *target
                .get_mut(key)
                .ok_or_else(|| invalid("property does not exist"))? = replacement()?;
        }
        (Part::Key(key), PatchOp::Remove) => {
            target
                .as_object_mut()
                .and_then(|v| v.remove(key))
                .ok_or_else(|| invalid("property does not exist"))?;
        }
        (Part::Index(index), op) => {
            let array = target
                .as_array_mut()
                .ok_or_else(|| invalid("patch target is not an array"))?;
            match op {
                PatchOp::Add if *index <= array.len() => array.insert(*index, replacement()?),
                PatchOp::Replace if *index < array.len() => array[*index] = replacement()?,
                PatchOp::Remove if *index < array.len() => {
                    array.remove(*index);
                }
                _ => return Err(invalid("patch index out of bounds")),
            }
        }
        (Part::Append, PatchOp::Add) => target
            .as_array_mut()
            .ok_or_else(|| invalid("append target is not an array"))?
            .push(replacement()?),
        _ => return Err(invalid("append only supports add")),
    }
    Ok(())
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn dashboard_property(&self, p: &DashboardProperty) -> Result<Value, HandError> {
        let parts = path(&p.json_path)?;
        let result = self.dashboard(&p.account_id, &p.uid).await?;
        Ok(get(&result["dashboard"], &parts)?.clone())
    }
    pub async fn edit_dashboard(&self, p: &DashboardEdit) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if let Some(d) = p
            .dashboard
            .as_ref()
            .filter(|d| d.get("elements").is_some() || d.get("layout").is_some())
        {
            if !p.operations.is_empty() {
                return Err(invalid(
                    "full v2 dashboard and patch operations are mutually exclusive",
                ));
            }
            let client = self.client(&p.account_id).await?;
            return crate::dashboard_native::save_v2(
                &client,
                d,
                p.uid.as_deref(),
                p.expected_resource_version.as_deref(),
                p.overwrite,
                p.folder_uid.as_deref(),
                &p.message,
            )
            .await;
        }
        if p.overwrite || p.expected_resource_version.is_some() {
            return Err(invalid(
                "full native v2 replacement is the only supported overwrite operation",
            ));
        }
        if p.operations.len() > 100 {
            return Err(invalid("at most 100 patch operations"));
        }
        match (&p.dashboard, &p.uid, p.operations.is_empty()) {
            (Some(d), None, true) => {
                if d.get("elements").is_some() || d.get("layout").is_some() {
                    return Err(invalid("v2 dashboard updates are not yet supported"));
                }
                let client = self.client(&p.account_id).await?;
                let folder = if let Some(folder) = &p.folder_uid {
                    folder.clone()
                } else if let Some(id) = d["uid"].as_str() {
                    uid(id)?;
                    let current = client
                        .json(Method::GET, &["api", "dashboards", "uid", id], &[], None)
                        .await?;
                    current["meta"]["folderUid"]
                        .as_str()
                        .map(str::to_owned)
                        .ok_or_else(|| {
                            invalid("existing folder identity unavailable; provide folderUid")
                        })?
                } else {
                    String::new()
                };
                let model = DashboardWrite {
                    dashboard: d.clone(),
                    folder_uid: folder,
                    message: p.message.clone(),
                    confirm: p.confirm,
                };
                self.save_with_client(&model, &client).await
            }
            (None, Some(id), false) => {
                uid(id)?;
                let client = self.client(&p.account_id).await?;
                if let Some(mut native) = crate::dashboard_native::native_v2(&client, id).await? {
                    for op in &p.operations {
                        apply(&mut native.object["spec"], op)?;
                    }
                    return native
                        .update(&client, p.folder_uid.as_deref(), &p.message)
                        .await;
                }
                let current = client
                    .json(Method::GET, &["api", "dashboards", "uid", id], &[], None)
                    .await?;
                let mut model = current["dashboard"].clone();
                if model.get("elements").is_some() {
                    return Err(invalid("v2 dashboard patches are not yet supported"));
                }
                for op in &p.operations {
                    apply(&mut model, op)?;
                }
                let folder = p
                    .folder_uid
                    .clone()
                    .or_else(|| current["meta"]["folderUid"].as_str().map(str::to_owned))
                    .ok_or_else(|| {
                        invalid("existing folder identity unavailable; provide folderUid")
                    })?;
                let edit = DashboardWrite {
                    dashboard: model,
                    folder_uid: folder,
                    message: p.message.clone(),
                    confirm: p.confirm,
                };
                self.save_with_client(&edit, &client).await
            }
            _ => Err(invalid(
                "provide either dashboard JSON or uid with nonempty operations",
            )),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn patch_array_and_property() {
        let mut d = json!({"uid":"cpu","version":4,"panels":[{"title":"old"}]});
        apply(
            &mut d,
            &Patch {
                op: PatchOp::Replace,
                path: "$.panels[0].title".into(),
                value: Some(json!("CPU")),
            },
        )
        .unwrap();
        apply(
            &mut d,
            &Patch {
                op: PatchOp::Add,
                path: "$.panels/-".into(),
                value: Some(json!({"title":"RAM"})),
            },
        )
        .unwrap();
        assert_eq!(get(&d, &path("$.panels[1].title").unwrap()).unwrap(), "RAM");
        assert!(
            apply(
                &mut d,
                &Patch {
                    op: PatchOp::Remove,
                    path: "$.version".into(),
                    value: None
                }
            )
            .is_err()
        );
        assert!(path("$.panels[*]").is_err());
    }
}

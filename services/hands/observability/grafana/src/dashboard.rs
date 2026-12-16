//! Classic dashboard JSONPath and patch adaptation of upstream tools/dashboard.go.
//! Only deterministic property/index paths are accepted; no eval or wildcard mutation.
use crate::grafana::{DashboardWrite, GrafanaApi, invalid, uid};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp};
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

fn property_part(rest: &str) -> Result<(Part, &str), HandError> {
    let length = rest
        .bytes()
        .take_while(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'_' | b'-'))
        .count();
    if length == 0 {
        return Err(invalid("invalid property path"));
    }
    Ok((Part::Key(rest[..length].into()), &rest[length..]))
}

fn bracket_part(rest: &str) -> Result<(Part, &str), HandError> {
    let end = rest.find(']').ok_or_else(|| invalid("unclosed index"))?;
    let part = bracket_token(&rest[..end])?;
    Ok((part, &rest[end + 1..]))
}

fn bracket_token(token: &str) -> Result<Part, HandError> {
    let quoted = token
        .strip_prefix('"')
        .and_then(|value| value.strip_suffix('"'))
        .or_else(|| {
            token
                .strip_prefix('\'')
                .and_then(|value| value.strip_suffix('\''))
        });
    if let Some(key) = quoted {
        if key.is_empty() || key.contains('\\') || key.contains('\'') || key.contains('"') {
            return Err(invalid("invalid quoted key"));
        }
        return Ok(Part::Key(key.into()));
    }
    token
        .parse::<usize>()
        .map(Part::Index)
        .map_err(|_| invalid("invalid array index"))
}

fn parse_part(tail: &str) -> Result<(Part, &str), HandError> {
    if let Some(rest) = tail.strip_prefix('.') {
        return property_part(rest);
    }
    if let Some(rest) = tail.strip_prefix('[') {
        return bracket_part(rest);
    }
    if tail == "/-" {
        return Ok((Part::Append, ""));
    }
    Err(invalid("unsupported JSONPath syntax"))
}

fn path(input: &str) -> Result<Vec<Part>, HandError> {
    let mut tail = input
        .strip_prefix('$')
        .ok_or_else(|| invalid("JSONPath must start with $"))?;
    if input.len() > 2048 {
        return Err(invalid("JSONPath too long"));
    }
    let mut parts = Vec::new();
    while !tail.is_empty() {
        if parts.len() >= 32 {
            return Err(invalid("JSONPath too deep"));
        }
        let (part, rest) = parse_part(tail)?;
        parts.push(part);
        tail = rest;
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
fn required_patch_value(value: Option<&Value>) -> Result<Value, HandError> {
    value
        .cloned()
        .ok_or_else(|| invalid("patch value required"))
}

fn add_object_property(
    target: &mut Value,
    key: &str,
    value: Option<&Value>,
) -> Result<(), HandError> {
    let object = target
        .as_object_mut()
        .ok_or_else(|| invalid("patch target is not an object"))?;
    object.insert(key.to_owned(), required_patch_value(value)?);
    Ok(())
}

fn replace_object_property(
    target: &mut Value,
    key: &str,
    value: Option<&Value>,
) -> Result<(), HandError> {
    *target
        .get_mut(key)
        .ok_or_else(|| invalid("property does not exist"))? = required_patch_value(value)?;
    Ok(())
}

fn remove_object_property(target: &mut Value, key: &str) -> Result<(), HandError> {
    target
        .as_object_mut()
        .and_then(|object| object.remove(key))
        .ok_or_else(|| invalid("property does not exist"))?;
    Ok(())
}

fn apply_object_patch(
    target: &mut Value,
    key: &str,
    operation: &PatchOp,
    value: Option<&Value>,
) -> Result<(), HandError> {
    match operation {
        PatchOp::Add => add_object_property(target, key, value),
        PatchOp::Replace => replace_object_property(target, key, value),
        PatchOp::Remove => remove_object_property(target, key),
    }
}

fn apply_array_patch(
    target: &mut Value,
    index: usize,
    operation: &PatchOp,
    value: Option<&Value>,
) -> Result<(), HandError> {
    let array = target
        .as_array_mut()
        .ok_or_else(|| invalid("patch target is not an array"))?;
    match operation {
        PatchOp::Add if index <= array.len() => array.insert(index, required_patch_value(value)?),
        PatchOp::Replace if index < array.len() => array[index] = required_patch_value(value)?,
        PatchOp::Remove if index < array.len() => {
            array.remove(index);
        }
        _ => return Err(invalid("patch index out of bounds")),
    }
    Ok(())
}

fn apply_append_patch(
    target: &mut Value,
    operation: &PatchOp,
    value: Option<&Value>,
) -> Result<(), HandError> {
    if !matches!(operation, PatchOp::Add) {
        return Err(invalid("append only supports add"));
    }
    target
        .as_array_mut()
        .ok_or_else(|| invalid("append target is not an array"))?
        .push(required_patch_value(value)?);
    Ok(())
}

fn validate_patch_target(parts: &[Part]) -> Result<(), HandError> {
    if parts.is_empty()
        || matches!(
            parts.first(), Some(Part::Key(key)) if matches!(key.as_str(), "uid" | "id" | "version")
        )
    {
        return Err(invalid("dashboard identity and root cannot be patched"));
    }
    Ok(())
}

fn apply(value: &mut Value, patch: &Patch) -> Result<(), HandError> {
    let parts = path(&patch.path)?;
    validate_patch_target(&parts)?;
    let (last, parent) = parts
        .split_last()
        .ok_or_else(|| invalid("missing patch path"))?;
    let target = get_mut(value, parent)?;
    match last {
        Part::Key(key) => apply_object_patch(target, key, &patch.op, patch.value.as_ref()),
        Part::Index(index) => apply_array_patch(target, *index, &patch.op, patch.value.as_ref()),
        Part::Append => apply_append_patch(target, &patch.op, patch.value.as_ref()),
    }
}
enum ClassicDashboardEdit<'a> {
    Create(&'a Value),
    Patch(&'a str),
}

fn native_dashboard_input(input: &DashboardEdit) -> Option<&Value> {
    input.dashboard.as_ref().filter(|dashboard| {
        dashboard.get("elements").is_some() || dashboard.get("layout").is_some()
    })
}

fn validate_dashboard_edit(input: &DashboardEdit) -> Result<(), HandError> {
    if native_dashboard_input(input).is_some() && !input.operations.is_empty() {
        return Err(invalid(
            "full v2 dashboard and patch operations are mutually exclusive",
        ));
    }
    if native_dashboard_input(input).is_none()
        && (input.overwrite || input.expected_resource_version.is_some())
    {
        return Err(invalid(
            "full native v2 replacement is the only supported overwrite operation",
        ));
    }
    if input.operations.len() > 100 {
        return Err(invalid("at most 100 patch operations"));
    }
    Ok(())
}

fn classic_dashboard_edit(input: &DashboardEdit) -> Result<ClassicDashboardEdit<'_>, HandError> {
    match (&input.dashboard, &input.uid, input.operations.is_empty()) {
        (Some(dashboard), None, true) => Ok(ClassicDashboardEdit::Create(dashboard)),
        (None, Some(uid), false) => Ok(ClassicDashboardEdit::Patch(uid)),
        _ => Err(invalid(
            "provide either dashboard JSON or uid with nonempty operations",
        )),
    }
}

fn existing_folder_uid(input: &DashboardEdit, current: &Value) -> Result<String, HandError> {
    input
        .folder_uid
        .clone()
        .or_else(|| current["meta"]["folderUid"].as_str().map(str::to_owned))
        .ok_or_else(|| invalid("existing folder identity unavailable; provide folderUid"))
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn dashboard_property(&self, p: &DashboardProperty) -> Result<Value, HandError> {
        let parts = path(&p.json_path)?;
        let result = self.dashboard(&p.account_id, &p.uid).await?;
        Ok(get(&result["dashboard"], &parts)?.clone())
    }

    async fn save_native_dashboard(
        &self,
        input: &DashboardEdit,
        dashboard: &Value,
    ) -> Result<Value, HandError> {
        let client = self.client(&input.account_id).await?;
        crate::dashboard_native::save_v2(
            &client,
            &crate::dashboard_native::NativeDashboardSave {
                dashboard,
                uid: input.uid.as_deref(),
                expected_resource_version: input.expected_resource_version.as_deref(),
                overwrite: input.overwrite,
                folder_uid: input.folder_uid.as_deref(),
                message: &input.message,
            },
        )
        .await
    }

    async fn create_classic_dashboard(
        &self,
        input: &DashboardEdit,
        dashboard: &Value,
    ) -> Result<Value, HandError> {
        let client = self.client(&input.account_id).await?;
        let folder_uid = self
            .classic_create_folder_uid(input, dashboard, &client)
            .await?;
        let model = DashboardWrite {
            dashboard: dashboard.clone(),
            folder_uid,
            message: input.message.clone(),
            confirm: input.confirm,
        };
        self.save_with_client(&model, &client).await
    }

    async fn classic_create_folder_uid(
        &self,
        input: &DashboardEdit,
        dashboard: &Value,
        client: &JsonHttp,
    ) -> Result<String, HandError> {
        if let Some(folder) = &input.folder_uid {
            return Ok(folder.clone());
        }
        let Some(id) = dashboard["uid"].as_str() else {
            return Ok(String::new());
        };
        uid(id)?;
        let current = client
            .json(Method::GET, &["api", "dashboards", "uid", id], &[], None)
            .await?;
        current["meta"]["folderUid"]
            .as_str()
            .map(str::to_owned)
            .ok_or_else(|| invalid("existing folder identity unavailable; provide folderUid"))
    }

    async fn patch_existing_dashboard(
        &self,
        input: &DashboardEdit,
        id: &str,
    ) -> Result<Value, HandError> {
        uid(id)?;
        let client = self.client(&input.account_id).await?;
        if let Some(result) = self.patch_native_dashboard(input, id, &client).await? {
            return Ok(result);
        }
        self.patch_classic_dashboard(input, id, &client).await
    }

    async fn patch_native_dashboard(
        &self,
        input: &DashboardEdit,
        id: &str,
        client: &JsonHttp,
    ) -> Result<Option<Value>, HandError> {
        let Some(mut native) = crate::dashboard_native::native_v2(client, id).await? else {
            return Ok(None);
        };
        for operation in &input.operations {
            apply(&mut native.object["spec"], operation)?;
        }
        native
            .update(client, input.folder_uid.as_deref(), &input.message)
            .await
            .map(Some)
    }

    async fn patch_classic_dashboard(
        &self,
        input: &DashboardEdit,
        id: &str,
        client: &JsonHttp,
    ) -> Result<Value, HandError> {
        let current = client
            .json(Method::GET, &["api", "dashboards", "uid", id], &[], None)
            .await?;
        let mut model = current["dashboard"].clone();
        if model.get("elements").is_some() {
            return Err(invalid("v2 dashboard patches are not yet supported"));
        }
        for operation in &input.operations {
            apply(&mut model, operation)?;
        }
        let folder_uid = existing_folder_uid(input, &current)?;
        let edit = DashboardWrite {
            dashboard: model,
            folder_uid,
            message: input.message.clone(),
            confirm: input.confirm,
        };
        self.save_with_client(&edit, client).await
    }

    pub async fn edit_dashboard(&self, input: &DashboardEdit) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        validate_dashboard_edit(input)?;
        if let Some(dashboard) = native_dashboard_input(input) {
            return self.save_native_dashboard(input, dashboard).await;
        }
        match classic_dashboard_edit(input)? {
            ClassicDashboardEdit::Create(dashboard) => {
                self.create_classic_dashboard(input, dashboard).await
            }
            ClassicDashboardEdit::Patch(uid) => self.patch_existing_dashboard(input, uid).await,
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn patch(operation: PatchOp, path: &str, value: Option<Value>) -> Patch {
        Patch {
            op: operation,
            path: path.to_owned(),
            value,
        }
    }

    fn assert_invalid_paths(paths: &[&str]) {
        for candidate in paths {
            assert!(path(candidate).is_err(), "{candidate}");
        }
    }

    fn assert_bounded_paths() {
        assert!(path(&format!("$.{}", "x".repeat(2048))).is_err());
        let too_deep = "$".to_owned() + &".x".repeat(33);
        assert!(path(&too_deep).is_err());
    }

    #[test]
    fn jsonpath_parser_accepts_fixed_paths() {
        assert_eq!(
            path("$.foo-bar[0]['quoted']/-").unwrap(),
            vec![
                Part::Key("foo-bar".into()),
                Part::Index(0),
                Part::Key("quoted".into()),
                Part::Append
            ],
        );
        assert!(path("$").unwrap().is_empty());
    }

    #[test]
    fn jsonpath_parser_rejects_dynamic_and_ambiguous_syntax() {
        assert_invalid_paths(&[
            "$..title",
            "$[*]",
            "$[-1]",
            "$[1.5]",
            "$['']",
            r#"$['a\b']"#,
            "$[\"a'b\"]",
            "$/--",
        ]);
        assert_bounded_paths();
    }

    #[test]
    fn patch_array_and_property() {
        let mut dashboard = json!({"uid":"cpu","version":4,"panels":[{"title":"old"}]});
        apply(
            &mut dashboard,
            &patch(PatchOp::Replace, "$.panels[0].title", Some(json!("CPU"))),
        )
        .unwrap();
        apply(
            &mut dashboard,
            &patch(PatchOp::Add, "$.panels/-", Some(json!({"title":"RAM"}))),
        )
        .unwrap();
        assert_eq!(
            get(&dashboard, &path("$.panels[1].title").unwrap()).unwrap(),
            "RAM"
        );
        assert!(apply(&mut dashboard, &patch(PatchOp::Remove, "$.version", None,)).is_err());
        assert!(path("$.panels[*]").is_err());
    }

    #[test]
    fn object_patch_rejects_non_objects_and_missing_properties() {
        let mut scalar = json!(1);
        assert!(apply_object_patch(&mut scalar, "key", &PatchOp::Add, Some(&json!(1))).is_err());
        let mut object = json!({});
        assert!(
            apply_object_patch(&mut object, "key", &PatchOp::Replace, Some(&json!(1))).is_err()
        );
        assert!(apply_object_patch(&mut object, "key", &PatchOp::Remove, None).is_err());
    }
}

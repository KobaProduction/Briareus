//! Dashboard app-platform API adaptation from upstream tools/dashboard.go.
use crate::grafana::{invalid, uid};
use briareus_hand_core::{HandError, JsonHttp};
use reqwest::Method;
use serde_json::{Value, json};
const GROUP: &str = "dashboard.grafana.app";

fn rank(v: &str) -> Option<(u8, u32)> {
    let tail = v.strip_prefix("v2")?;
    if tail.is_empty() {
        return Some((2, 0));
    }
    let (stability, number) = if let Some(n) = tail.strip_prefix("beta") {
        (1, n)
    } else if let Some(n) = tail.strip_prefix("alpha") {
        (0, n)
    } else {
        return None;
    };
    Some((stability, number.parse().ok()?))
}
fn conditional(v: &Value) -> bool {
    match v {
        Value::Object(m) => m
            .iter()
            .any(|(k, v)| (k == "conditionalRendering" && !v.is_null()) || conditional(v)),
        Value::Array(a) => a.iter().any(conditional),
        _ => false,
    }
}
fn convertible_row(i: usize, row: &Value) -> bool {
    let spec = &row["spec"];
    if row["kind"] != "RowsLayoutRow" || spec["layout"]["kind"] != "GridLayout" {
        return false;
    }
    if !spec.as_object().is_some_and(|m| {
        m.iter().all(|(k, v)| {
            matches!(
                k.as_str(),
                "title" | "collapse" | "repeat" | "layout" | "hideHeader"
            ) || v.is_null()
                || v == false
                || v.as_array().is_some_and(Vec::is_empty)
        })
    }) {
        return false;
    }
    spec["hideHeader"] != true
        || (i == 0 && spec["title"].as_str().unwrap_or("").is_empty() && spec["repeat"].is_null())
}
fn convertible_layout(layout: &Value) -> bool {
    layout.is_null()
        || (!conditional(layout)
            && match layout["kind"].as_str() {
                Some("GridLayout") => true,
                Some("RowsLayout") => layout["spec"]["rows"].as_array().is_some_and(|rows| {
                    rows.iter()
                        .enumerate()
                        .all(|(index, row)| convertible_row(index, row))
                }),
                _ => false,
            })
}

fn default_preferences(preferences: &Value) -> bool {
    preferences.is_null()
        || preferences.as_object().is_some_and(|prefs| {
            prefs.keys().all(|key| key == "layout")
                && (preferences["layout"].is_null()
                    || (preferences["layout"]["kind"] == "GridLayout"
                        && preferences["layout"]["spec"]["items"]
                            .as_array()
                            .is_none_or(Vec::is_empty)))
        })
}

fn lossy(spec: &Value) -> bool {
    !convertible_layout(&spec["layout"]) || !default_preferences(&spec["preferences"])
}
pub(crate) struct NativeDashboard {
    pub(crate) namespace: String,
    pub(crate) version: String,
    pub(crate) object: Value,
}
async fn versions(client: &JsonHttp) -> Result<Vec<String>, HandError> {
    match client.json(Method::GET, &["apis", GROUP], &[], None).await {
        Err(HandError::UpstreamStatus(404)) => Ok(vec![]),
        Err(e) => Err(e),
        Ok(v) => v["versions"]
            .as_array()
            .ok_or(HandError::InvalidResponse)?
            .iter()
            .map(|r| {
                r["version"]
                    .as_str()
                    .map(str::to_owned)
                    .ok_or(HandError::InvalidResponse)
            })
            .collect(),
    }
}
pub(crate) async fn namespace(client: &JsonHttp) -> Result<String, HandError> {
    let settings = client
        .json(Method::GET, &["api", "frontend", "settings"], &[], None)
        .await?;
    if let Some(ns) = settings["namespace"].as_str().filter(|s| !s.is_empty()) {
        uid(ns)?;
        return Ok(ns.to_owned());
    }
    let org = client.json(Method::GET, &["api", "org"], &[], None).await?;
    let id = org["id"]
        .as_u64()
        .filter(|n| *n > 0)
        .ok_or(HandError::InvalidResponse)?;
    Ok(if id == 1 {
        "default".into()
    } else {
        format!("org-{id}")
    })
}
async fn get(client: &JsonHttp, ns: &str, version: &str, id: &str) -> Result<Value, HandError> {
    let v = client
        .json(
            Method::GET,
            &["apis", GROUP, version, "namespaces", ns, "dashboards", id],
            &[],
            None,
        )
        .await
        .map_err(HandError::provider_rejection)?;
    if v["metadata"]["name"] != id
        || v["metadata"]["namespace"] != ns
        || v["apiVersion"] != format!("{GROUP}/{version}")
        || !v["spec"].is_object()
    {
        return Err(HandError::InvalidResponse);
    }
    Ok(v)
}
enum NativeVersion {
    Stored(String),
    Converted(String),
}

impl NativeVersion {
    fn name(&self) -> &str {
        match self {
            Self::Stored(version) | Self::Converted(version) => version,
        }
    }

    fn requires_conversion_check(&self) -> bool {
        matches!(self, Self::Converted(_))
    }

    fn into_name(self) -> String {
        match self {
            Self::Stored(version) | Self::Converted(version) => version,
        }
    }
}

fn best_native_version(versions: &[String]) -> Option<&str> {
    versions
        .iter()
        .filter(|version| rank(version).is_some())
        .max_by_key(|version| rank(version))
        .map(String::as_str)
}

async fn selected_native_version(
    client: &JsonHttp,
    namespace: &str,
    id: &str,
    served: &[String],
    best: &str,
) -> Result<NativeVersion, HandError> {
    if !served.iter().any(|version| version == "v1beta1") {
        return Ok(NativeVersion::Stored(best.to_owned()));
    }
    let classic = get(client, namespace, "v1beta1", id).await?;
    let stored = classic["status"]["conversion"]["storedVersion"]
        .as_str()
        .unwrap_or("");
    if !stored.starts_with("v2") {
        return Ok(NativeVersion::Converted(best.to_owned()));
    }
    if rank(stored).is_none() || !served.iter().any(|version| version == stored) {
        return Err(invalid("stored dashboard API version is unavailable"));
    }
    Ok(NativeVersion::Stored(stored.to_owned()))
}

pub(crate) async fn native_v2(
    client: &JsonHttp,
    id: &str,
) -> Result<Option<NativeDashboard>, HandError> {
    uid(id)?;
    let served = versions(client).await?;
    let Some(best) = best_native_version(&served) else {
        return Ok(None);
    };
    let ns = namespace(client).await?;
    let selected = selected_native_version(client, &ns, id, &served, best).await?;
    let stored = !selected.requires_conversion_check();
    let object = get(client, &ns, selected.name(), id).await?;
    if !stored && !lossy(&object["spec"]) {
        return Ok(None);
    }
    Ok(Some(NativeDashboard {
        namespace: ns,
        version: selected.into_name(),
        object,
    }))
}
pub(crate) struct NativeDashboardSave<'a> {
    pub dashboard: &'a Value,
    pub uid: Option<&'a str>,
    pub expected_resource_version: Option<&'a str>,
    pub overwrite: bool,
    pub folder_uid: Option<&'a str>,
    pub message: &'a str,
}

fn prepare_dashboard_spec(
    input: &Value,
    requested_uid: Option<&str>,
) -> Result<(Value, Option<String>), HandError> {
    let mut spec = input.clone();
    let map = spec
        .as_object_mut()
        .ok_or_else(|| invalid("dashboard object required"))?;
    let embedded = map
        .remove("uid")
        .and_then(|value| value.as_str().map(str::to_owned));
    let id = resolve_dashboard_uid(requested_uid, embedded)?;
    fill_defaults(&mut spec)?;
    Ok((spec, id))
}

fn resolve_dashboard_uid(
    requested_uid: Option<&str>,
    embedded: Option<String>,
) -> Result<Option<String>, HandError> {
    if requested_uid
        .zip(embedded.as_deref())
        .is_some_and(|(a, b)| a != b)
    {
        return Err(invalid("dashboard UID mismatch"));
    }
    let id = requested_uid.map(str::to_owned).or(embedded);
    if let Some(id) = &id {
        uid(id)?;
    }
    Ok(id)
}

fn create_dashboard_resource(
    version: &str,
    namespace: &str,
    spec: Value,
    id: Option<&str>,
    request: &NativeDashboardSave<'_>,
) -> Result<Value, HandError> {
    let mut object = json!({
        "apiVersion":format!("{GROUP}/{version}"), "kind":"Dashboard",
        "metadata":{"namespace":namespace}, "spec":spec,
    });
    if let Some(id) = id {
        object["metadata"]["name"] = json!(id);
    }
    annotations(&mut object, request.folder_uid, request.message)?;
    Ok(object)
}

fn validate_created_dashboard(
    result: &Value,
    requested_id: Option<&str>,
) -> Result<Value, HandError> {
    let actual = result["metadata"]["name"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    uid(actual)?;
    if requested_id.is_some_and(|id| id != actual) {
        return Err(HandError::InvalidResponse);
    }
    saved_response(result, actual)
}

fn expected_resource_version<'a>(request: &NativeDashboardSave<'a>) -> Result<&'a str, HandError> {
    request
        .expected_resource_version
        .filter(|value| !value.is_empty())
        .ok_or_else(|| invalid("replacement requires expectedResourceVersion"))
}

async fn create_v2(
    client: &JsonHttp,
    spec: Value,
    id: Option<&str>,
    request: &NativeDashboardSave<'_>,
) -> Result<Value, HandError> {
    let served = versions(client).await?;
    let version = best_native_version(&served)
        .ok_or_else(|| invalid("Grafana does not serve Dashboard API v2"))?;
    let ns = namespace(client).await?;
    let object = create_dashboard_resource(version, &ns, spec, id, request)?;
    let path = ["apis", GROUP, version, "namespaces", &ns, "dashboards"];
    let result = client.json(Method::POST, &path, &[], Some(&object)).await?;
    validate_created_dashboard(&result, id)
}

async fn replace_v2(
    client: &JsonHttp,
    spec: Value,
    id: &str,
    request: &NativeDashboardSave<'_>,
) -> Result<Value, HandError> {
    let expected = expected_resource_version(request)?;
    let mut native = native_v2(client, id)
        .await?
        .ok_or_else(|| invalid("cannot replace classic dashboard with v2"))?;
    if native.object["metadata"]["resourceVersion"].as_str() != Some(expected) {
        return Err(invalid(
            "dashboard resourceVersion mismatch; reload dashboard",
        ));
    }
    native.object["spec"] = spec;
    native
        .update(client, request.folder_uid, request.message)
        .await
}

/// Full v2 writes use the selected namespace and native resource version.
pub(crate) async fn save_v2(
    client: &JsonHttp,
    request: &NativeDashboardSave<'_>,
) -> Result<Value, HandError> {
    let (spec, id) = prepare_dashboard_spec(request.dashboard, request.uid)?;
    if request.overwrite {
        let id = id
            .as_deref()
            .ok_or_else(|| invalid("replacement requires UID"))?;
        return replace_v2(client, spec, id, request).await;
    }
    if request.expected_resource_version.is_some() {
        return Err(invalid(
            "expectedResourceVersion applies only to replacement",
        ));
    }
    create_v2(client, spec, id.as_deref(), request).await
}
fn dashboard_annotation_map(
    obj: &mut Value,
) -> Result<&mut serde_json::Map<String, Value>, HandError> {
    obj["metadata"]
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)?
        .entry("annotations")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)
}

fn annotations(obj: &mut Value, folder: Option<&str>, message: &str) -> Result<(), HandError> {
    if message.len() > 512 {
        return Err(invalid("dashboard message too long"));
    }
    if let Some(folder) = folder.filter(|s| !s.is_empty()) {
        uid(folder)?;
    }
    let ann = dashboard_annotation_map(obj)?;
    if let Some(folder) = folder {
        ann.insert("grafana.app/folder".into(), json!(folder));
    }
    if !message.is_empty() {
        ann.insert("grafana.app/message".into(), json!(message));
    }
    Ok(())
}
fn saved_response(v: &Value, id: &str) -> Result<Value, HandError> {
    if v["metadata"]["name"] != id {
        return Err(HandError::InvalidResponse);
    }
    Ok(
        json!({"uid":id,"status":"success","title":v["spec"]["title"],"version":v["metadata"]["generation"],"resourceVersion":v["metadata"]["resourceVersion"],"folderUid":v["metadata"]["annotations"]["grafana.app/folder"]}),
    )
}

impl NativeDashboard {
    pub(crate) fn response(&self) -> Value {
        let metadata = &self.object["metadata"];
        json!({
            "dashboard":self.object["spec"], "isV2":true, "apiVersion":self.version,
            "meta":{
                "folderUid":metadata["annotations"]["grafana.app/folder"],
                "version":metadata["generation"],
                "resourceVersion":metadata["resourceVersion"],
                "created":metadata["creationTimestamp"],
            },
        })
    }

    fn prepare_update(&mut self, folder: Option<&str>, message: &str) -> Result<String, HandError> {
        if self.object["metadata"]["resourceVersion"]
            .as_str()
            .is_none_or(str::is_empty)
        {
            return Err(invalid("dashboard resourceVersion is required"));
        }
        fill_defaults(&mut self.object["spec"])?;
        annotations(&mut self.object, folder, message)?;
        self.object["metadata"]["name"]
            .as_str()
            .map(str::to_owned)
            .ok_or(HandError::InvalidResponse)
    }

    fn update_path<'a>(&'a self, id: &'a str) -> Vec<&'a str> {
        vec![
            "apis",
            GROUP,
            &self.version,
            "namespaces",
            &self.namespace,
            "dashboards",
            id,
        ]
    }

    pub(crate) async fn update(
        mut self,
        client: &JsonHttp,
        folder: Option<&str>,
        message: &str,
    ) -> Result<Value, HandError> {
        let id = self.prepare_update(folder, message)?;
        let path = self.update_path(&id);
        let saved = client
            .json(Method::PUT, &path, &[], Some(&self.object))
            .await?;
        saved_response(&saved, &id)
    }
}

fn fill(v: &mut Value, keys: &[&str]) -> Result<(), HandError> {
    let m = v.as_object_mut().ok_or(HandError::InvalidResponse)?;
    for key in keys {
        if m.get(*key).is_none_or(Value::is_null) {
            m.insert(key.to_string(), json!([]));
        }
    }
    Ok(())
}
fn validate_dashboard_spec(spec: &Value) -> Result<(), HandError> {
    if spec["title"]
        .as_str()
        .is_none_or(|title| title.trim().is_empty() || title.len() > 256)
        || !spec["layout"].is_object()
        || !spec["elements"].is_object()
    {
        return Err(invalid("v2 title, layout and elements are required"));
    }
    Ok(())
}

fn fill_panel_defaults(element: &mut Value) -> Result<(), HandError> {
    fill(&mut element["spec"], &["links"])?;
    if element["spec"]["data"]["spec"].is_object() {
        fill(&mut element["spec"]["data"]["spec"], &["transformations"])?;
    }
    Ok(())
}

fn fill_element_defaults(spec: &mut Value) -> Result<(), HandError> {
    let elements = spec["elements"]
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)?;
    for element in elements.values_mut() {
        if element["kind"] == "Panel" {
            fill_panel_defaults(element)?;
        }
    }
    Ok(())
}

fn validate_dashboard_size(spec: &Value) -> Result<(), HandError> {
    if spec.to_string().len() > 1024 * 1024 {
        return Err(invalid("dashboard exceeds 1 MiB"));
    }
    Ok(())
}

fn fill_defaults(spec: &mut Value) -> Result<(), HandError> {
    validate_dashboard_spec(spec)?;
    fill(spec, &["links", "tags", "variables"])?;
    fill_element_defaults(spec)?;
    validate_dashboard_size(spec)
}
fn elements(spec: &Value) -> Result<Vec<(&str, &Value)>, HandError> {
    let map = spec["elements"]
        .as_object()
        .ok_or(HandError::InvalidResponse)?;
    if map.len() > 4096 {
        return Err(invalid("dashboard element count exceeds bounds"));
    }
    let mut rows = map.iter().map(|(k, v)| (k.as_str(), v)).collect::<Vec<_>>();
    rows.sort_by(|(ak, a), (bk, b)| {
        a["spec"]["id"]
            .as_i64()
            .cmp(&b["spec"]["id"].as_i64())
            .then(ak.cmp(bk))
    });
    Ok(rows)
}
fn element_visual_type<'a>(element: &'a Value, spec: &'a Value, kind: &str) -> &'a Value {
    if kind == "Panel" {
        &spec["vizConfig"]["group"]
    } else {
        &element["kind"]
    }
}

fn element_query_count(spec: &Value, kind: &str) -> Value {
    if kind == "Panel" {
        json!(
            spec["data"]["spec"]["queries"]
                .as_array()
                .map_or(0, Vec::len)
        )
    } else {
        Value::Null
    }
}

fn dashboard_element_summary(name: &str, element: &Value) -> Result<Value, HandError> {
    let spec = &element["spec"];
    if !spec.is_object() {
        return Err(HandError::InvalidResponse);
    }
    let kind = element["kind"].as_str().ok_or(HandError::InvalidResponse)?;
    Ok(json!({
        "id":spec["id"], "title":spec["title"], "description":spec["description"],
        "type":element_visual_type(element, spec, kind),
        "queryCount":element_query_count(spec, kind), "element":name,
    }))
}

fn dashboard_variables(spec: &Value) -> Vec<Value> {
    spec["variables"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|variable| {
            json!({
                "name":variable["spec"]["name"], "label":variable["spec"]["label"],
                "type":variable["kind"].as_str().unwrap_or("")
                    .trim_end_matches("Variable").to_lowercase(),
            })
        })
        .collect()
}

fn dashboard_time_settings(spec: &Value) -> Value {
    json!({
        "timeRange":{"from":spec["timeSettings"]["from"],"to":spec["timeSettings"]["to"]},
        "refresh":spec["timeSettings"]["autoRefresh"],
    })
}

fn dashboard_panel_summaries(spec: &Value) -> Result<Vec<Value>, HandError> {
    elements(spec)?
        .into_iter()
        .map(|(name, element)| dashboard_element_summary(name, element))
        .collect()
}

fn query_expression(body: &Value) -> Result<&str, HandError> {
    if !body.is_object() {
        return Err(HandError::InvalidResponse);
    }
    Ok(
        ["expr", "query", "rawSql", "target", "queryText", "rawQuery"]
            .iter()
            .find_map(|key| body[*key].as_str())
            .unwrap_or(""),
    )
}

fn native_panel_query(panel: &Value, query: &Value) -> Result<Value, HandError> {
    let model = &query["spec"]["query"];
    let body = &model["spec"];
    let expression = query_expression(body)?;
    Ok(json!({
        "title":panel["title"], "panelId":panel["id"], "query":expression,
        "datasource":{"uid":model["datasource"]["name"],"type":model["group"]},
        "refId":query["spec"]["refId"], "legendFormat":body["legendFormat"],
        "target":body,
    }))
}

fn native_panel_queries(panel: &Value) -> Result<Vec<Value>, HandError> {
    panel["data"]["spec"]["queries"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|query| native_panel_query(panel, query))
        .collect()
}

fn element_queries(element: &Value) -> Result<Option<Vec<Value>>, HandError> {
    let panel = &element["spec"];
    match element["kind"].as_str() {
        Some("LibraryPanel") => Ok(Some(vec![json!({
            "title":panel["title"], "panelId":panel["id"],
            "warning":"library panel query resolution not yet supported",
        })])),
        Some("Panel") => Ok(Some(native_panel_queries(panel)?)),
        _ => Ok(None),
    }
}

pub(crate) fn summary(data: &Value, id: &str) -> Result<Value, HandError> {
    let spec = &data["dashboard"];
    let panels = dashboard_panel_summaries(spec)?;
    let mut result = json!({
        "uid":id, "title":spec["title"], "description":spec["description"],
        "tags":spec["tags"], "panelCount":panels.len(), "panels":panels,
        "variables":dashboard_variables(spec), "isV2":true, "meta":data["meta"],
    });
    let time = dashboard_time_settings(spec);
    result["timeRange"] = time["timeRange"].clone();
    result["refresh"] = time["refresh"].clone();
    Ok(result)
}
fn append_matching_element(
    element: &Value,
    panel_id: Option<i64>,
    found: &mut bool,
    queries: &mut Vec<Value>,
) -> Result<(), HandError> {
    let panel = &element["spec"];
    if panel_id.is_some_and(|id| panel["id"].as_i64() != Some(id)) {
        return Ok(());
    }
    if let Some(mut rows) = element_queries(element)? {
        *found = true;
        queries.append(&mut rows);
    }
    Ok(())
}

pub(crate) fn panel_queries(data: &Value, panel_id: Option<i64>) -> Result<Value, HandError> {
    let mut queries = Vec::new();
    let mut found = false;
    for (_, element) in elements(&data["dashboard"])? {
        append_matching_element(element, panel_id, &mut found, &mut queries)?;
    }
    if panel_id.is_some() && !found {
        return Err(invalid("panel not found"));
    }
    Ok(json!(queries))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn detection_and_defaults() {
        assert!(!lossy(&json!({"layout":{"kind":"GridLayout"}})));
        assert!(lossy(&json!({"layout":{"kind":"AutoGridLayout"}})));
        assert!(lossy(
            &json!({"layout":{"kind":"GridLayout","spec":{"conditionalRendering":{}}}})
        ));
        assert!(rank("v2beta2") > rank("v2alpha9"));
        let mut v = json!({"title":"CPU","layout":{"kind":"AutoGridLayout"},"elements":{"panel-1":{"kind":"Panel","spec":{"data":{"spec":{}}}}}});
        fill_defaults(&mut v).unwrap();
        assert_eq!(v["links"], json!([]));
        assert_eq!(
            v["elements"]["panel-1"]["spec"]["data"]["spec"]["transformations"],
            json!([])
        );
    }
}

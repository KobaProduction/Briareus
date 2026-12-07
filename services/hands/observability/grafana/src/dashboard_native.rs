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
fn lossy(spec: &Value) -> bool {
    let layout = &spec["layout"];
    let convertible = layout.is_null()
        || (!conditional(layout)
            && match layout["kind"].as_str() {
                Some("GridLayout") => true,
                Some("RowsLayout") => layout["spec"]["rows"].as_array().is_some_and(|rows| {
                    rows.iter().enumerate().all(|(i, r)| convertible_row(i, r))
                }),
                _ => false,
            });
    let prefs = &spec["preferences"];
    let default_prefs = prefs.is_null()
        || prefs.as_object().is_some_and(|p| {
            p.keys().all(|k| k == "layout")
                && (prefs["layout"].is_null()
                    || (prefs["layout"]["kind"] == "GridLayout"
                        && prefs["layout"]["spec"]["items"]
                            .as_array()
                            .is_none_or(Vec::is_empty)))
        });
    !convertible || !default_prefs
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
pub(crate) async fn native_v2(
    client: &JsonHttp,
    id: &str,
) -> Result<Option<NativeDashboard>, HandError> {
    uid(id)?;
    let served = versions(client).await?;
    let Some(best) = served
        .iter()
        .filter(|v| rank(v).is_some())
        .max_by_key(|v| rank(v))
    else {
        return Ok(None);
    };
    let ns = namespace(client).await?;
    let (version, stored) = if served.iter().any(|v| v == "v1beta1") {
        let classic = get(client, &ns, "v1beta1", id).await?;
        let stored = classic["status"]["conversion"]["storedVersion"]
            .as_str()
            .unwrap_or("");
        if stored.starts_with("v2") {
            if rank(stored).is_none() || !served.iter().any(|v| v == stored) {
                return Err(invalid("stored dashboard API version is unavailable"));
            }
            (stored.to_owned(), true)
        } else {
            (best.clone(), false)
        }
    } else {
        (best.clone(), true)
    };
    let object = get(client, &ns, &version, id).await?;
    if !stored && !lossy(&object["spec"]) {
        return Ok(None);
    }
    Ok(Some(NativeDashboard {
        namespace: ns,
        version,
        object,
    }))
}
/// Full v2 writes use the selected namespace and native resource version.
pub(crate) async fn save_v2(
    client: &JsonHttp,
    input: &Value,
    id: Option<&str>,
    expected: Option<&str>,
    overwrite: bool,
    folder: Option<&str>,
    message: &str,
) -> Result<Value, HandError> {
    let mut spec = input.clone();
    let map = spec
        .as_object_mut()
        .ok_or_else(|| invalid("dashboard object required"))?;
    let embedded_id = map.remove("uid");
    let embedded_id = embedded_id.as_ref().and_then(Value::as_str);
    if id.zip(embedded_id).is_some_and(|(a, b)| a != b) {
        return Err(invalid("dashboard UID mismatch"));
    }
    let id = id.or(embedded_id);
    if let Some(id) = id {
        uid(id)?;
    }
    fill_defaults(&mut spec)?;
    if overwrite {
        let id = id.ok_or_else(|| invalid("replacement requires UID"))?;
        let expected = expected
            .filter(|v| !v.is_empty())
            .ok_or_else(|| invalid("replacement requires expectedResourceVersion"))?;
        let mut native = native_v2(client, id)
            .await?
            .ok_or_else(|| invalid("cannot replace classic dashboard with v2"))?;
        if native.object["metadata"]["resourceVersion"].as_str() != Some(expected) {
            return Err(invalid(
                "dashboard resourceVersion mismatch; reload dashboard",
            ));
        }
        native.object["spec"] = spec;
        return native.update(client, folder, message).await;
    }
    if expected.is_some() {
        return Err(invalid(
            "expectedResourceVersion applies only to replacement",
        ));
    }
    let served = versions(client).await?;
    let version = served
        .iter()
        .filter(|v| rank(v).is_some())
        .max_by_key(|v| rank(v))
        .ok_or_else(|| invalid("Grafana does not serve Dashboard API v2"))?;
    let ns = namespace(client).await?;
    let mut obj = json!({"apiVersion":format!("{GROUP}/{version}"),"kind":"Dashboard","metadata":{"namespace":ns},"spec":spec});
    if let Some(id) = id {
        obj["metadata"]["name"] = json!(id);
    }
    annotations(&mut obj, folder, message)?;
    // POST is create-only: an existing UID must yield conflict, never an update.
    let result = client
        .json(
            Method::POST,
            &["apis", GROUP, version, "namespaces", &ns, "dashboards"],
            &[],
            Some(&obj),
        )
        .await?;
    let actual = result["metadata"]["name"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    uid(actual)?;
    if id.is_some_and(|id| id != actual) {
        return Err(HandError::InvalidResponse);
    }
    saved_response(&result, actual)
}
fn annotations(obj: &mut Value, folder: Option<&str>, message: &str) -> Result<(), HandError> {
    if message.len() > 512 {
        return Err(invalid("dashboard message too long"));
    }
    if let Some(folder) = folder.filter(|s| !s.is_empty()) {
        uid(folder)?;
    }
    let ann = obj["metadata"]
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)?
        .entry("annotations")
        .or_insert_with(|| json!({}))
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)?;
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
        let m = &self.object["metadata"];
        json!({"dashboard":self.object["spec"],"isV2":true,"apiVersion":self.version,"meta":{"folderUid":m["annotations"]["grafana.app/folder"],"version":m["generation"],"resourceVersion":m["resourceVersion"],"created":m["creationTimestamp"]}})
    }
    pub(crate) async fn update(
        mut self,
        client: &JsonHttp,
        folder: Option<&str>,
        message: &str,
    ) -> Result<Value, HandError> {
        if self.object["metadata"]["resourceVersion"]
            .as_str()
            .is_none_or(str::is_empty)
        {
            return Err(invalid("dashboard resourceVersion is required"));
        }
        fill_defaults(&mut self.object["spec"])?;
        annotations(&mut self.object, folder, message)?;
        let id = self.object["metadata"]["name"]
            .as_str()
            .ok_or(HandError::InvalidResponse)?;
        let v = client
            .json(
                Method::PUT,
                &[
                    "apis",
                    GROUP,
                    &self.version,
                    "namespaces",
                    &self.namespace,
                    "dashboards",
                    id,
                ],
                &[],
                Some(&self.object),
            )
            .await?;
        saved_response(&v, id)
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
fn fill_defaults(spec: &mut Value) -> Result<(), HandError> {
    if spec["title"]
        .as_str()
        .is_none_or(|v| v.trim().is_empty() || v.len() > 256)
        || !spec["layout"].is_object()
        || !spec["elements"].is_object()
    {
        return Err(invalid("v2 title, layout and elements are required"));
    }
    fill(spec, &["links", "tags", "variables"])?;
    for element in spec["elements"]
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)?
        .values_mut()
    {
        if element["kind"] == "Panel" {
            fill(&mut element["spec"], &["links"])?;
            if element["spec"]["data"]["spec"].is_object() {
                fill(&mut element["spec"]["data"]["spec"], &["transformations"])?;
            }
        }
    }
    if spec.to_string().len() > 1024 * 1024 {
        return Err(invalid("dashboard exceeds 1 MiB"));
    }
    Ok(())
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
pub(crate) fn summary(data: &Value, id: &str) -> Result<Value, HandError> {
    let spec = &data["dashboard"];
    let mut panels = Vec::new();
    for (name, element) in elements(spec)? {
        let p = &element["spec"];
        if !p.is_object() {
            return Err(HandError::InvalidResponse);
        }
        let kind = element["kind"].as_str().ok_or(HandError::InvalidResponse)?;
        panels.push(json!({"id":p["id"],"title":p["title"],"description":p["description"],
            "type":if kind=="Panel"{&p["vizConfig"]["group"]}else{&element["kind"]},
            "queryCount":if kind=="Panel"{json!(p["data"]["spec"]["queries"].as_array().map_or(0,Vec::len))}else{Value::Null},
            "element":name}));
    }
    let variables=spec["variables"].as_array().into_iter().flatten().map(|v|json!({
        "name":v["spec"]["name"],"label":v["spec"]["label"],"type":v["kind"].as_str().unwrap_or("").trim_end_matches("Variable").to_lowercase()
    })).collect::<Vec<_>>();
    Ok(
        json!({"uid":id,"title":spec["title"],"description":spec["description"],"tags":spec["tags"],
        "panelCount":panels.len(),"panels":panels,"variables":variables,"isV2":true,"meta":data["meta"],
        "timeRange":{"from":spec["timeSettings"]["from"],"to":spec["timeSettings"]["to"]},"refresh":spec["timeSettings"]["autoRefresh"]}),
    )
}
pub(crate) fn panel_queries(data: &Value, panel_id: Option<i64>) -> Result<Value, HandError> {
    let mut queries = Vec::new();
    let mut found = false;
    for (_, element) in elements(&data["dashboard"])? {
        let p = &element["spec"];
        if panel_id.is_some_and(|id| p["id"].as_i64() != Some(id)) {
            continue;
        }
        match element["kind"].as_str() {
            Some("LibraryPanel") => {
                found = true;
                queries.push(json!({"title":p["title"],"panelId":p["id"],"warning":"library panel query resolution not yet supported"}));
            }
            Some("Panel") => {
                found = true;
                for pq in p["data"]["spec"]["queries"]
                    .as_array()
                    .into_iter()
                    .flatten()
                {
                    let q = &pq["spec"]["query"];
                    let body = &q["spec"];
                    if !body.is_object() {
                        return Err(HandError::InvalidResponse);
                    }
                    let expr = ["expr", "query", "rawSql", "target", "queryText", "rawQuery"]
                        .iter()
                        .find_map(|k| body[*k].as_str())
                        .unwrap_or("");
                    queries.push(json!({"title":p["title"],"panelId":p["id"],"query":expr,"datasource":{"uid":q["datasource"]["name"],"type":q["group"]},"refId":pq["spec"]["refId"],"legendFormat":body["legendFormat"],"target":body}));
                }
            }
            _ => {}
        }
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

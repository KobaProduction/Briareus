//! Native adaptation of upstream notebooks.go and provisioning.go.
use crate::{
    dashboard_native::namespace,
    grafana::{GrafanaApi, invalid, uid},
};
use briareus_hand_core::{AccountDirectory, HandError, JsonHttp};
use reqwest::{Method, Url};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::BTreeMap;
const GROUP: &str = "dashboard.grafana.app";
const VERSION: &str = "v2beta1";
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotebookList {
    pub account_id: String,
    pub limit: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotebookSearch {
    pub account_id: String,
    pub query: String,
    pub limit: Option<u32>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotebookGet {
    pub account_id: String,
    pub uid: String,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotebookCreate {
    pub account_id: String,
    pub title: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    pub cells: Vec<Cell>,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct Cell {
    pub kind: String,
    pub text: Option<String>,
    pub code: Option<String>,
    pub language: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotebookUpdate {
    pub account_id: String,
    pub uid: String,
    pub spec: Value,
    #[serde(rename = "expectedResourceVersion")]
    pub expected_resource_version: String,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct NotebookDelete {
    pub account_id: String,
    pub uid: String,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct ProvisioningFile {
    pub account_id: String,
    pub repo: String,
    pub path: String,
    #[serde(rename = "ref")]
    pub reference: Option<String>,
}
fn limit(n: Option<u32>) -> Result<String, HandError> {
    let n = n.unwrap_or(100);
    if !(1..=500).contains(&n) {
        return Err(invalid("limit must be 1..500"));
    }
    Ok(n.to_string())
}
fn make_spec(p: &NotebookCreate) -> Result<Value, HandError> {
    if p.title.trim().is_empty()
        || p.title.len() > 256
        || p.tags.len() > 50
        || p.tags.iter().any(|v| v.len() > 256)
        || p.cells.len() > 100
    {
        return Err(invalid("invalid notebook title, tags or cell count"));
    }
    let mut counts = BTreeMap::new();
    let mut elements = serde_json::Map::new();
    let mut cells = Vec::new();
    for cell in &p.cells {
        let kind = cell.kind.to_lowercase();
        let content = match kind.as_str() {
            "markdown" => {
                json!({"kind":"Markdown","spec":{"text":cell.text.as_deref().filter(|v|!v.trim().is_empty()&&v.len()<=65536).ok_or_else(||invalid("markdown text required"))?}})
            }
            "code" => {
                json!({"kind":"Code","spec":{"code":cell.code.as_deref().filter(|v|!v.trim().is_empty()&&v.len()<=65536).ok_or_else(||invalid("cell code required"))?,"language":cell.language.as_deref().unwrap_or("promql")}})
            }
            _ => return Err(invalid("cell kind must be markdown or code")),
        };
        let count = counts.entry(kind.clone()).or_insert(0);
        *count += 1;
        let name = format!("{kind}-{count}");
        elements.insert(
            name.clone(),
            json!({"kind":"Cell","spec":{"content":content}}),
        );
        cells.push(json!({"kind":"NotebookLayoutItem","spec":{"element":{"kind":"ElementReference","name":name},"source":"user"}}));
    }
    let spec = json!({"title":p.title,"tags":p.tags,"timeSettings":{"timezone":"browser","from":"now-6h","to":"now","autoRefresh":"","autoRefreshIntervals":["5s","10s","30s","1m","5m","15m","30m","1h","2h","1d"],"hideTimepicker":false,"fiscalYearStartMonth":0},"elements":elements,"layout":{"kind":"NotebookLayout","spec":{"cells":cells}}});
    validate_spec(&spec)?;
    Ok(spec)
}
fn validate_spec(v: &Value) -> Result<(), HandError> {
    if v["title"].as_str().is_none_or(|v| v.trim().is_empty())
        || v["layout"]["kind"] != "NotebookLayout"
        || !v["elements"].is_object()
        || !v["layout"]["spec"]["cells"].is_array()
        || v.to_string().len() > 1024 * 1024
    {
        return Err(invalid("complete NotebookLayout spec required, <=1 MiB"));
    }
    Ok(())
}
async fn request(
    c: &JsonHttp,
    ns: &str,
    method: Method,
    tail: &[&str],
    q: &[(&str, &str)],
    body: Option<&Value>,
) -> Result<Value, HandError> {
    let mut path = vec!["apis", GROUP, VERSION, "namespaces", ns, "notebooks"];
    path.extend_from_slice(tail);
    c.json(method, &path, q, body).await
}
fn safe_url(s: &str) -> Option<String> {
    let u = Url::parse(s).ok()?;
    if !matches!(u.scheme(), "http" | "https")
        || !u.username().is_empty()
        || u.password().is_some()
        || u.query().is_some()
        || u.fragment().is_some()
    {
        return None;
    }
    Some(u.to_string())
}
impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn notebooks(&self, p: &NotebookList) -> Result<Value, HandError> {
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        let data = request(
            &c,
            &ns,
            Method::GET,
            &[],
            &[("limit", &limit(p.limit)?)],
            None,
        )
        .await?;
        let rows = data["items"].as_array().ok_or(HandError::InvalidResponse)?;
        Ok(
            json!({"notebooks":rows.iter().map(|r|json!({"uid":r["metadata"]["name"],"title":r["spec"]["title"],"tags":r["spec"]["tags"],"cellCount":r["spec"]["layout"]["spec"]["cells"].as_array().map_or(0,Vec::len),"createdAt":r["metadata"]["creationTimestamp"]})).collect::<Vec<_>>(),"truncated":data["metadata"]["continue"].as_str().is_some_and(|s|!s.is_empty())}),
        )
    }
    pub async fn search_notebooks(&self, p: &NotebookSearch) -> Result<Value, HandError> {
        if p.query.trim().is_empty() || p.query.len() > 512 {
            return Err(invalid("query required"));
        }
        limit(p.limit)?;
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        let body = json!({"apiVersion":"search.grafana.app/v0alpha1","kind":"SearchQuery","fields":["title","tags"],"where":{"text":{"value":p.query}},"limit":p.limit.unwrap_or(100)});
        let data = request(&c, &ns, Method::POST, &["search"], &[], Some(&body)).await?;
        let rows = data["items"].as_array().ok_or(HandError::InvalidResponse)?;
        Ok(json!(rows.iter().map(|r|json!({"uid":r["resource"]["name"],"title":r["fields"]["title"],"tags":r["fields"]["tags"]})).collect::<Vec<_>>()))
    }
    pub async fn notebook(&self, p: &NotebookGet) -> Result<Value, HandError> {
        uid(&p.uid)?;
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        request(&c, &ns, Method::GET, &[&p.uid], &[], None).await
    }
    pub async fn create_notebook(&self, p: &NotebookCreate) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        let spec = make_spec(p)?;
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        let body = json!({"apiVersion":format!("{GROUP}/{VERSION}"),"kind":"Notebook","metadata":{"generateName":"notebook-","namespace":ns},"spec":spec});
        request(&c, &ns, Method::POST, &[], &[], Some(&body)).await
    }
    pub async fn update_notebook(&self, p: &NotebookUpdate) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        uid(&p.uid)?;
        validate_spec(&p.spec)?;
        if p.expected_resource_version.is_empty() {
            return Err(invalid("expectedResourceVersion required"));
        }
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        let old = request(&c, &ns, Method::GET, &[&p.uid], &[], None).await?;
        if old["metadata"]["name"] != p.uid
            || old["metadata"]["namespace"] != ns
            || old["metadata"]["resourceVersion"] != p.expected_resource_version
        {
            return Err(invalid("notebook identity or resourceVersion mismatch"));
        }
        let body = json!({"apiVersion":format!("{GROUP}/{VERSION}"),"kind":"Notebook","metadata":old["metadata"],"spec":p.spec});
        request(&c, &ns, Method::PUT, &[&p.uid], &[], Some(&body)).await
    }
    pub async fn delete_notebook(&self, p: &NotebookDelete) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        uid(&p.uid)?;
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        request(&c, &ns, Method::DELETE, &[&p.uid], &[], None).await?;
        Ok(json!({"status":"deleted","uid":p.uid}))
    }
    pub async fn provisioning_repositories(&self, account: &str) -> Result<Value, HandError> {
        let c = self.client(account).await?;
        let ns = namespace(&c).await?;
        let data = c
            .json(
                Method::GET,
                &[
                    "apis",
                    "provisioning.grafana.app",
                    "v0alpha1",
                    "namespaces",
                    &ns,
                    "repositories",
                ],
                &[],
                None,
            )
            .await?;
        let rows = data["items"].as_array().ok_or(HandError::InvalidResponse)?;
        Ok(json!(rows.iter().map(|r|{
            let s=&r["spec"];let kind=s["type"].as_str().unwrap_or("");
            let config=if matches!(kind,"git"|"github"|"local"){&s[kind]}else{&Value::Null};
            json!({"name":r["metadata"]["name"],"title":s["title"],"type":kind,"url":config["url"].as_str().and_then(safe_url),"branch":config["branch"],"path":config["path"],"syncEnabled":s["sync"]["enabled"],"workflows":s["workflows"],"healthy":r["status"]["health"]["healthy"],"syncState":r["status"]["sync"]["state"]})
        }).collect::<Vec<_>>()))
    }
    pub async fn provisioning_validate(&self, p: &ProvisioningFile) -> Result<Value, HandError> {
        uid(&p.repo)?;
        if p.path.is_empty()
            || p.path.len() > 2048
            || p.path.contains(['\\', '%'])
            || p.path
                .split('/')
                .any(|s| s.is_empty() || matches!(s, "." | "..") || s.chars().any(char::is_control))
        {
            return Err(invalid("invalid repository-relative file path"));
        }
        if p.reference
            .as_ref()
            .is_some_and(|r| r.len() > 512 || r.chars().any(char::is_control))
        {
            return Err(invalid("invalid git ref"));
        }
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        let mut path = vec![
            "apis",
            "provisioning.grafana.app",
            "v0alpha1",
            "namespaces",
            &ns,
            "repositories",
            &p.repo,
            "files",
        ];
        path.extend(p.path.split('/'));
        let q = p
            .reference
            .as_deref()
            .map(|r| vec![("ref", r)])
            .unwrap_or_default();
        let data = c.json(Method::GET, &path, &q, None).await?;
        if !data["resource"].is_object() {
            return Err(HandError::InvalidResponse);
        }
        let errors = match data.get("errors") {
            None | Some(Value::Null) => Vec::new(),
            Some(v) => v.as_array().cloned().ok_or(HandError::InvalidResponse)?,
        };
        Ok(
            json!({"valid":errors.is_empty(),"action":data["resource"]["action"],"type":data["resource"]["type"],"errors":errors.iter().map(|_|json!({"message":"provider reported a validation issue"})).collect::<Vec<_>>()}),
        )
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn notebook_order() {
        let p:NotebookCreate=serde_json::from_value(json!({"account_id":"a","title":"T","cells":[{"kind":"markdown","text":"hello"},{"kind":"code","code":"up"}]})).unwrap();
        let s = make_spec(&p).unwrap();
        assert_eq!(
            s["layout"]["spec"]["cells"][1]["spec"]["element"]["name"],
            "code-1"
        );
    }
}

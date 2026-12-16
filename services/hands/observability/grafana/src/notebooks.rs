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
fn validate_notebook_create(input: &NotebookCreate) -> Result<(), HandError> {
    if input.title.trim().is_empty()
        || input.title.len() > 256
        || input.tags.len() > 50
        || input.tags.iter().any(|tag| tag.len() > 256)
        || input.cells.len() > 100
    {
        return Err(invalid("invalid notebook title, tags or cell count"));
    }
    Ok(())
}

fn notebook_cell_content(cell: &Cell) -> Result<Value, HandError> {
    match cell.kind.to_lowercase().as_str() {
        "markdown" => Ok(json!({
            "kind":"Markdown",
            "spec":{"text":cell.text.as_deref()
                .filter(|value| !value.trim().is_empty() && value.len() <= 65536)
                .ok_or_else(|| invalid("markdown text required"))?},
        })),
        "code" => Ok(json!({
            "kind":"Code",
            "spec":{
                "code":cell.code.as_deref()
                    .filter(|value| !value.trim().is_empty() && value.len() <= 65536)
                    .ok_or_else(|| invalid("cell code required"))?,
                "language":cell.language.as_deref().unwrap_or("promql"),
            },
        })),
        _ => Err(invalid("cell kind must be markdown or code")),
    }
}

fn append_notebook_cell(
    cell: &Cell,
    counts: &mut BTreeMap<String, usize>,
    elements: &mut serde_json::Map<String, Value>,
    layout: &mut Vec<Value>,
) -> Result<(), HandError> {
    let kind = cell.kind.to_lowercase();
    let content = notebook_cell_content(cell)?;
    let count = counts.entry(kind.clone()).or_insert(0);
    *count += 1;
    let name = format!("{kind}-{count}");
    elements.insert(
        name.clone(),
        json!({"kind":"Cell","spec":{"content":content}}),
    );
    layout.push(notebook_layout_item(&name));
    Ok(())
}

fn notebook_layout_item(name: &str) -> Value {
    json!({
        "kind":"NotebookLayoutItem",
        "spec":{"element":{"kind":"ElementReference","name":name},"source":"user"},
    })
}

fn notebook_elements(
    cells: &[Cell],
) -> Result<(serde_json::Map<String, Value>, Vec<Value>), HandError> {
    let mut counts = BTreeMap::new();
    let mut elements = serde_json::Map::new();
    let mut layout = Vec::new();
    for cell in cells {
        append_notebook_cell(cell, &mut counts, &mut elements, &mut layout)?;
    }
    Ok((elements, layout))
}

fn make_spec(input: &NotebookCreate) -> Result<Value, HandError> {
    validate_notebook_create(input)?;
    let (elements, cells) = notebook_elements(&input.cells)?;
    let spec = json!({
        "title":input.title, "tags":input.tags,
        "timeSettings":{
            "timezone":"browser","from":"now-6h","to":"now","autoRefresh":"",
            "autoRefreshIntervals":["5s","10s","30s","1m","5m","15m","30m","1h","2h","1d"],
            "hideTimepicker":false,"fiscalYearStartMonth":0,
        },
        "elements":elements,
        "layout":{"kind":"NotebookLayout","spec":{"cells":cells}},
    });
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
struct NotebookRequest<'a> {
    namespace: &'a str,
    method: Method,
    tail: &'a [&'a str],
    query: &'a [(&'a str, &'a str)],
    body: Option<&'a Value>,
}

async fn request(client: &JsonHttp, request: &NotebookRequest<'_>) -> Result<Value, HandError> {
    let mut path = vec![
        "apis",
        GROUP,
        VERSION,
        "namespaces",
        request.namespace,
        "notebooks",
    ];
    path.extend_from_slice(request.tail);
    client
        .json(request.method.clone(), &path, request.query, request.body)
        .await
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
fn validate_notebook_update(input: &NotebookUpdate) -> Result<(), HandError> {
    uid(&input.uid)?;
    validate_spec(&input.spec)?;
    if input.expected_resource_version.is_empty() {
        return Err(invalid("expectedResourceVersion required"));
    }
    Ok(())
}

fn validate_notebook_identity(
    current: &Value,
    uid: &str,
    namespace: &str,
    resource_version: &str,
) -> Result<(), HandError> {
    if current["metadata"]["name"] != uid
        || current["metadata"]["namespace"] != namespace
        || current["metadata"]["resourceVersion"] != resource_version
    {
        return Err(invalid("notebook identity or resourceVersion mismatch"));
    }
    Ok(())
}

fn notebook_update_resource(current: &Value, input: &NotebookUpdate) -> Value {
    json!({
        "apiVersion":format!("{GROUP}/{VERSION}"), "kind":"Notebook",
        "metadata":current["metadata"], "spec":input.spec,
    })
}

fn repository_projection(repository: &Value) -> Value {
    let spec = &repository["spec"];
    let kind = spec["type"].as_str().unwrap_or("");
    let config = matches!(kind, "git" | "github" | "local").then(|| &spec[kind]);
    json!({
        "name":repository["metadata"]["name"],
        "title":spec["title"],
        "type":kind,
        "url":config.and_then(|value| value["url"].as_str()).and_then(safe_url),
        "branch":config.map_or(Value::Null, |value| value["branch"].clone()),
        "path":config.map_or(Value::Null, |value| value["path"].clone()),
        "syncEnabled":spec["sync"]["enabled"],
        "workflows":spec["workflows"],
        "healthy":repository["status"]["health"]["healthy"],
        "syncState":repository["status"]["sync"]["state"],
    })
}

fn repository_list(response: &Value) -> Result<Value, HandError> {
    let rows = response["items"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    Ok(json!(
        rows.iter().map(repository_projection).collect::<Vec<_>>()
    ))
}

fn notebook_search_body(input: &NotebookSearch) -> Value {
    json!({
        "apiVersion":"search.grafana.app/v0alpha1", "kind":"SearchQuery",
        "fields":["title","tags"], "where":{"text":{"value":input.query}},
        "limit":input.limit.unwrap_or(100),
    })
}

fn notebook_search_results(response: &Value) -> Result<Value, HandError> {
    let rows = response["items"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    Ok(json!(
        rows.iter()
            .map(|row| json!({
                "uid":row["resource"]["name"], "title":row["fields"]["title"],
                "tags":row["fields"]["tags"],
            }))
            .collect::<Vec<_>>()
    ))
}

async fn read_notebook(client: &JsonHttp, namespace: &str, uid: &str) -> Result<Value, HandError> {
    request(
        client,
        &NotebookRequest {
            namespace,
            method: Method::GET,
            tail: &[uid],
            query: &[],
            body: None,
        },
    )
    .await
}

async fn write_notebook(
    client: &JsonHttp,
    namespace: &str,
    uid: &str,
    body: &Value,
) -> Result<Value, HandError> {
    request(
        client,
        &NotebookRequest {
            namespace,
            method: Method::PUT,
            tail: &[uid],
            query: &[],
            body: Some(body),
        },
    )
    .await
}

fn validate_repository_relative_path(path: &str) -> Result<(), HandError> {
    let invalid_path = path.is_empty()
        || path.len() > 2048
        || path.contains(['\\', '%'])
        || path.split('/').any(|segment| {
            segment.is_empty()
                || matches!(segment, "." | "..")
                || segment.chars().any(char::is_control)
        });
    if invalid_path {
        return Err(invalid("invalid repository-relative file path"));
    }
    Ok(())
}

fn validate_git_reference(reference: Option<&str>) -> Result<(), HandError> {
    if reference.is_some_and(|value| value.len() > 512 || value.chars().any(char::is_control)) {
        return Err(invalid("invalid git ref"));
    }
    Ok(())
}

fn validate_provisioning_file(input: &ProvisioningFile) -> Result<(), HandError> {
    uid(&input.repo)?;
    validate_repository_relative_path(&input.path)?;
    validate_git_reference(input.reference.as_deref())
}

fn provisioning_file_path<'a>(namespace: &'a str, input: &'a ProvisioningFile) -> Vec<&'a str> {
    let mut path = vec![
        "apis",
        "provisioning.grafana.app",
        "v0alpha1",
        "namespaces",
        namespace,
        "repositories",
        &input.repo,
        "files",
    ];
    path.extend(input.path.split('/'));
    path
}

fn provisioning_validation_result(response: &Value) -> Result<Value, HandError> {
    if !response["resource"].is_object() {
        return Err(HandError::InvalidResponse);
    }
    let errors = match response.get("errors") {
        None | Some(Value::Null) => Vec::new(),
        Some(value) => value
            .as_array()
            .cloned()
            .ok_or(HandError::InvalidResponse)?,
    };
    Ok(json!({
        "valid":errors.is_empty(), "action":response["resource"]["action"],
        "type":response["resource"]["type"],
        "errors":errors.iter().map(|_| json!({
            "message":"provider reported a validation issue",
        })).collect::<Vec<_>>(),
    }))
}

fn validate_notebook_search(input: &NotebookSearch) -> Result<(), HandError> {
    if input.query.trim().is_empty() || input.query.len() > 512 {
        return Err(invalid("query required"));
    }
    limit(input.limit).map(|_| ())
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub async fn notebooks(&self, p: &NotebookList) -> Result<Value, HandError> {
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        let data = request(
            &c,
            &NotebookRequest {
                namespace: &ns,
                method: Method::GET,
                tail: &[],
                query: &[("limit", &limit(p.limit)?)],
                body: None,
            },
        )
        .await?;
        let rows = data["items"].as_array().ok_or(HandError::InvalidResponse)?;
        Ok(
            json!({"notebooks":rows.iter().map(|r|json!({"uid":r["metadata"]["name"],"title":r["spec"]["title"],"tags":r["spec"]["tags"],"cellCount":r["spec"]["layout"]["spec"]["cells"].as_array().map_or(0,Vec::len),"createdAt":r["metadata"]["creationTimestamp"]})).collect::<Vec<_>>(),"truncated":data["metadata"]["continue"].as_str().is_some_and(|s|!s.is_empty())}),
        )
    }
    pub async fn search_notebooks(&self, input: &NotebookSearch) -> Result<Value, HandError> {
        validate_notebook_search(input)?;
        let client = self.client(&input.account_id).await?;
        let ns = namespace(&client).await?;
        let body = notebook_search_body(input);
        let response = request(
            &client,
            &NotebookRequest {
                namespace: &ns,
                method: Method::POST,
                tail: &["search"],
                query: &[],
                body: Some(&body),
            },
        )
        .await?;
        notebook_search_results(&response)
    }
    pub async fn notebook(&self, p: &NotebookGet) -> Result<Value, HandError> {
        uid(&p.uid)?;
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        request(
            &c,
            &NotebookRequest {
                namespace: &ns,
                method: Method::GET,
                tail: &[&p.uid],
                query: &[],
                body: None,
            },
        )
        .await
    }
    pub async fn create_notebook(&self, p: &NotebookCreate) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        let spec = make_spec(p)?;
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        let body = json!({"apiVersion":format!("{GROUP}/{VERSION}"),"kind":"Notebook","metadata":{"generateName":"notebook-","namespace":ns},"spec":spec});
        request(
            &c,
            &NotebookRequest {
                namespace: &ns,
                method: Method::POST,
                tail: &[],
                query: &[],
                body: Some(&body),
            },
        )
        .await
    }
    pub async fn update_notebook(&self, input: &NotebookUpdate) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        validate_notebook_update(input)?;
        let client = self.client(&input.account_id).await?;
        let ns = namespace(&client).await?;
        let current = read_notebook(&client, &ns, &input.uid).await?;
        validate_notebook_identity(&current, &input.uid, &ns, &input.expected_resource_version)?;
        let body = notebook_update_resource(&current, input);
        write_notebook(&client, &ns, &input.uid, &body).await
    }
    pub async fn delete_notebook(&self, p: &NotebookDelete) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        uid(&p.uid)?;
        let c = self.client(&p.account_id).await?;
        let ns = namespace(&c).await?;
        request(
            &c,
            &NotebookRequest {
                namespace: &ns,
                method: Method::DELETE,
                tail: &[&p.uid],
                query: &[],
                body: None,
            },
        )
        .await?;
        Ok(json!({"status":"deleted","uid":p.uid}))
    }
    pub async fn provisioning_repositories(&self, account: &str) -> Result<Value, HandError> {
        let client = self.client(account).await?;
        let ns = namespace(&client).await?;
        let response = client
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
        repository_list(&response)
    }
    pub async fn provisioning_validate(
        &self,
        input: &ProvisioningFile,
    ) -> Result<Value, HandError> {
        validate_provisioning_file(input)?;
        let client = self.client(&input.account_id).await?;
        let ns = namespace(&client).await?;
        let path = provisioning_file_path(&ns, input);
        let query = input
            .reference
            .as_deref()
            .map(|reference| vec![("ref", reference)])
            .unwrap_or_default();
        let response = client.json(Method::GET, &path, &query, None).await?;
        provisioning_validation_result(&response)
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

    fn provisioning_file() -> ProvisioningFile {
        ProvisioningFile {
            account_id: "grafana".into(),
            repo: "operations".into(),
            path: "dashboards/cpu.json".into(),
            reference: Some("main".into()),
        }
    }

    #[test]
    fn provisioning_file_rejects_traversal_and_unsafe_references() {
        let mut input = provisioning_file();
        assert!(validate_provisioning_file(&input).is_ok());
        for path in [
            "../secret.json",
            "dashboards//cpu.json",
            "dashboards/%2e%2e/cpu.json",
            "dashboards\\cpu.json",
        ] {
            input.path = path.into();
            assert!(validate_provisioning_file(&input).is_err());
        }
        input.path = "dashboards/cpu.json".into();
        input.reference = Some("main\n".into());
        assert!(validate_provisioning_file(&input).is_err());
    }

    #[test]
    fn repository_projection_never_returns_credentialed_urls() {
        let repository = json!({
            "metadata":{"name":"operations"},
            "spec":{
                "type":"git",
                "title":"Operations",
                "git":{"url":"https://operator:secret@example.test/repo","branch":"main","path":"dashboards"},
                "sync":{"enabled":true},
                "workflows":[]
            },
            "status":{"health":{"healthy":true},"sync":{"state":"success"}}
        });
        let projection = repository_projection(&repository);
        assert!(projection["url"].is_null());
        assert_eq!(projection["branch"], "main");
        assert_eq!(projection["path"], "dashboards");
    }
}

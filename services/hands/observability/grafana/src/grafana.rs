use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ProviderHttpCache, http::ProviderRequestHeaders,
};
use reqwest::Method;
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Deserialize, JsonSchema)]
pub struct AccountSelector {
    pub account_id: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct Uid {
    pub account_id: String,
    pub uid: String,
}
#[derive(Deserialize, JsonSchema)]
pub struct Search {
    pub account_id: String,
    #[serde(default)]
    pub query: String,
    #[serde(default = "one")]
    pub page: u32,
    #[serde(default = "fifty")]
    pub limit: u32,
    #[serde(default, rename = "folderUid")]
    pub folder_uid: String,
    #[serde(default)]
    pub tag: Vec<String>,
    #[serde(default)]
    pub starred: bool,
}
fn one() -> u32 {
    1
}
fn fifty() -> u32 {
    50
}
fn thousand() -> u32 {
    1000
}
#[derive(Deserialize, JsonSchema)]
pub struct MetricQuery {
    pub account_id: String,
    pub datasource_uid: String,
    pub expression: String,
    pub start_ms: i64,
    pub end_ms: i64,
    #[serde(default = "thousand")]
    pub max_points: u32,
    #[serde(default)]
    pub instant: bool,
    pub step_ms: Option<i64>,
    pub direction: Option<String>,
}
#[derive(Deserialize, JsonSchema)]
pub struct DashboardWrite {
    pub dashboard: Value,
    pub folder_uid: String,
    #[serde(default)]
    pub message: String,
    #[serde(default)]
    pub confirm: bool,
}
#[derive(Deserialize, JsonSchema)]
pub struct FolderWrite {
    pub account_id: String,
    pub title: String,
    #[serde(default)]
    pub confirm: bool,
    pub uid: Option<String>,
    #[serde(rename = "parentUid")]
    pub parent_uid: Option<String>,
}

pub struct GrafanaApi<D> {
    directory: D,
    clients: ProviderHttpCache,
}
pub(crate) fn invalid(message: &str) -> HandError {
    HandError::Invalid(message.into())
}
pub(crate) fn uid(value: &str) -> Result<(), HandError> {
    if value.is_empty()
        || value.len() > 128
        || !value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
    {
        return Err(invalid("invalid Grafana UID"));
    }
    Ok(())
}
pub(crate) fn metadata(data: &Value) -> Result<Value, HandError> {
    let source = data.as_object().ok_or(HandError::InvalidResponse)?;
    let fields = [
        "id",
        "uid",
        "name",
        "type",
        "typeName",
        "access",
        "isDefault",
        "readOnly",
    ];
    Ok(Value::Object(
        fields
            .iter()
            .filter_map(|k| source.get(*k).map(|v| (k.to_string(), v.clone())))
            .collect(),
    ))
}
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum ClientMode {
    Standard,
    Editable,
    UncachedQuery,
    Assistant,
}

impl ClientMode {
    fn cache_key(self) -> &'static str {
        match self {
            Self::Standard => "grafana-bearer",
            Self::Editable => "grafana-editable",
            Self::UncachedQuery => "grafana-query-uncached",
            Self::Assistant => "grafana-assistant",
        }
    }

    fn headers(self) -> reqwest::header::HeaderMap {
        use reqwest::header::{HeaderMap, HeaderValue};
        let mut headers = HeaderMap::new();
        match self {
            Self::Editable => {
                headers.insert("X-Disable-Provenance", HeaderValue::from_static("true"));
            }
            Self::UncachedQuery => {
                headers.insert("X-Cache-Skip", HeaderValue::from_static("true"));
            }
            Self::Assistant => {
                headers.insert("X-App-Source", HeaderValue::from_static("briareus"));
            }
            Self::Standard => {}
        }
        headers
    }
}

fn verify_grafana_account(account: &briareus_hand_core::ResolvedAccount) -> Result<(), HandError> {
    if account.provider != "grafana" || account.auth_type != "grafana_service_token" {
        return Err(HandError::AccountUnavailable);
    }
    Ok(())
}

fn provider_http_client(
    account: &briareus_hand_core::ResolvedAccount,
    mode: ClientMode,
) -> Result<JsonHttp, HandError> {
    JsonHttp::with_headers(
        &account.base_url,
        ProviderRequestHeaders::new("Authorization", &format!("Bearer {}", account.credential))
            .with_defaults(mode.headers()),
        account.verify_tls,
        account.ca_cert_pem.as_deref(),
    )
    .map(|client| client.with_provider_scope("grafana"))
}

fn oncall_endpoint(
    account: &briareus_hand_core::ResolvedAccount,
    settings: &Value,
) -> Result<reqwest::Url, HandError> {
    let candidate = settings["jsonData"]["onCallApiUrl"]
        .as_str()
        .ok_or(HandError::InvalidResponse)?;
    crate::oncall::same_origin_endpoint(&account.base_url, candidate)
}

fn oncall_http_client(
    account: &briareus_hand_core::ResolvedAccount,
    endpoint: &reqwest::Url,
) -> Result<JsonHttp, HandError> {
    let mut headers = reqwest::header::HeaderMap::new();
    let value = reqwest::header::HeaderValue::from_str(&account.base_url)
        .map_err(|_| HandError::Configuration)?;
    headers.insert("X-Grafana-URL", value);
    JsonHttp::with_headers(
        endpoint.as_str(),
        ProviderRequestHeaders::new("Authorization", &account.credential).with_defaults(headers),
        account.verify_tls,
        account.ca_cert_pem.as_deref(),
    )
    .map(|client| client.with_provider_scope("grafana"))
}

fn validate_search(input: &Search) -> Result<(), HandError> {
    if input.query.len() > 512
        || input.page == 0
        || !(1..=100).contains(&input.limit)
        || input.tag.len() > 50
        || input.tag.iter().any(|tag| tag.len() > 256)
    {
        return Err(invalid(
            "search requires page >= 1, limit 1..100, bounded query and tags",
        ));
    }
    if !input.folder_uid.is_empty() {
        uid(&input.folder_uid)?;
    }
    Ok(())
}

fn search_params<'a>(
    input: &'a Search,
    page: &'a str,
    limit: &'a str,
) -> Vec<(&'static str, &'a str)> {
    let mut params = vec![
        ("type", "dash-db"),
        ("query", input.query.as_str()),
        ("page", page),
        ("limit", limit),
    ];
    if !input.folder_uid.is_empty() {
        params.push(("folderUIDs", &input.folder_uid));
    }
    if input.starred {
        params.push(("starred", "true"));
    }
    params.extend(input.tag.iter().map(|tag| ("tag", tag.as_str())));
    params
}

async fn validated_classic_dashboard_id(
    client: &JsonHttp,
    input: &DashboardWrite,
    id: &str,
) -> Result<Value, HandError> {
    if crate::dashboard_native::native_v2(client, id)
        .await?
        .is_some()
    {
        return Err(invalid(
            "refusing to overwrite a native v2 dashboard with classic JSON",
        ));
    }
    let current = client
        .json(Method::GET, &["api", "dashboards", "uid", id], &[], None)
        .await?;
    let saved = &current["dashboard"];
    if saved.get("elements").is_some() || saved.get("layout").is_some() {
        return Err(invalid("v2 dashboard updates are not yet supported"));
    }
    verify_dashboard_identity(saved, input, id)?;
    Ok(saved["id"].clone())
}

fn verify_dashboard_identity(
    saved: &Value,
    input: &DashboardWrite,
    id: &str,
) -> Result<(), HandError> {
    if saved["uid"].as_str() != Some(id)
        || saved["version"] != input.dashboard["version"]
        || saved["id"].as_u64().is_none_or(|value| value == 0)
        || input
            .dashboard
            .get("id")
            .is_some_and(|value| !value.is_null() && value != &saved["id"])
    {
        return Err(invalid(
            "dashboard identity or version mismatch; reload the dashboard",
        ));
    }
    Ok(())
}

impl<D: AccountDirectory> GrafanaApi<D> {
    pub fn new(directory: D, capacity: usize) -> Self {
        Self {
            directory,
            clients: ProviderHttpCache::new(capacity),
        }
    }
    pub async fn sources(&self) -> Result<Value, HandError> {
        self.directory.sources().await
    }
    pub async fn connection(&self, account_id: &str) -> Result<Value, HandError> {
        Ok(self.directory.resolve(account_id).await?.public())
    }
    pub(crate) async fn client(
        &self,
        account_id: &str,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        self.client_variant(account_id, ClientMode::Standard).await
    }
    pub(crate) async fn client_for_write(
        &self,
        account_id: &str,
        disable_provenance: bool,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        let mode = if disable_provenance {
            ClientMode::Editable
        } else {
            ClientMode::Standard
        };
        self.client_variant(account_id, mode).await
    }
    pub(crate) async fn uncached_client(
        &self,
        account_id: &str,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        self.client_variant(account_id, ClientMode::UncachedQuery)
            .await
    }
    pub(crate) async fn assistant_client(
        &self,
        account_id: &str,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        self.client_variant(account_id, ClientMode::Assistant).await
    }
    async fn client_variant(
        &self,
        account_id: &str,
        mode: ClientMode,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        let account = self.directory.resolve(account_id).await?;
        verify_grafana_account(&account)?;
        self.clients
            .get_or_create_with(&account, mode.cache_key(), || {
                provider_http_client(&account, mode)
            })
    }

    pub(crate) async fn oncall_client(&self, account_id: &str) -> Result<JsonHttp, HandError> {
        // Discovery and subsequent calls share a single immutable credential snapshot.
        let account = self.directory.resolve(account_id).await?;
        verify_grafana_account(&account)?;
        let grafana =
            self.clients
                .get_or_create_with(&account, ClientMode::Standard.cache_key(), || {
                    provider_http_client(&account, ClientMode::Standard)
                })?;
        let settings = grafana
            .json(
                Method::GET,
                &["api", "plugins", "grafana-irm-app", "settings"],
                &[],
                None,
            )
            .await?;
        let endpoint = oncall_endpoint(&account, &settings)?;
        oncall_http_client(&account, &endpoint)
    }

    pub async fn get(&self, account_id: &str, path: &[&str]) -> Result<Value, HandError> {
        self.client(account_id)
            .await?
            .json(Method::GET, path, &[], None)
            .await
    }
    pub async fn search(&self, input: &Search) -> Result<Value, HandError> {
        validate_search(input)?;
        let page = input.page.to_string();
        let limit = input.limit.to_string();
        let params = search_params(input, &page, &limit);
        let data = self
            .client(&input.account_id)
            .await?
            .json(Method::GET, &["api", "search"], &params, None)
            .await?;
        let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
        Ok(json!({
            "dashboards": rows, "total": rows.len(),
            "hasMore": rows.len() == input.limit as usize,
        }))
    }
    pub async fn dashboard(&self, account_id: &str, id: &str) -> Result<Value, HandError> {
        uid(id)?;
        let client = self.client(account_id).await?;
        if let Some(native) = crate::dashboard_native::native_v2(&client, id).await? {
            return Ok(native.response());
        }
        client
            .json(Method::GET, &["api", "dashboards", "uid", id], &[], None)
            .await
            .map_err(HandError::provider_rejection)
    }
    pub async fn query(&self, p: &MetricQuery, kind: &str) -> Result<Value, HandError> {
        let payload = query_payload(p, kind)?;
        // Use the same resolved account for type verification and query. No arbitrary
        // datasource URLs, query model, raw SQL, proxy route or method from callers.
        let client = self.client(&p.account_id).await?;
        let path = ["api", "datasources", "uid", p.datasource_uid.as_str()];
        let source = client.json(Method::GET, &path, &[], None).await?;
        if source["type"].as_str() != Some(kind) {
            return Err(invalid("datasource type does not match query tool"));
        }
        let result = client
            .json(Method::POST, &["api", "ds", "query"], &[], Some(&payload))
            .await?;
        validate_query_result(result)
    }

    pub(crate) fn authorize_write(&self, confirm: bool) -> Result<(), HandError> {
        if !confirm {
            return Err(invalid("explicit confirmation required"));
        }
        Ok(())
    }
    pub(crate) async fn save_with_client(
        &self,
        input: &DashboardWrite,
        client: &JsonHttp,
    ) -> Result<Value, HandError> {
        self.authorize_write(input.confirm)?;
        let mut payload = dashboard_payload(input)?;
        if let Some(id) = input.dashboard["uid"].as_str() {
            payload["dashboard"]["id"] = validated_classic_dashboard_id(client, input, id).await?;
        }
        client
            .json(
                Method::POST,
                &["api", "dashboards", "db"],
                &[],
                Some(&payload),
            )
            .await
    }
    pub async fn create_folder(&self, p: &FolderWrite) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        if p.title.trim().is_empty() || p.title.len() > 256 {
            return Err(invalid("folder title must be 1..256 bytes"));
        }
        let mut body = json!({"title":p.title});
        for (key, value) in [("uid", &p.uid), ("parentUid", &p.parent_uid)] {
            if let Some(value) = value {
                uid(value)?;
                body[key] = json!(value);
            }
        }
        self.client(&p.account_id)
            .await?
            .json(Method::POST, &["api", "folders"], &[], Some(&body))
            .await
    }
}
pub(crate) fn frame_fields_and_values(frame: &Value) -> Result<(&[Value], &[Value]), HandError> {
    let fields = frame["schema"]["fields"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    let values = frame["data"]["values"]
        .as_array()
        .ok_or(HandError::InvalidResponse)?;
    if fields.len() != values.len() {
        return Err(HandError::InvalidResponse);
    }
    Ok((fields, values))
}

pub(crate) fn validate_query_result(result: Value) -> Result<Value, HandError> {
    let query = result["results"]["A"]
        .as_object()
        .ok_or(HandError::InvalidResponse)?;
    if query
        .get("error")
        .is_some_and(|v| !v.is_null() && v.as_str() != Some(""))
    {
        return Err(HandError::InvalidResponse);
    }
    let status = query.get("status").and_then(Value::as_u64);
    if let Some(status) = status.filter(|s| *s >= 400) {
        return Err(HandError::UpstreamStatus(
            u16::try_from(status).unwrap_or(502),
        ));
    }
    Ok(result)
}
fn validated_query_window(input: &MetricQuery, kind: &str) -> Result<i64, HandError> {
    uid(&input.datasource_uid)?;
    let delta = input
        .end_ms
        .checked_sub(input.start_ms)
        .ok_or_else(|| invalid("invalid time range"))?;
    if input.start_ms <= 0
        || !(1..=31 * 24 * 3600 * 1000).contains(&delta)
        || !(1..=1000).contains(&input.max_points)
        || input.expression.trim().is_empty()
        || input.expression.len() > 16384
        || !matches!(kind, "prometheus" | "loki")
    {
        return Err(invalid(
            "positive time window up to 31 days, max_points 1..1000 and expression <= 16384 bytes required",
        ));
    }
    Ok(delta)
}

fn validated_query_step(input: &MetricQuery, kind: &str, delta: i64) -> Result<i64, HandError> {
    let count = i64::from(input.max_points);
    let step = input.step_ms.unwrap_or_else(|| {
        ((delta + count - 1) / i64::from(input.max_points.saturating_sub(1).max(1))).max(1000)
    });
    if step <= 0 || (!input.instant && kind == "prometheus" && delta / step >= count) {
        return Err(invalid("query step would exceed point limit"));
    }
    Ok(step)
}

fn datasource_query(input: &MetricQuery, kind: &str, step: i64) -> Value {
    let mut query = json!({
        "refId": "A", "datasource": {"uid": input.datasource_uid, "type": kind},
        "expr": input.expression, "intervalMs": step, "maxDataPoints": input.max_points,
    });
    if kind == "prometheus" {
        query["instant"] = json!(input.instant);
        query["range"] = json!(!input.instant);
        query["format"] = json!("time_series");
    } else {
        query["queryType"] = json!(if input.instant { "instant" } else { "range" });
        query["maxLines"] = json!(input.max_points);
        query["direction"] = json!(input.direction.as_deref().unwrap_or("backward"));
    }
    query
}

fn query_payload(input: &MetricQuery, kind: &str) -> Result<Value, HandError> {
    let delta = validated_query_window(input, kind)?;
    let step = validated_query_step(input, kind, delta)?;
    Ok(json!({
        "from": input.start_ms.to_string(), "to": input.end_ms.to_string(),
        "queries": [datasource_query(input, kind, step)],
    }))
}
fn validate_dashboard_body(input: &DashboardWrite) -> Result<(), HandError> {
    let title = input.dashboard.get("title").and_then(Value::as_str);
    let bytes = serde_json::to_vec(&input.dashboard)
        .map_err(|_| HandError::InvalidResponse)?
        .len();
    if title.is_none_or(|value| value.trim().is_empty() || value.len() > 256)
        || input.message.len() > 512
        || bytes > 1024 * 1024
    {
        return Err(invalid(
            "dashboard title, message <= 512 bytes and model <= 1 MiB required",
        ));
    }
    if !input.folder_uid.is_empty() {
        uid(&input.folder_uid)?;
    }
    Ok(())
}

fn validate_dashboard_update(
    dashboard: &serde_json::Map<String, Value>,
    id: &str,
) -> Result<(), HandError> {
    uid(id)?;
    if dashboard
        .get("version")
        .and_then(Value::as_u64)
        .is_none_or(|value| value == 0)
    {
        return Err(invalid(
            "dashboard update requires current positive version",
        ));
    }
    Ok(())
}

fn prepare_new_dashboard(dashboard: &mut serde_json::Map<String, Value>) -> Result<(), HandError> {
    if dashboard
        .get("id")
        .is_some_and(|value| !value.is_null() && value.as_u64() != Some(0))
        || dashboard
            .get("version")
            .is_some_and(|value| value.as_u64() != Some(0))
    {
        return Err(invalid(
            "new dashboard must not have existing ID or version",
        ));
    }
    dashboard.insert("id".into(), Value::Null);
    dashboard.insert("uid".into(), Value::Null);
    Ok(())
}

fn prepare_dashboard_identity(
    dashboard: &mut serde_json::Map<String, Value>,
) -> Result<(), HandError> {
    match dashboard.get("uid") {
        Some(Value::String(id)) => validate_dashboard_update(dashboard, id),
        None | Some(Value::Null) => prepare_new_dashboard(dashboard),
        _ => Err(invalid("invalid dashboard UID")),
    }
}

fn dashboard_payload(input: &DashboardWrite) -> Result<Value, HandError> {
    let mut dashboard = input
        .dashboard
        .as_object()
        .ok_or_else(|| invalid("dashboard must be an object"))?
        .clone();
    validate_dashboard_body(input)?;
    prepare_dashboard_identity(&mut dashboard)?;
    Ok(json!({
        "dashboard": dashboard, "folderUid": input.folder_uid,
        "message": input.message, "overwrite": false,
    }))
}
#[cfg(test)]
mod tests {
    use super::*;
    fn metric_query_fixture() -> MetricQuery {
        MetricQuery {
            account_id: "a".into(),
            datasource_uid: "prom".into(),
            expression: "up".into(),
            start_ms: 1000,
            end_ms: 61000,
            max_points: 100,
            instant: false,
            step_ms: None,
            direction: None,
        }
    }

    #[test]
    fn bounded_query_and_fixed_type() {
        let mut p = metric_query_fixture();
        let payload = query_payload(&p, "prometheus").unwrap();
        assert_eq!(payload["queries"][0]["datasource"]["uid"], "prom");
        assert_eq!(payload["queries"][0]["range"], true);
        assert!(query_payload(&p, "mysql").is_err());
        p.datasource_uid = "../other".into();
        assert!(query_payload(&p, "prometheus").is_err());
        p.datasource_uid = "prom".into();
        p.max_points = 1001;
        assert!(query_payload(&p, "loki").is_err());
    }
    #[test]
    fn no_overwrite_and_version_required() {
        let mut p = DashboardWrite {
            dashboard: json!({"title":"CPU","uid":"cpu"}),
            folder_uid: "".into(),
            message: "".into(),
            confirm: true,
        };
        assert!(dashboard_payload(&p).is_err());
        p.dashboard["version"] = json!(4);
        assert_eq!(dashboard_payload(&p).unwrap()["overwrite"], false);
        p.dashboard = json!({"title":"new"});
        assert_eq!(
            dashboard_payload(&p).unwrap()["dashboard"]["uid"],
            Value::Null
        );
    }
    #[test]
    fn datasource_projection_omits_configuration() {
        assert_eq!(
            metadata(
                &json!({"uid":"x","type":"prometheus","url":"secret","jsonData":{"token":"secret"}})
            )
            .unwrap(),
            json!({"uid":"x","type":"prometheus"})
        );
    }

    #[test]
    fn client_modes_isolate_cache_keys_and_request_headers() {
        let modes = [
            ClientMode::Standard,
            ClientMode::Editable,
            ClientMode::UncachedQuery,
            ClientMode::Assistant,
        ];
        let distinct: std::collections::BTreeSet<_> =
            modes.iter().map(|mode| mode.cache_key()).collect();
        assert_eq!(distinct.len(), modes.len());
    }

    #[test]
    fn client_mode_headers_are_request_scoped() {
        assert!(ClientMode::Standard.headers().is_empty());
        assert!(
            ClientMode::Editable
                .headers()
                .contains_key("X-Disable-Provenance")
        );
        assert!(
            ClientMode::UncachedQuery
                .headers()
                .contains_key("X-Cache-Skip")
        );
        assert!(ClientMode::Assistant.headers().contains_key("X-App-Source"));
    }

    #[test]
    fn search_params_preserve_provider_tags_and_scoped_folder() {
        let input = Search {
            account_id: "account".into(),
            query: "cpu".into(),
            page: 2,
            limit: 5,
            folder_uid: "team-01".into(),
            tag: vec!["production".into(), "latency".into()],
            starred: true,
        };
        validate_search(&input).unwrap();
        let pairs = search_params(&input, "2", "5");
        assert_eq!(pairs.iter().filter(|(key, _)| *key == "tag").count(), 2);
        assert!(pairs.contains(&("folderUIDs", "team-01")));
        assert!(pairs.contains(&("starred", "true")));
    }

    #[test]
    fn new_dashboard_refuses_existing_ids_and_versions() {
        let mut input = DashboardWrite {
            dashboard: json!({"title":"Latency","id":13}),
            folder_uid: String::new(),
            message: String::new(),
            confirm: true,
        };
        assert!(dashboard_payload(&input).is_err());
        input.dashboard = json!({"title":"Latency","version":2});
        assert!(dashboard_payload(&input).is_err());
    }
}

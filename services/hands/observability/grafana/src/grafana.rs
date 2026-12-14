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
        self.client_for_write(account_id, false).await
    }
    pub(crate) async fn client_for_write(
        &self,
        account_id: &str,
        disable_provenance: bool,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        self.client_variant(account_id, disable_provenance, false, false)
            .await
    }
    pub(crate) async fn uncached_client(
        &self,
        account_id: &str,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        self.client_variant(account_id, false, true, false).await
    }
    pub(crate) async fn assistant_client(
        &self,
        account_id: &str,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        self.client_variant(account_id, false, false, true).await
    }
    async fn client_variant(
        &self,
        account_id: &str,
        disable_provenance: bool,
        skip_cache: bool,
        assistant: bool,
    ) -> Result<std::sync::Arc<JsonHttp>, HandError> {
        let account = self.directory.resolve(account_id).await?;
        if account.provider != "grafana" || account.auth_type != "grafana_service_token" {
            return Err(HandError::AccountUnavailable);
        }
        let variant = if assistant {
            "grafana-assistant"
        } else if skip_cache {
            "grafana-query-uncached"
        } else if disable_provenance {
            "grafana-editable"
        } else {
            "grafana-bearer"
        };
        self.clients.get_or_create_with(&account, variant, || {
            let mut headers = reqwest::header::HeaderMap::new();
            if disable_provenance {
                headers.insert(
                    "X-Disable-Provenance",
                    reqwest::header::HeaderValue::from_static("true"),
                );
            }
            if skip_cache {
                headers.insert(
                    "X-Cache-Skip",
                    reqwest::header::HeaderValue::from_static("true"),
                );
            }
            if assistant {
                headers.insert(
                    "X-App-Source",
                    reqwest::header::HeaderValue::from_static("briareus"),
                );
            }
            JsonHttp::with_headers(
                &account.base_url,
                ProviderRequestHeaders::new(
                    "Authorization",
                    &format!("Bearer {}", account.credential),
                )
                .with_defaults(headers),
                account.verify_tls,
                account.ca_cert_pem.as_deref(),
            )
            .map(|client| client.with_provider_scope("grafana"))
        })
    }

    pub(crate) async fn oncall_client(&self, account_id: &str) -> Result<JsonHttp, HandError> {
        // Resolve once: endpoint discovery and authenticated calls share the
        // same immutable account snapshot, even during credential rotation.
        let a = self.directory.resolve(account_id).await?;
        if a.provider != "grafana" || a.auth_type != "grafana_service_token" {
            return Err(HandError::AccountUnavailable);
        }
        let grafana = self.clients.get_or_create_with(&a, "grafana-bearer", || {
            JsonHttp::new(
                &a.base_url,
                "Authorization",
                &format!("Bearer {}", a.credential),
                a.verify_tls,
                a.ca_cert_pem.as_deref(),
            )
            .map(|client| client.with_provider_scope("grafana"))
        })?;
        let settings = grafana
            .json(
                Method::GET,
                &["api", "plugins", "grafana-irm-app", "settings"],
                &[],
                None,
            )
            .await?;
        let endpoint = crate::oncall::same_origin_endpoint(
            &a.base_url,
            settings["jsonData"]["onCallApiUrl"]
                .as_str()
                .ok_or(HandError::InvalidResponse)?,
        )?;
        let mut headers = reqwest::header::HeaderMap::new();
        headers.insert(
            "X-Grafana-URL",
            reqwest::header::HeaderValue::from_str(&a.base_url)
                .map_err(|_| HandError::Configuration)?,
        );
        JsonHttp::with_headers(
            endpoint.as_str(),
            ProviderRequestHeaders::new("Authorization", &a.credential).with_defaults(headers),
            a.verify_tls,
            a.ca_cert_pem.as_deref(),
        )
        .map(|client| client.with_provider_scope("grafana"))
    }

    pub async fn get(&self, account_id: &str, path: &[&str]) -> Result<Value, HandError> {
        self.client(account_id)
            .await?
            .json(Method::GET, path, &[], None)
            .await
    }
    pub async fn search(&self, p: &Search) -> Result<Value, HandError> {
        if p.query.len() > 512
            || p.page == 0
            || !(1..=100).contains(&p.limit)
            || p.tag.len() > 50
            || p.tag.iter().any(|v| v.len() > 256)
        {
            return Err(invalid(
                "search requires page >= 1, limit 1..100, bounded query and tags",
            ));
        }
        let page = p.page.to_string();
        let limit = p.limit.to_string();
        let mut query = vec![
            ("type", "dash-db"),
            ("query", p.query.as_str()),
            ("page", page.as_str()),
            ("limit", limit.as_str()),
        ];
        if !p.folder_uid.is_empty() {
            uid(&p.folder_uid)?;
            query.push(("folderUIDs", &p.folder_uid));
        }
        if p.starred {
            query.push(("starred", "true"));
        }
        query.extend(p.tag.iter().map(|t| ("tag", t.as_str())));
        let data = self
            .client(&p.account_id)
            .await?
            .json(Method::GET, &["api", "search"], &query, None)
            .await?;
        let rows = data.as_array().ok_or(HandError::InvalidResponse)?;
        Ok(json!({"dashboards":rows,"total":rows.len(),"hasMore":rows.len()==p.limit as usize}))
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
        let source = client
            .json(
                Method::GET,
                &["api", "datasources", "uid", &p.datasource_uid],
                &[],
                None,
            )
            .await?;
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
        p: &DashboardWrite,
        client: &JsonHttp,
    ) -> Result<Value, HandError> {
        self.authorize_write(p.confirm)?;
        let mut payload = dashboard_payload(p)?;
        if let Some(id) = p.dashboard["uid"].as_str() {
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
            if saved["uid"].as_str() != Some(id)
                || saved["version"] != p.dashboard["version"]
                || saved["id"].as_u64().is_none_or(|v| v == 0)
                || p.dashboard
                    .get("id")
                    .is_some_and(|v| !v.is_null() && v != &saved["id"])
            {
                return Err(invalid(
                    "dashboard identity or version mismatch; reload the dashboard",
                ));
            }
            payload["dashboard"]["id"] = saved["id"].clone();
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
    if let Some(status) = query
        .get("status")
        .and_then(Value::as_u64)
        .filter(|s| *s >= 400)
    {
        return Err(HandError::UpstreamStatus(
            u16::try_from(status).unwrap_or(502),
        ));
    }
    Ok(result)
}
fn query_payload(p: &MetricQuery, kind: &str) -> Result<Value, HandError> {
    uid(&p.datasource_uid)?;
    let delta = p
        .end_ms
        .checked_sub(p.start_ms)
        .ok_or_else(|| invalid("invalid time range"))?;
    if p.start_ms <= 0
        || !(1..=31 * 24 * 3600 * 1000).contains(&delta)
        || !(1..=1000).contains(&p.max_points)
        || p.expression.trim().is_empty()
        || p.expression.len() > 16384
        || !matches!(kind, "prometheus" | "loki")
    {
        return Err(invalid(
            "positive time window up to 31 days, max_points 1..1000 and expression <= 16384 bytes required",
        ));
    }
    let step = p.step_ms.unwrap_or_else(|| {
        ((delta + i64::from(p.max_points) - 1) / i64::from(p.max_points.saturating_sub(1).max(1)))
            .max(1000)
    });
    if step <= 0 || (!p.instant && kind == "prometheus" && delta / step >= i64::from(p.max_points))
    {
        return Err(invalid("query step would exceed point limit"));
    }
    let mut query = json!({"refId":"A","datasource":{"uid":p.datasource_uid,"type":kind},"expr":p.expression,"intervalMs":step,"maxDataPoints":p.max_points});
    if kind == "prometheus" {
        query["instant"] = json!(p.instant);
        query["range"] = json!(!p.instant);
        query["format"] = json!("time_series");
    } else {
        query["queryType"] = json!(if p.instant { "instant" } else { "range" });
        query["maxLines"] = json!(p.max_points);
        query["direction"] = json!(p.direction.as_deref().unwrap_or("backward"));
    }
    Ok(json!({"from":p.start_ms.to_string(),"to":p.end_ms.to_string(),"queries":[query]}))
}
fn dashboard_payload(p: &DashboardWrite) -> Result<Value, HandError> {
    let mut dashboard = p
        .dashboard
        .as_object()
        .ok_or_else(|| invalid("dashboard must be an object"))?
        .clone();
    if dashboard
        .get("title")
        .and_then(Value::as_str)
        .is_none_or(|t| t.trim().is_empty() || t.len() > 256)
        || p.message.len() > 512
        || serde_json::to_vec(&p.dashboard)
            .map_err(|_| HandError::InvalidResponse)?
            .len()
            > 1024 * 1024
    {
        return Err(invalid(
            "dashboard title, message <= 512 bytes and model <= 1 MiB required",
        ));
    }
    if !p.folder_uid.is_empty() {
        uid(&p.folder_uid)?;
    }
    match dashboard.get("uid") {
        Some(Value::String(id)) => {
            uid(id)?;
            if dashboard
                .get("version")
                .and_then(Value::as_u64)
                .is_none_or(|v| v == 0)
            {
                return Err(invalid(
                    "dashboard update requires current positive version",
                ));
            }
        }
        None | Some(Value::Null) => {
            if dashboard
                .get("id")
                .is_some_and(|v| !v.is_null() && v.as_u64() != Some(0))
                || dashboard
                    .get("version")
                    .is_some_and(|v| v.as_u64() != Some(0))
            {
                return Err(invalid(
                    "new dashboard must not have existing ID or version",
                ));
            }
            dashboard.insert("id".into(), Value::Null);
            dashboard.insert("uid".into(), Value::Null);
        }
        _ => return Err(invalid("invalid dashboard UID")),
    }
    Ok(
        json!({"dashboard":dashboard,"folderUid":p.folder_uid,"message":p.message,"overwrite":false}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bounded_query_and_fixed_type() {
        let mut p = MetricQuery {
            account_id: "a".into(),
            datasource_uid: "prom".into(),
            expression: "up".into(),
            start_ms: 1000,
            end_ms: 61000,
            max_points: 100,
            instant: false,
            step_ms: None,
            direction: None,
        };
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
}

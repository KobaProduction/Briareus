//! Native SigNoz query implementation, deliberately independent of the MCP transport.
//! Request shapes implement the SigNoz provider contract.
use briareus_hand_core::{AccountDirectory, HandError, ProviderHttpCache};
use briareus_provider_accounts::ProviderAccountStore;
use chrono::DateTime;
use reqwest::Method;
use serde_json::{Value, json};

#[path = "alerts.rs"]
mod alerts;
pub(crate) use alerts::{HistoryWindow, NotificationRequest, RuleSelection};

#[derive(Clone, Copy)]
pub struct TelemetrySearch<'a> {
    pub start_ms: i64,
    pub end_ms: i64,
    pub filter: &'a str,
    pub limit: i64,
    pub offset: i64,
}

impl<'a> TelemetrySearch<'a> {
    pub fn new(start_ms: i64, end_ms: i64, filter: &'a str, limit: i64, offset: i64) -> Self {
        Self {
            start_ms,
            end_ms,
            filter,
            limit,
            offset,
        }
    }

    fn validate(self) -> Result<(), HandError> {
        validate_range(self.start_ms, self.end_ms, self.limit, self.offset)
    }
}

pub struct FieldLookup<'a> {
    pub signal: &'a str,
    pub name: Option<&'a str>,
    pub search_text: &'a str,
    pub metric_name: &'a str,
}

impl FieldLookup<'_> {
    fn query(&self) -> Vec<(&str, &str)> {
        let mut query = vec![("signal", self.signal)];
        if let Some(name) = self.name {
            query.push(("name", name));
        }
        if !self.search_text.is_empty() {
            query.push(("searchText", self.search_text));
        }
        if !self.metric_name.is_empty() {
            query.push(("metricName", self.metric_name));
        }
        query
    }
}

struct ProviderRequest<'a> {
    method: Method,
    path: &'a [&'a str],
    query: &'a [(&'a str, &'a str)],
    payload: Option<&'a Value>,
}

type DeliveryAttemptRegistry =
    std::sync::Mutex<std::collections::BTreeMap<(String, String), std::time::Instant>>;

pub struct SigNozApi<D> {
    directory: D,
    http_clients: ProviderHttpCache,
    owner_policy: Option<ProviderAccountStore>,
    test_attempts: DeliveryAttemptRegistry,
}

impl<D: AccountDirectory> SigNozApi<D> {
    pub fn with_http_cache_capacity(directory: D, capacity: usize) -> Self {
        Self {
            directory,
            http_clients: ProviderHttpCache::new(capacity),
            owner_policy: None,
            test_attempts: Default::default(),
        }
    }

    /// The deployed SigNoz Hand evaluates alerts against durable owner policy.
    /// A stopped Control Panel cannot disable or implicitly authorize writes.
    pub fn with_owner_policy(mut self, store: ProviderAccountStore) -> Self {
        self.owner_policy = Some(store);
        self
    }

    pub async fn sources(&self) -> Result<Value, HandError> {
        self.directory.sources().await
    }

    pub async fn connection(&self, account_id: &str) -> Result<Value, HandError> {
        let account = self.directory.resolve(account_id).await?;
        let mut safe = account.public();
        safe.as_object_mut()
            .ok_or(HandError::InvalidResponse)?
            .insert("credential_configured".into(), json!(true));
        Ok(safe)
    }

    async fn provider_request(
        &self,
        account_id: &str,
        request: ProviderRequest<'_>,
    ) -> Result<Value, HandError> {
        let account = self.directory.resolve(account_id).await?;
        let client = self
            .http_clients
            .get_or_create(&account, "SIGNOZ-API-KEY")?;
        client
            .json(request.method, request.path, request.query, request.payload)
            .await
    }

    pub async fn query_range(&self, account_id: &str, payload: &Value) -> Result<Value, HandError> {
        if !payload.is_object() {
            return Err(HandError::Invalid("query must be a JSON object".into()));
        }
        self.provider_request(
            account_id,
            ProviderRequest {
                method: Method::POST,
                path: &["api", "v5", "query_range"],
                query: &[],
                payload: Some(payload),
            },
        )
        .await
    }

    pub async fn search_logs(
        &self,
        account_id: &str,
        query: TelemetrySearch<'_>,
    ) -> Result<Value, HandError> {
        let payload = logs_payload(query)?;
        self.query_range(account_id, &payload).await
    }

    pub async fn search_traces(
        &self,
        account_id: &str,
        query: TelemetrySearch<'_>,
    ) -> Result<Value, HandError> {
        let payload = traces_payload(query)?;
        self.query_range(account_id, &payload).await
    }

    pub async fn list_services(
        &self,
        account_id: &str,
        start: &str,
        end: &str,
    ) -> Result<Value, HandError> {
        let start_ns = service_timestamp_ns(start)?;
        let end_ns = service_timestamp_ns(end)?;
        if end_ns <= start_ns {
            return Err(HandError::Invalid(
                "service time range requires end after start".into(),
            ));
        }
        let payload = json!({"start":start_ns.to_string(), "end":end_ns.to_string()});
        self.provider_request(
            account_id,
            ProviderRequest {
                method: Method::POST,
                path: &["api", "v1", "services"],
                query: &[],
                payload: Some(&payload),
            },
        )
        .await
    }

    pub async fn field_keys(
        &self,
        account_id: &str,
        fields: FieldLookup<'_>,
    ) -> Result<Value, HandError> {
        let query = fields.query();
        self.provider_request(
            account_id,
            ProviderRequest {
                method: Method::GET,
                path: &["api", "v1", "fields", "keys"],
                query: &query,
                payload: None,
            },
        )
        .await
    }

    pub async fn field_values(
        &self,
        account_id: &str,
        fields: FieldLookup<'_>,
    ) -> Result<Value, HandError> {
        let query = fields.query();
        self.provider_request(
            account_id,
            ProviderRequest {
                method: Method::GET,
                path: &["api", "v1", "fields", "values"],
                query: &query,
                payload: None,
            },
        )
        .await
    }
}

fn validate_range(start_ms: i64, end_ms: i64, limit: i64, offset: i64) -> Result<(), HandError> {
    if start_ms <= 0 || end_ms <= start_ms {
        return Err(HandError::Invalid(
            "start_ms and end_ms must define a positive time range".into(),
        ));
    }
    if !(1..=500).contains(&limit) {
        return Err(HandError::Invalid("limit must be between 1 and 500".into()));
    }
    if offset < 0 {
        return Err(HandError::Invalid("offset must be >= 0".into()));
    }
    Ok(())
}

fn query_payload(query: TelemetrySearch<'_>, spec: Value) -> Value {
    json!({
        "schemaVersion":"v1", "start":query.start_ms, "end":query.end_ms,
        "requestType":"raw",
        "compositeQuery":{"queries":[{"type":"builder_query","spec":spec}]},
        "formatOptions":{"formatTableResultForUI":false,"fillGaps":false},
        "variables":{}
    })
}

fn logs_spec(query: TelemetrySearch<'_>) -> Value {
    json!({
        "name":"A","signal":"logs","disabled":false,
        "filter":{"expression":query.filter},
        "limit":query.limit,"offset":query.offset,
        "order":[
            {"key":{"name":"timestamp"},"direction":"desc"},
            {"key":{"name":"id"},"direction":"desc"}
        ],
        "having":{"expression":""}
    })
}

fn traces_spec(query: TelemetrySearch<'_>, fields: Vec<Value>) -> Value {
    json!({
        "name":"A","signal":"traces","disabled":false,
        "filter":{"expression":query.filter},
        "limit":query.limit,"offset":query.offset,
        "order":[{"key":{"name":"timestamp"},"direction":"desc"}],
        "having":{"expression":""},"selectFields":fields
    })
}

pub fn logs_payload(query: TelemetrySearch<'_>) -> Result<Value, HandError> {
    query.validate()?;
    Ok(query_payload(query, logs_spec(query)))
}

const TRACE_FIELDS: [(&str, &str, &str); 13] = [
    ("timestamp", "number", "span"),
    ("trace_id", "string", "span"),
    ("span_id", "string", "span"),
    ("parent_span_id", "string", "span"),
    ("name", "string", "span"),
    ("service.name", "string", "resource"),
    ("kind_string", "string", "span"),
    ("duration_nano", "number", "span"),
    ("has_error", "bool", "span"),
    ("status_code_string", "string", "span"),
    ("status_message", "string", "span"),
    ("response_status_code", "string", "span"),
    ("http_method", "string", "span"),
];

pub fn traces_payload(query: TelemetrySearch<'_>) -> Result<Value, HandError> {
    query.validate()?;
    let fields = TRACE_FIELDS.iter().map(|(name, kind, context)| {
        json!({"name":name,"fieldDataType":kind,"signal":"traces","fieldContext":context})
    }).collect::<Vec<_>>();
    Ok(query_payload(query, traces_spec(query, fields)))
}

fn unix_timestamp_ns(text: &str) -> Result<i128, HandError> {
    let multiplier: i128 = match text.len() {
        10 => 1_000_000_000,
        13 => 1_000_000,
        16 => 1_000,
        19 => 1,
        _ => return Err(HandError::Invalid(
            "service timestamps must use 10/13/16/19-digit Unix units or timezone-aware ISO 8601"
                .into(),
        )),
    };
    text.parse::<i128>()
        .map_err(|_| HandError::Invalid("invalid Unix timestamp".into()))?
        .checked_mul(multiplier)
        .ok_or_else(|| HandError::Invalid("service timestamp overflow".into()))
}

fn iso_timestamp_ns(text: &str) -> Result<i128, HandError> {
    let parsed = DateTime::parse_from_rfc3339(text).map_err(|_| {
        HandError::Invalid("service timestamps require timezone-aware ISO 8601".into())
    })?;
    Ok(i128::from(parsed.timestamp()) * 1_000_000_000
        + i128::from(parsed.timestamp_subsec_nanos() / 1_000) * 1_000)
}

pub fn service_timestamp_ns(value: &str) -> Result<i128, HandError> {
    let text = value.trim();
    let result = if !text.is_empty() && text.bytes().all(|byte| byte.is_ascii_digit()) {
        unix_timestamp_ns(text)?
    } else {
        iso_timestamp_ns(text)?
    };
    if result <= 0 {
        return Err(HandError::Invalid(
            "service timestamps must be after the Unix epoch".into(),
        ));
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn timestamp_unit_and_offset_contract() {
        let expected = 1_794_355_200_000_000_000_i128;
        for sample in [
            "2026-11-11T00:00:00Z",
            "2026-11-11T01:00:00+01:00",
            "1794355200",
            "1794355200000",
            "1794355200000000",
            "1794355200000000000",
        ] {
            assert_eq!(service_timestamp_ns(sample).unwrap(), expected, "{sample}");
        }
        assert_eq!(
            service_timestamp_ns("2026-11-11T00:00:00.123456Z").unwrap(),
            expected + 123_456_000
        );
        for invalid in ["2026-11-11", "bad", "17943552000", "0", ""] {
            assert!(service_timestamp_ns(invalid).is_err(), "{invalid}");
        }
    }

    #[test]
    fn logs_payload_preserves_filters_order_and_wire_metadata() {
        let logs = logs_payload(TelemetrySearch::new(1, 2, "service.name = 'api'", 42, 3)).unwrap();
        let spec = &logs["compositeQuery"]["queries"][0]["spec"];
        assert_eq!(spec["filter"]["expression"], "service.name = 'api'");
        assert_eq!(spec["order"][1]["key"]["name"], "id");
        assert_eq!(logs["requestType"], "raw");
    }

    #[test]
    fn traces_payload_preserves_fields_and_rejects_bad_windows() {
        let traces = traces_payload(TelemetrySearch::new(1, 2, "", 100, 0)).unwrap();
        let fields = traces["compositeQuery"]["queries"][0]["spec"]["selectFields"]
            .as_array()
            .unwrap();
        assert_eq!(fields.len(), 13);
        assert_eq!(fields[5]["name"], "service.name");
        assert_eq!(fields[5]["fieldContext"], "resource");
        for (start, end, limit, offset) in [
            (0, 1, 100, 0),
            (2, 1, 100, 0),
            (1, 2, 0, 0),
            (1, 2, 501, 0),
            (1, 2, 100, -1),
        ] {
            let query = TelemetrySearch::new(start, end, "", limit, offset);
            assert!(logs_payload(query).is_err());
            assert!(traces_payload(query).is_err());
        }
    }
}

//! API consumes only the Gateway private identity contract. No OIDC verifier,
//! provider credentials, or local identity authority is introduced.
mod audit_actors;
mod audit_detail;
pub(crate) use audit_actors::{ActorIds, GatewayCallActors};
pub use audit_detail::GatewayCallDetail;
use chrono::Utc;
use reqwest::{
    Client, StatusCode,
    header::{self, HeaderMap, HeaderValue},
};
use serde::{Deserialize, Serialize};
use std::time::Duration;
use subtle::ConstantTimeEq;
use thiserror::Error;
use zeroize::Zeroizing;

const ORIGIN: &str = "http://gateway:8000";
const HOST: &str = "gateway:8000";
const METADATA: &str = "/internal/identity/v1/metadata";
const VERIFY: &str = "/internal/identity/v1/verify";
const AUDIT: &str = "/internal/audit/v1/events";
const AUDIT_RECENT: &str = "/internal/audit/v1/recent";
const MAX_AUDIT_MESSAGE: usize = 131072;
const MAX_MESSAGE: usize = 65536;

#[derive(Debug, Error, PartialEq, Eq)]
pub enum IdentityError {
    #[error("unauthorized")]
    Unauthorized,
    #[error("access denied")]
    Denied,
    #[error("identity unavailable")]
    Unavailable,
    #[error("origin rejected")]
    Origin,
}
#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct Metadata {
    version: u8,
    node_id: String,
    public_origin: String,
}

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Principal {
    version: u8,
    node_id: String,
    pub subject: String,
    pub username: String,
    pub display_name: String,
    pub roles: Vec<String>,
    pub expires_at: i64,
    pub client_id: String,
    pub scopes: Vec<String>,
}
impl Principal {
    pub fn is_active(&self) -> bool {
        Utc::now().timestamp() < self.expires_at
    }
    fn valid_shape(&self) -> bool {
        self.version == 1
            && !self.node_id.is_empty()
            && self.node_id.chars().count() <= 200
            && [
                &self.subject,
                &self.username,
                &self.display_name,
                &self.client_id,
            ]
            .iter()
            .all(|field| !field.is_empty() && field.chars().count() <= 4096)
            && self.roles.len() <= 256
            && self.scopes.len() <= 256
    }

    fn validate(self, node: &str) -> Result<Self, IdentityError> {
        if !self.valid_shape() {
            return Err(IdentityError::Unavailable);
        }
        if self.node_id != node || !self.roles.iter().any(|r| r == node) {
            return Err(IdentityError::Denied);
        }
        if !self.is_active() {
            return Err(IdentityError::Unauthorized);
        }
        Ok(self)
    }
}
#[derive(Serialize)]
struct VerifyRequest<'a> {
    token: &'a str,
}

#[derive(Clone)]
pub struct ServiceToken(Zeroizing<String>);
impl ServiceToken {
    pub fn new(value: &str) -> Result<Self, IdentityError> {
        let value = value.trim();
        if value.is_empty() {
            return Err(IdentityError::Unavailable);
        }
        let expected = Zeroizing::new(format!("Bearer {value}"));
        // Validate before storing; never print an invalid credential.
        HeaderValue::from_str(&expected).map_err(|_| IdentityError::Unavailable)?;
        Ok(Self(expected))
    }
    pub(crate) fn header(&self) -> Result<HeaderValue, IdentityError> {
        let mut h = HeaderValue::from_str(&self.0).map_err(|_| IdentityError::Unavailable)?;
        h.set_sensitive(true);
        Ok(h)
    }
    pub fn authorize(&self, headers: &HeaderMap) -> Result<(), IdentityError> {
        let value =
            one_header(headers, header::AUTHORIZATION).ok_or(IdentityError::Unauthorized)?;
        if bool::from(value.as_bytes().ct_eq(self.0.as_bytes())) {
            Ok(())
        } else {
            Err(IdentityError::Unauthorized)
        }
    }
}

fn one_header(headers: &HeaderMap, name: header::HeaderName) -> Option<&HeaderValue> {
    let mut values = headers.get_all(name).iter();
    let first = values.next()?;
    values.next().is_none().then_some(first)
}
pub fn bearer(headers: &HeaderMap) -> Result<&str, IdentityError> {
    let raw = one_header(headers, header::AUTHORIZATION)
        .and_then(|h| h.to_str().ok())
        .ok_or(IdentityError::Unauthorized)?;
    let (scheme, token) = raw.split_once(' ').ok_or(IdentityError::Unauthorized)?;
    if !scheme.eq_ignore_ascii_case("bearer")
        || token.is_empty()
        || token != token.trim()
        || token.len() > 16384
    {
        return Err(IdentityError::Unauthorized);
    }
    Ok(token)
}

fn valid_public_origin(value: &str) -> bool {
    if value.is_empty() || value.chars().count() > 2048 || value != value.trim() {
        return false;
    }
    let Some((scheme, authority)) = value.split_once("://") else {
        return false;
    };
    if authority.is_empty() || authority.contains(['/', '?', '#', '@', '\\']) {
        return false;
    }
    let Ok(url) = url::Url::parse(value) else {
        return false;
    };
    let Some(host) = url.host_str() else {
        return false;
    };
    let local =
        matches!(host, "localhost" | "127.0.0.1" | "[::1]" | "::1") || host.ends_with(".localhost");
    (scheme == "https" || (scheme == "http" && local)) && url.port() != Some(0)
}

#[derive(Clone)]
pub struct GatewayIdentity {
    http: Client,
    origin: String,
    node_id: String,
}
impl GatewayIdentity {
    pub async fn connect(token: &ServiceToken) -> Result<Self, IdentityError> {
        Self::connect_at(token, ORIGIN).await
    }
    // Private constructor is used by the isolated loopback tests, never a
    // caller-supplied route or an environment-controlled credential destination.
    pub(crate) async fn connect_at(
        token: &ServiceToken,
        origin: &str,
    ) -> Result<Self, IdentityError> {
        let mut headers = HeaderMap::new();
        headers.insert(header::HOST, HeaderValue::from_static(HOST));
        headers.insert(header::AUTHORIZATION, token.header()?);
        let http = Client::builder()
            .default_headers(headers)
            .no_proxy()
            .redirect(reqwest::redirect::Policy::none())
            .timeout(Duration::from_secs(8))
            .build()
            .map_err(|_| IdentityError::Unavailable)?;
        let mut client = Self {
            http,
            origin: origin.into(),
            node_id: String::new(),
        };
        client.node_id = client.metadata().await?.node_id;
        Ok(client)
    }
    pub fn node_id(&self) -> &str {
        &self.node_id
    }
    fn valid_metadata(&self, metadata: &Metadata) -> bool {
        metadata.version == 1
            && !metadata.node_id.is_empty()
            && metadata.node_id.chars().count() <= 200
            && valid_public_origin(&metadata.public_origin)
            && (self.node_id.is_empty() || self.node_id == metadata.node_id)
    }

    async fn metadata(&self) -> Result<Metadata, IdentityError> {
        let response = self
            .http
            .get(format!("{}{METADATA}", self.origin))
            .send()
            .await
            .map_err(|_| IdentityError::Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(IdentityError::Unavailable);
        }
        let metadata: Metadata = read_json(response).await?;
        if !self.valid_metadata(&metadata) {
            return Err(IdentityError::Unavailable);
        }
        Ok(metadata)
    }
    fn audit_url(&self, path: &str) -> Result<url::Url, IdentityError> {
        url::Url::parse(&format!("{}{path}", self.origin)).map_err(|_| IdentityError::Unavailable)
    }

    async fn audit_json(&self, target: url::Url) -> Result<serde_json::Value, IdentityError> {
        let response = self
            .http
            .get(target)
            .send()
            .await
            .map_err(|_| IdentityError::Unavailable)?;
        if response.status() != StatusCode::OK {
            return Err(IdentityError::Unavailable);
        }
        read_json_limited(response, MAX_AUDIT_MESSAGE).await
    }

    // Dedicated recent-event projection; Gateway retains authority and never
    // discloses arguments, result bodies or caller identity through this path.
    pub async fn audit_recent(
        &self,
        before: Option<u64>,
        limit: usize,
    ) -> Result<serde_json::Value, IdentityError> {
        if !(1..=100).contains(&limit) {
            return Err(IdentityError::Unavailable);
        }
        let mut target = self.audit_url(AUDIT_RECENT)?;
        target
            .query_pairs_mut()
            .append_pair("limit", &limit.to_string());
        if let Some(cursor) = before {
            target
                .query_pairs_mut()
                .append_pair("before", &cursor.to_string());
        }
        self.audit_json(target).await
    }

    pub(crate) async fn call_history(
        &self,
        metrics: bool,
        params: &std::collections::BTreeMap<String, String>,
    ) -> Result<serde_json::Value, IdentityError> {
        let path = if metrics {
            "/internal/audit/v1/metrics"
        } else {
            "/internal/audit/v1/search"
        };
        let mut target = self.audit_url(path)?;
        target.query_pairs_mut().extend_pairs(params);
        self.audit_json(target).await
    }

    fn valid_audit_page(data: &serde_json::Value, cursor: u64) -> bool {
        data["version"] == 1
            && data["cursor"] == cursor
            && data["records"].is_array()
            && data["eof"].is_boolean()
            && data["next_cursor"]
                .as_u64()
                .is_some_and(|next| next >= cursor)
            && data["records"]
                .as_array()
                .is_some_and(|records| records.len() <= 128)
    }

    // Owner-scoped, bounded audit read. Admin authentication is still
    // checked independently by the Control Panel administration router.
    pub async fn audit_page(
        &self,
        cursor: u64,
        max_bytes: usize,
    ) -> Result<serde_json::Value, IdentityError> {
        if !(2048..=65536).contains(&max_bytes) {
            return Err(IdentityError::Unavailable);
        }
        let mut target = self.audit_url(AUDIT)?;
        target
            .query_pairs_mut()
            .append_pair("cursor", &cursor.to_string())
            .append_pair("max_bytes", &max_bytes.to_string());
        let data = self.audit_json(target).await?;
        if !Self::valid_audit_page(&data, cursor) {
            return Err(IdentityError::Unavailable);
        }
        Ok(data)
    }

    pub async fn public_origin(&self) -> Result<String, IdentityError> {
        Ok(self.metadata().await?.public_origin)
    }
    fn verify_status(response: &reqwest::Response) -> Result<(), IdentityError> {
        match response.status() {
            StatusCode::OK => Ok(()),
            StatusCode::UNAUTHORIZED
                if !response.headers().contains_key(header::WWW_AUTHENTICATE) =>
            {
                Err(IdentityError::Unauthorized)
            }
            StatusCode::FORBIDDEN => Err(IdentityError::Denied),
            _ => Err(IdentityError::Unavailable),
        }
    }

    pub async fn verify(&self, token: &str) -> Result<Principal, IdentityError> {
        if token.is_empty() || token.len() > 16384 || token.trim() != token {
            return Err(IdentityError::Unauthorized);
        }
        let response = self
            .http
            .post(format!("{}{VERIFY}", self.origin))
            .json(&VerifyRequest { token })
            .send()
            .await
            .map_err(|_| IdentityError::Unavailable)?;
        Self::verify_status(&response)?;
        let principal: Principal = read_json(response).await?;
        principal.validate(&self.node_id)
    }
    pub async fn request_principal(&self, headers: &HeaderMap) -> Result<Principal, IdentityError> {
        self.verify(bearer(headers)?).await
    }
    async fn require_public_origin(&self, headers: &HeaderMap) -> Result<(), IdentityError> {
        let origin = one_header(headers, header::ORIGIN)
            .and_then(|value| value.to_str().ok())
            .ok_or(IdentityError::Origin)?;
        if origin != self.public_origin().await? {
            return Err(IdentityError::Origin);
        }
        Ok(())
    }

    fn websocket_token(headers: &HeaderMap) -> Result<&str, IdentityError> {
        let protocols: Vec<_> = headers
            .get_all("sec-websocket-protocol")
            .iter()
            .filter_map(|value| value.to_str().ok())
            .flat_map(|value| value.split(',').map(str::trim))
            .collect();
        if !protocols.contains(&"briareus.v1") {
            return Err(IdentityError::Unauthorized);
        }
        let mut tokens = protocols
            .iter()
            .filter_map(|value| value.strip_prefix("bearer."));
        let token = tokens.next().ok_or(IdentityError::Unauthorized)?;
        if tokens.next().is_some() {
            return Err(IdentityError::Unauthorized);
        }
        Ok(token)
    }

    pub async fn websocket_principal(
        &self,
        headers: &HeaderMap,
    ) -> Result<Principal, IdentityError> {
        self.require_public_origin(headers).await?;
        if headers.contains_key(header::AUTHORIZATION) {
            return self.request_principal(headers).await;
        }
        self.verify(Self::websocket_token(headers)?).await
    }

    pub async fn require_mutation(&self, headers: &HeaderMap) -> Result<Principal, IdentityError> {
        let principal = self.request_principal(headers).await?;
        self.require_public_origin(headers).await?;
        if !principal.is_active() {
            return Err(IdentityError::Unauthorized);
        }
        Ok(principal)
    }
}
async fn read_json<T: serde::de::DeserializeOwned>(
    response: reqwest::Response,
) -> Result<T, IdentityError> {
    read_json_limited(response, MAX_MESSAGE).await
}

async fn read_json_limited<T: serde::de::DeserializeOwned>(
    mut response: reqwest::Response,
    max: usize,
) -> Result<T, IdentityError> {
    if response
        .content_length()
        .is_some_and(|size| size > max as u64)
    {
        return Err(IdentityError::Unavailable);
    }
    let mut data = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| IdentityError::Unavailable)?
    {
        if chunk.len() > max.saturating_sub(data.len()) {
            return Err(IdentityError::Unavailable);
        }
        data.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&data).map_err(|_| IdentityError::Unavailable)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{Query, State},
        response::{IntoResponse, Response},
        routing::{get, post},
    };
    use serde_json::{Value, json};
    use std::sync::{Arc, Mutex};
    #[derive(Clone)]
    struct Fixture(Arc<Mutex<Value>>);
    async fn meta(State(s): State<Fixture>, headers: HeaderMap) -> Response {
        assert_eq!(headers[header::HOST], HOST);
        assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
        Json(s.0.lock().unwrap().clone()).into_response()
    }
    fn auth_failure(token: &str) -> Option<StatusCode> {
        match token {
            "invalid" => Some(StatusCode::UNAUTHORIZED),
            "denied" => Some(StatusCode::FORBIDDEN),
            _ => None,
        }
    }

    fn protocol_verification_failure(token: &str) -> Option<Response> {
        match token {
            "internal-rejected" => Some(
                (
                    StatusCode::UNAUTHORIZED,
                    [(header::WWW_AUTHENTICATE, "Bearer")],
                )
                    .into_response(),
            ),
            "oversized" => Some("x".repeat(MAX_MESSAGE + 1).into_response()),
            "redirect" => Some(
                (
                    StatusCode::TEMPORARY_REDIRECT,
                    [(header::LOCATION, "https://example.test/")],
                )
                    .into_response(),
            ),
            _ => None,
        }
    }

    fn verification_failure(token: &str) -> Option<Response> {
        if let Some(status) = auth_failure(token) {
            return Some(status.into_response());
        }
        protocol_verification_failure(token)
    }

    fn fixture_principal(token: &str) -> Value {
        json!({"version":1,"node_id":if token=="wrong-node"{"other"}else{"node"},
            "subject":"sub","username":"user","display_name":"User",
            "roles":if token=="missing-role"{vec!["other"]}else{vec!["node"]},
            "expires_at":Utc::now().timestamp()+if token=="expired"{-1}else{120},
            "client_id":"test","scopes":["openid"]})
    }

    async fn verify(headers: HeaderMap, Json(value): Json<Value>) -> Response {
        assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
        let token = value["token"].as_str().unwrap();
        if let Some(response) = verification_failure(token) {
            return response;
        }
        Json(fixture_principal(token)).into_response()
    }

    async fn audit(
        headers: HeaderMap,
        Query(args): Query<std::collections::BTreeMap<String, String>>,
    ) -> Response {
        assert_eq!(headers[header::HOST], HOST);
        assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
        assert_eq!(args["cursor"], "0");
        assert_eq!(args["max_bytes"], "16384");
        Json(json!({"version":1,"cursor":0,"next_cursor":128,"eof":true,
            "total_bytes":128,"limit_bytes":65536,"records":[]}))
        .into_response()
    }
    async fn recent(
        headers: HeaderMap,
        Query(args): Query<std::collections::BTreeMap<String, String>>,
    ) -> Response {
        assert_eq!(headers[header::HOST], HOST);
        assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
        assert_eq!(args["limit"], "100");
        if let Some(cursor) = args.get("before") {
            assert_eq!(cursor, "12");
        }
        Json(json!({"version":1,"records":[],"limit":100,"scan_limited":false})).into_response()
    }
    async fn history(
        headers: HeaderMap,
        Query(args): Query<std::collections::BTreeMap<String, String>>,
    ) -> Response {
        assert_eq!(headers[header::HOST], HOST);
        assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
        Json(json!(args)).into_response()
    }

    async fn call_detail(
        headers: HeaderMap,
        Query(args): Query<std::collections::BTreeMap<String, String>>,
        Json(proof): Json<Value>,
    ) -> Response {
        assert_eq!(headers[header::HOST], HOST);
        assert_eq!(headers[header::AUTHORIZATION], "Bearer internal-fixture");
        assert_eq!(args.len(), 2);
        assert_eq!(args["node"], "node");
        assert_eq!(proof, json!({"token":"actor-fixture"}));
        match args["id"].as_str() {
            "0" => Json(json!({"version":1,"node":"node","id":0,"request":{"state":"recorded","filtered":true,"value":null},"response":{"state":"omitted"}})).into_response(),
            "1" => StatusCode::NOT_FOUND.into_response(),
            "2" => StatusCode::FORBIDDEN.into_response(),
            "3" => Json(json!({"version":1,"node":"node","id":3,"request":{"state":"recorded","filtered":false,"value":"synthetic"},"response":{"state":"not_recorded"}})).into_response(),
            _ => StatusCode::SERVICE_UNAVAILABLE.into_response(),
        }
    }

    async fn gateway_fixture(state: &Fixture) -> (GatewayIdentity, tokio::task::JoinHandle<()>) {
        let router = Router::new()
            .route(METADATA, get(meta))
            .route(VERIFY, post(verify))
            .route(AUDIT, get(audit))
            .route(AUDIT_RECENT, get(recent))
            .route("/internal/audit/v1/search", get(history))
            .route("/internal/audit/v1/metrics", get(history))
            .route("/internal/audit/v1/detail", post(call_detail))
            .with_state(state.clone());
        let socket = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = socket.local_addr().unwrap();
        let server = tokio::spawn(async move { axum::serve(socket, router).await.unwrap() });
        let secret = ServiceToken::new("internal-fixture").unwrap();
        let client = GatewayIdentity::connect_at(&secret, &format!("http://{addr}"))
            .await
            .unwrap();
        (client, server)
    }

    async fn assert_gateway_recent_audit(client: &GatewayIdentity) {
        assert_eq!(client.node_id(), "node");
        assert_eq!(
            client.audit_recent(Some(12), 100).await.unwrap()["limit"],
            100
        );
        assert_eq!(
            client.audit_recent(None, 100).await.unwrap()["records"],
            json!([])
        );
        assert_eq!(
            client.audit_recent(None, 101).await.err(),
            Some(IdentityError::Unavailable)
        );
    }

    async fn assert_gateway_audit_page(client: &GatewayIdentity) {
        assert_eq!(
            client.audit_page(0, 16384).await.unwrap()["next_cursor"],
            128
        );
        assert_eq!(
            client.audit_page(0, 1).await.err(),
            Some(IdentityError::Unavailable)
        );
    }

    async fn assert_gateway_identity_denials(client: &GatewayIdentity) {
        for (token, error) in [
            ("invalid", IdentityError::Unauthorized),
            ("denied", IdentityError::Denied),
            ("expired", IdentityError::Unauthorized),
            ("wrong-node", IdentityError::Denied),
            ("missing-role", IdentityError::Denied),
            ("internal-rejected", IdentityError::Unavailable),
            ("oversized", IdentityError::Unavailable),
            ("redirect", IdentityError::Unavailable),
        ] {
            assert_eq!(client.verify(token).await.err(), Some(error));
        }
    }

    fn bearer_headers(origin: Option<&'static str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer valid"),
        );
        if let Some(origin) = origin {
            headers.insert(header::ORIGIN, HeaderValue::from_static(origin));
        }
        headers
    }

    #[tokio::test]
    async fn call_detail_pins_node_and_rejects_unfiltered_or_forbidden_content() {
        let state = Fixture(Arc::new(Mutex::new(
            json!({"version":1,"node_id":"node","public_origin":"https://panel.example.test"}),
        )));
        let (client, server) = gateway_fixture(&state).await;
        assert_call_detail_responses(&client).await;
        server.abort();
    }

    async fn assert_call_detail_responses(client: &GatewayIdentity) {
        let captured = client.audit_detail(0, "actor-fixture").await.unwrap();
        assert!(captured.is_some());
        for hidden in [1, 2] {
            let item = client.audit_detail(hidden, "actor-fixture").await.unwrap();
            assert!(item.is_none());
        }
        assert!(client.audit_detail(3, "actor-fixture").await.is_err());
    }

    async fn assert_gateway_origin_pin(client: &GatewayIdentity, state: &Fixture) {
        let mut headers = bearer_headers(None);
        assert_eq!(
            client.require_mutation(&headers).await.err(),
            Some(IdentityError::Origin)
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://panel.example.test"),
        );
        assert_eq!(
            client.require_mutation(&headers).await.unwrap().subject,
            "sub"
        );
        assert_gateway_origin_rollover(client, state, &mut headers).await;
    }

    async fn assert_gateway_origin_rollover(
        client: &GatewayIdentity,
        state: &Fixture,
        headers: &mut HeaderMap,
    ) {
        state.0.lock().unwrap()["public_origin"] = json!("https://changed.example.test");
        assert_eq!(
            client.require_mutation(headers).await.err(),
            Some(IdentityError::Origin)
        );
        headers.insert(
            header::ORIGIN,
            HeaderValue::from_static("https://changed.example.test"),
        );
        assert!(client.require_mutation(headers).await.is_ok());
    }

    async fn assert_gateway_duplicate_and_node_drift(client: &GatewayIdentity, state: &Fixture) {
        let mut headers = bearer_headers(Some("https://changed.example.test"));
        headers.append(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer duplicate"),
        );
        assert_eq!(
            client.request_principal(&headers).await.err(),
            Some(IdentityError::Unauthorized)
        );
        state.0.lock().unwrap()["node_id"] = json!("changed-node");
        assert_eq!(
            client.public_origin().await.err(),
            Some(IdentityError::Unavailable)
        );
    }

    #[tokio::test]
    async fn gateway_authority_pin_and_fail_closed() {
        let state = Fixture(Arc::new(Mutex::new(
            json!({"version":1,"node_id":"node","public_origin":"https://panel.example.test"}),
        )));
        let (client, server) = gateway_fixture(&state).await;
        assert_gateway_recent_audit(&client).await;
        for (metrics, key, value) in [(true, "days", "30"), (false, "tool", "worker_status")] {
            let parameters = [(key.to_string(), value.to_string())].into();
            assert_eq!(
                client.call_history(metrics, &parameters).await.unwrap()[key],
                value
            );
        }
        assert_gateway_audit_page(&client).await;
        assert_gateway_identity_denials(&client).await;
        assert_gateway_origin_pin(&client, &state).await;
        assert_gateway_duplicate_and_node_drift(&client, &state).await;
        server.abort();
    }

    fn assert_internal_token_rejects_duplicate_headers() {
        let secret = ServiceToken::new("fixture").unwrap();
        let mut headers = HeaderMap::new();
        assert!(secret.authorize(&headers).is_err());
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer fixture"),
        );
        assert!(secret.authorize(&headers).is_ok());
        headers.append(
            header::AUTHORIZATION,
            HeaderValue::from_static("Bearer fixture"),
        );
        assert!(secret.authorize(&headers).is_err());
    }

    fn assert_public_origin_is_canonical() {
        for value in [
            "https://example.test/",
            "https://user@example.test",
            "http://example.test",
            "https://example.test?x",
            "https://example.test:0",
        ] {
            assert!(!valid_public_origin(value), "{value}");
        }
        assert!(valid_public_origin("http://127.0.0.1:1234"));
        assert!(valid_public_origin("https://example.test"));
    }

    #[test]
    fn internal_token_and_origin_reject_ambiguity() {
        assert_internal_token_rejects_duplicate_headers();
        assert_public_origin_is_canonical();
    }
}

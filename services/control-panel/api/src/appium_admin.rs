//! Authenticated Panel client for the independent, owner-managed Appium registry.
//! No database access, user-selected upstream host or public MCP tool mutation.
mod health;
use crate::{admin::ApiError, identity::ServiceToken, private_http::PrivateHttp};
pub(crate) use health::run_health_projection;
use reqwest::{Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use std::time::Duration;

const MANAGEMENT_PATH: &str = "/internal/appium/profiles";
const STATUS_PATH: &str = "/internal/appium/profiles/check";
const VERIFY_PATH: &str = "/internal/appium/profiles/verify";
const ORIGIN: &str = "http://appium-mcp-hand:8000";
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Profile {
    pub id: String,
    pub platform: String,
    pub server_url: String,
    pub device_id: String,
    pub device_name: String,
    pub app_id: String,
    pub activity: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub revision: i64,
    pub profiles: Vec<Profile>,
}
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Update {
    pub revision: i64,
    pub profiles: Vec<Profile>,
    #[serde(default)]
    pub verifications: Vec<Verification>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Verification {
    pub id: String,
    pub proof: String,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyCandidate {
    pub revision: i64,
    pub profile: Profile,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VerifyResult {
    pub ready: bool,
    pub proof: Option<String>,
}
#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Status {
    pub profile_id: String,
    pub ready: bool,
}

pub struct ManagementClient {
    http: PrivateHttp,
    url: Url,
}
fn valid_profile_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 64
        && id
            .bytes()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, b'-' | b'_'))
}

fn registry_rejection(status: StatusCode) -> ApiError {
    match status.as_u16() {
        409 => ApiError::conflict("Appium profile changed or is reserved; reload the registry"),
        400 | 422 => ApiError::validation("invalid Appium device profile"),
        _ => ApiError::unavailable(),
    }
}

fn verification_rejection(status: StatusCode) -> ApiError {
    match status.as_u16() {
        409 => ApiError::conflict("Appium device is reserved or registry revision changed"),
        400 | 422 => ApiError::validation("invalid or unverified Appium device"),
        _ => ApiError::unavailable(),
    }
}

impl ManagementClient {
    pub fn new(token: &ServiceToken) -> Result<Self, ApiError> {
        Self::new_at(token, ORIGIN)
    }

    fn new_at(token: &ServiceToken, origin: &str) -> Result<Self, ApiError> {
        // The shared Briareus credential authenticates the Panel as a private
        // caller. The Hand never calls the Panel for runtime state.
        let http = PrivateHttp::new(token, Duration::from_secs(10))
            .map_err(|_| ApiError::unavailable())?;
        let url = Url::parse(origin)
            .and_then(|origin| origin.join(MANAGEMENT_PATH))
            .map_err(|_| ApiError::unavailable())?;
        Ok(Self { http, url })
    }

    fn management_url(&self, path: &str) -> Url {
        let mut url = self.url.clone();
        url.set_path(path);
        url
    }

    pub async fn check(&self, profile_id: &str) -> Result<Status, ApiError> {
        if !valid_profile_id(profile_id) {
            return Err(ApiError::validation("invalid Appium profile ID"));
        }
        let mut url = self.management_url(STATUS_PATH);
        url.query_pairs_mut().append_pair("profile_id", profile_id);
        let request = self
            .http
            .request(Method::GET, url)
            .timeout(Duration::from_secs(5));
        self.http
            .json(request, 2048, |_| ApiError::unavailable())
            .await
    }

    pub async fn verify(&self, candidate: VerifyCandidate) -> Result<VerifyResult, ApiError> {
        let request = self
            .http
            .request(Method::POST, self.management_url(VERIFY_PATH))
            .timeout(Duration::from_secs(290))
            .json(&candidate);
        self.http.json(request, 2048, verification_rejection).await
    }

    pub async fn read(&self) -> Result<Snapshot, ApiError> {
        self.request(None).await
    }

    pub async fn update(&self, update: Update) -> Result<Snapshot, ApiError> {
        self.request(Some(update)).await
    }

    async fn request(&self, update: Option<Update>) -> Result<Snapshot, ApiError> {
        let method = if update.is_some() {
            Method::PUT
        } else {
            Method::GET
        };
        let mut request = self.http.request(method, self.url.clone());
        if let Some(update) = update {
            request = request.json(&update);
        }
        let snapshot: Snapshot = self
            .http
            .json(request, 256 * 1024, registry_rejection)
            .await?;
        if snapshot.revision < 1 || snapshot.profiles.len() > 256 {
            return Err(ApiError::unavailable());
        }
        Ok(snapshot)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::Query,
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::get,
    };
    use serde_json::json;

    const TOKEN: &str = "fixture-briareus-internal-service-token-00000000001";

    fn valid(headers: &HeaderMap) -> bool {
        headers
            .get(reqwest::header::AUTHORIZATION)
            .is_some_and(|value| value.as_bytes() == format!("Bearer {TOKEN}").as_bytes())
    }

    async fn read(headers: HeaderMap) -> Response {
        if !valid(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        Json(json!({"revision": 1, "profiles": []})).into_response()
    }

    async fn update(headers: HeaderMap, Json(body): Json<Update>) -> Response {
        if !valid(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if body.revision != 1 || !body.profiles.is_empty() {
            return StatusCode::CONFLICT.into_response();
        }
        Json(json!({"revision": 2, "profiles": []})).into_response()
    }

    async fn verify(headers: HeaderMap, Json(body): Json<VerifyCandidate>) -> Response {
        if !valid(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        if body.revision != 1 || body.profile.id != "android-test" {
            return StatusCode::CONFLICT.into_response();
        }
        Json(json!({"ready":true, "proof":"synthetic-verified-proof"})).into_response()
    }

    #[derive(Deserialize)]
    struct StatusQuery {
        profile_id: String,
    }
    async fn status(headers: HeaderMap, Query(query): Query<StatusQuery>) -> Response {
        if !valid(&headers) {
            return StatusCode::UNAUTHORIZED.into_response();
        }
        Json(json!({"profile_id":query.profile_id,"ready":true})).into_response()
    }

    fn fixture_router() -> Router {
        Router::new()
            .route(MANAGEMENT_PATH, get(read).put(update))
            .route(STATUS_PATH, get(status))
            .route(VERIFY_PATH, axum::routing::post(verify))
    }

    async fn start_fixture() -> (String, tokio::task::JoinHandle<()>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let serving =
            tokio::spawn(async move { axum::serve(listener, fixture_router()).await.unwrap() });
        (origin, serving)
    }

    fn fixture_candidate() -> VerifyCandidate {
        VerifyCandidate {
            revision: 1,
            profile: Profile {
                id: "android-test".into(),
                platform: "android".into(),
                server_url: "http://127.0.0.1:4723".into(),
                device_id: "emulator-5554".into(),
                device_name: "Android test".into(),
                app_id: "com.android.settings".into(),
                activity: Some(".Settings".into()),
            },
        }
    }

    fn empty_update() -> Update {
        Update {
            revision: 1,
            profiles: vec![],
            verifications: vec![],
        }
    }

    async fn assert_authorized_registry(client: &ManagementClient) {
        assert_eq!(client.read().await.unwrap().revision, 1);
        assert_eq!(client.update(empty_update()).await.unwrap().revision, 2);
        assert!(client.check("android-test").await.unwrap().ready);
    }

    async fn assert_authorized_candidate(client: &ManagementClient, candidate: &VerifyCandidate) {
        let verified = client.verify(candidate.clone()).await.unwrap();
        assert!(verified.ready);
        assert_eq!(verified.proof.as_deref(), Some("synthetic-verified-proof"));
        assert!(
            client
                .verify(VerifyCandidate {
                    revision: 2,
                    ..candidate.clone()
                })
                .await
                .is_err()
        );
    }

    async fn assert_unauthorized_registry(client: &ManagementClient) {
        assert!(client.read().await.is_err());
        assert!(client.update(empty_update()).await.is_err());
        assert!(client.check("android-test").await.is_err());
    }

    #[tokio::test]
    async fn panel_uses_existing_service_token_for_appium_management() {
        let (origin, serving) = start_fixture().await;
        let token = ServiceToken::new(TOKEN).unwrap();
        let client = ManagementClient::new_at(&token, &origin).unwrap();
        assert_authorized_registry(&client).await;
        let candidate = fixture_candidate();
        assert_authorized_candidate(&client, &candidate).await;
        // The same protected endpoint rejects any other internal credential.
        let wrong = ServiceToken::new("unrelated-service-token").unwrap();
        let unauthorized = ManagementClient::new_at(&wrong, &origin).unwrap();
        assert_unauthorized_registry(&unauthorized).await;
        assert!(unauthorized.verify(candidate).await.is_err());
        serving.abort();
    }
}

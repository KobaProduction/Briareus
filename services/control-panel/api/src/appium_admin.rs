//! Authenticated Panel client for the independent, owner-managed Appium registry.
//! No database access, user-selected upstream host or public MCP tool mutation.
mod health;
use crate::{admin::ApiError, identity::ServiceToken};
pub(crate) use health::run_health_projection;
use reqwest::{Client, Method, Url, header};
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
    http: Client,
    url: Url,
}
impl ManagementClient {
    pub fn new(token: &ServiceToken) -> Result<Self, ApiError> {
        Self::new_at(token, ORIGIN)
    }

    fn new_at(token: &ServiceToken, origin: &str) -> Result<Self, ApiError> {
        // The shared Briareus service credential authenticates the Panel as a
        // private caller. Browser-session authority is checked at the API edge;
        // the Appium Hand never calls back to the Panel for runtime state.
        let mut headers = header::HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            token.header().map_err(|_| ApiError::unavailable())?,
        );
        let http = Client::builder()
            .no_proxy()
            .default_headers(headers)
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(3))
            .timeout(Duration::from_secs(10))
            .build()
            .map_err(|_| ApiError::unavailable())?;
        let url = Url::parse(origin)
            .map_err(|_| ApiError::unavailable())?
            .join(MANAGEMENT_PATH)
            .map_err(|_| ApiError::unavailable())?;
        Ok(Self { http, url })
    }
    pub async fn check(&self, profile_id: &str) -> Result<Status, ApiError> {
        if profile_id.is_empty()
            || profile_id.len() > 64
            || !profile_id
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-' || c == b'_')
        {
            return Err(ApiError::validation("invalid Appium profile ID"));
        }
        let mut url = self.url.clone();
        url.set_path(STATUS_PATH);
        url.query_pairs_mut().append_pair("profile_id", profile_id);
        let response = self
            .http
            .get(url)
            .timeout(Duration::from_secs(5))
            .send()
            .await
            .map_err(|_| ApiError::unavailable())?;
        if !response.status().is_success() {
            return Err(ApiError::unavailable());
        }
        let body = response
            .bytes()
            .await
            .map_err(|_| ApiError::unavailable())?;
        if body.len() > 2048 {
            return Err(ApiError::unavailable());
        }
        serde_json::from_slice(&body).map_err(|_| ApiError::unavailable())
    }
    pub async fn verify(&self, candidate: VerifyCandidate) -> Result<VerifyResult, ApiError> {
        let mut url = self.url.clone();
        url.set_path(VERIFY_PATH);
        let response = self
            .http
            .post(url)
            .timeout(Duration::from_secs(290))
            .json(&candidate)
            .send()
            .await
            .map_err(|_| ApiError::unavailable())?;
        if !response.status().is_success() {
            return Err(match response.status().as_u16() {
                409 => ApiError::conflict("Appium device is reserved or registry revision changed"),
                400 | 422 => ApiError::validation("invalid or unverified Appium device"),
                _ => ApiError::unavailable(),
            });
        }
        let body = response
            .bytes()
            .await
            .map_err(|_| ApiError::unavailable())?;
        if body.len() > 2048 {
            return Err(ApiError::unavailable());
        }
        serde_json::from_slice(&body).map_err(|_| ApiError::unavailable())
    }
    pub async fn read(&self) -> Result<Snapshot, ApiError> {
        self.request(None).await
    }
    pub async fn update(&self, update: Update) -> Result<Snapshot, ApiError> {
        self.request(Some(update)).await
    }
    async fn request(&self, update: Option<Update>) -> Result<Snapshot, ApiError> {
        let mut req = self.http.request(
            if update.is_some() {
                Method::PUT
            } else {
                Method::GET
            },
            self.url.clone(),
        );
        if let Some(update) = update {
            req = req.json(&update);
        }
        let mut response = req.send().await.map_err(|_| ApiError::unavailable())?;
        if !response.status().is_success() {
            return Err(match response.status().as_u16() {
                409 => {
                    ApiError::conflict("Appium profile changed or is reserved; reload the registry")
                }
                400 | 422 => ApiError::validation("invalid Appium device profile"),
                _ => ApiError::unavailable(),
            });
        }
        const MAX: usize = 256 * 1024;
        if response
            .content_length()
            .is_some_and(|size| size > MAX as u64)
        {
            return Err(ApiError::unavailable());
        }
        let mut bytes = Vec::new();
        while let Some(chunk) = response
            .chunk()
            .await
            .map_err(|_| ApiError::unavailable())?
        {
            if bytes.len() + chunk.len() > MAX {
                return Err(ApiError::unavailable());
            }
            bytes.extend_from_slice(&chunk);
        }
        let snapshot: Snapshot =
            serde_json::from_slice(&bytes).map_err(|_| ApiError::unavailable())?;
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
            .get(header::AUTHORIZATION)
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

    #[tokio::test]
    async fn panel_uses_existing_service_token_for_appium_management() {
        let app = Router::new()
            .route(MANAGEMENT_PATH, get(read).put(update))
            .route(STATUS_PATH, get(status))
            .route(VERIFY_PATH, axum::routing::post(verify));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let serving = tokio::spawn(async move { axum::serve(listener, app).await.unwrap() });

        let token = ServiceToken::new(TOKEN).unwrap();
        let client = ManagementClient::new_at(&token, &origin).unwrap();
        assert_eq!(client.read().await.unwrap().revision, 1);
        assert_eq!(
            client
                .update(Update {
                    revision: 1,
                    profiles: vec![],
                    verifications: vec![],
                })
                .await
                .unwrap()
                .revision,
            2
        );
        assert!(client.check("android-test").await.unwrap().ready);
        let candidate = VerifyCandidate {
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
        };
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

        // The same protected endpoint rejects any other internal credential.
        let wrong = ServiceToken::new("unrelated-service-token").unwrap();
        let unauthorized = ManagementClient::new_at(&wrong, &origin).unwrap();
        assert!(unauthorized.read().await.is_err());
        assert!(
            unauthorized
                .update(Update {
                    revision: 1,
                    profiles: vec![],
                    verifications: vec![],
                })
                .await
                .is_err()
        );
        assert!(unauthorized.check("android-test").await.is_err());
        assert!(unauthorized.verify(candidate).await.is_err());
        serving.abort();
    }
}

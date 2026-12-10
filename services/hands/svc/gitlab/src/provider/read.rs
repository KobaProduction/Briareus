use briareus_git::{
    files::{content_fields, decode_content},
    read::{FileEncoding, FileInput, ReadOperation, selected_account},
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ResolvedAccount,
    http::{
        ApiSegment::{self, Literal, Opaque},
        JsonResponse,
    },
};
use reqwest::{Method, header::HeaderMap};
use serde_json::{Value, json};

use super::GitLab;

// GitLab may include runner registration credentials and authenticated
// import URLs in Owner-level project metadata. Preserve the ordinary
// project shape and fork relationship, not those sensitive fields.
fn safe_project(mut project: Value) -> Value {
    if let Some(fields) = project.as_object_mut() {
        for key in [
            "runners_token",
            "runner_token",
            "builds_token",
            "import_url",
            "import_error",
        ] {
            fields.remove(key);
        }
        if let Some(parent) = fields.get_mut("forked_from_project") {
            *parent = safe_project(std::mem::take(parent));
        }
    }
    project
}

pub(super) struct ReadClient {
    pub(super) account_id: String,
    pub(super) authenticated: Option<JsonHttp>,
    anonymous: JsonHttp,
    job_token: bool,
    used_public_fallback: std::sync::atomic::AtomicBool,
}
impl ReadClient {
    pub(super) fn new(
        provider: &GitLab,
        account: Option<ResolvedAccount>,
    ) -> Result<Self, HandError> {
        let (account_id, origin, tls, ca) = match &account {
            Some(a) => (
                a.id.clone(),
                a.base_url.as_str(),
                a.verify_tls,
                a.ca_cert_pem.as_deref(),
            ),
            None => ("public".into(), "https://gitlab.com", true, None),
        };
        let base = format!("{}/api/v4", origin.trim_end_matches('/'));
        let anonymous =
            JsonHttp::anonymous(&base, tls, ca, HeaderMap::new())?.with_provider_scope("gitlab");
        let authenticated = account.as_ref().map(|a| provider.client(a)).transpose()?;
        Ok(Self {
            account_id,
            authenticated,
            anonymous,
            job_token: account.as_ref().is_some_and(|a| a.auth_type == "job_token"),
            used_public_fallback: std::sync::atomic::AtomicBool::new(false),
        })
    }

    pub(super) fn raw_client(&self) -> &JsonHttp {
        self.authenticated.as_ref().unwrap_or(&self.anonymous)
    }
    pub(super) async fn get(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
    ) -> Result<JsonResponse, HandError> {
        self.raw_client()
            .json_response(Method::GET, segments, query, None)
            .await
    }

    // Only explicitly repository-scoped reads may use public fallback.
    // Rejected credentials and job tokens must never be treated as public access.
    async fn get_public(
        &self,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
    ) -> Result<JsonResponse, HandError> {
        match self.get(segments, query).await {
            Err(error @ (HandError::Forbidden | HandError::UpstreamStatus(404)))
                if self.authenticated.is_some() && !self.job_token =>
            {
                let response = self
                    .anonymous
                    .json_response(Method::GET, segments, query, None)
                    .await
                    .map_err(|fallback| match fallback {
                        HandError::Unauthorized
                        | HandError::Forbidden
                        | HandError::UpstreamStatus(404) => error,
                        failure => failure,
                    })?;
                self.used_public_fallback
                    .store(true, std::sync::atomic::Ordering::Relaxed);
                Ok(response)
            }
            result => result,
        }
    }

    pub(super) fn annotate(&self, mut result: Value) -> Value {
        if self.job_token {
            result["access_mode"] = json!("ci_job_token");
        } else if self
            .used_public_fallback
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            result["access_mode"] = json!("public_read_fallback");
        }
        result
    }
    async fn file(&self, v: FileInput) -> Result<Value, HandError> {
        let reference = v
            .ref_name
            .as_deref()
            .filter(|v| !v.is_empty())
            .unwrap_or("HEAD");
        let path = v.path.trim_matches('/');
        let response = self
            .repository(
                &v.repository,
                &[Literal("files"), Opaque(path)],
                &[("ref", reference)],
            )
            .await?;
        let data = response.body;
        if !data.is_object() || data["encoding"] != "base64" {
            return Err(HandError::InvalidResponse);
        }
        let raw = match v.encoding {
            FileEncoding::Utf8 => {
                decode_content(data["content"].as_str().ok_or(HandError::InvalidResponse)?)?
            }
            FileEncoding::Base64 => {
                let commit = data["commit_id"]
                    .as_str()
                    .filter(|v| !v.is_empty())
                    .ok_or(HandError::InvalidResponse)?;
                let http = if self
                    .used_public_fallback
                    .load(std::sync::atomic::Ordering::Relaxed)
                {
                    &self.anonymous
                } else {
                    self.raw_client()
                };
                let bytes = http
                    .read_bytes(
                        &[
                            Literal("projects"),
                            Opaque(v.repository.trim()),
                            Literal("repository"),
                            Literal("files"),
                            Opaque(path),
                            Literal("raw"),
                        ],
                        &[("ref", commit)],
                        8 * 1024 * 1024,
                    )
                    .await?;
                if data["size"]
                    .as_u64()
                    .is_some_and(|size| size != bytes.len() as u64)
                {
                    return Err(HandError::InvalidResponse);
                }
                bytes
            }
        };
        let mut result = json!({"profile_id":self.account_id,"project":v.repository,
            "path":data.get("file_path").cloned().unwrap_or(json!(v.path)),"ref":reference,
            "blob_id":data["blob_id"],"commit_id":data["commit_id"],"last_commit_id":data["last_commit_id"],"size":data["size"]});
        result.as_object_mut().unwrap().extend(
            content_fields(&raw, v.encoding)
                .as_object()
                .unwrap()
                .clone(),
        );
        Ok(result)
    }
    async fn repository(
        &self,
        project: &str,
        path: &[ApiSegment<'_>],
        query: &[(&str, &str)],
    ) -> Result<JsonResponse, HandError> {
        if project.trim().is_empty() {
            return Err(HandError::Invalid(
                "project must be a numeric id or path_with_namespace".into(),
            ));
        }
        let mut segments = vec![
            Literal("projects"),
            Opaque(project.trim()),
            Literal("repository"),
        ];
        segments.extend_from_slice(path);
        self.get_public(&segments, query)
            .await
            .map_err(HandError::resource_rejection)
    }
}

impl GitLab {
    pub(super) async fn read_repository<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReadOperation,
    ) -> Result<Value, HandError> {
        let account = selected_account(directory, operation.account_id()).await?;
        super::require_job_operation(
            account.as_ref(),
            matches!(
                &operation,
                ReadOperation::GitLabBranches(_) | ReadOperation::Tags(_)
            ),
        )?;
        let client = ReadClient::new(self, account)?;
        let result = match operation {
            ReadOperation::File(v) => client.file(v).await,
            ReadOperation::GitLabCompare(v) => {
                let response = client
                    .repository(
                        &v.project,
                        &[Literal("compare")],
                        &[
                            ("from", &v.from_ref),
                            ("to", &v.to_ref),
                            ("straight", if v.straight { "true" } else { "false" }),
                        ],
                    )
                    .await?;
                Ok(
                    json!({"profile_id":client.account_id,"project":v.project,"comparison":response.body}),
                )
            }
            ReadOperation::Tree(v) => {
                let page = v.page.to_string();
                let per_page = v.per_page.to_string();
                let mut query = vec![
                    ("ref", v.ref_name.as_str()),
                    ("recursive", if v.recursive { "true" } else { "false" }),
                    ("page", &page),
                    ("per_page", &per_page),
                ];
                if !v.path.is_empty() {
                    query.insert(0, ("path", &v.path));
                }
                let data = client
                    .repository(&v.project, &[Literal("tree")], &query)
                    .await?;
                Ok(
                    json!({"profile_id":client.account_id,"project":v.project,"items":array(&data.body)?,"page":v.page,"per_page":v.per_page,"next_page":data.next_page}),
                )
            }
            ReadOperation::GitLabSearch(v) => {
                let page = v.page.to_string();
                let per_page = v.per_page.to_string();
                let mut query = vec![
                    ("scope", "blobs"),
                    ("search", v.search.as_str()),
                    ("page", &page),
                    ("per_page", &per_page),
                ];
                if !v.ref_name.is_empty() {
                    query.push(("ref", &v.ref_name));
                }
                let data = client
                    .get(
                        &[
                            Literal("projects"),
                            Opaque(v.project.trim()),
                            Literal("search"),
                        ],
                        &query,
                    )
                    .await?;
                Ok(
                    json!({"profile_id":client.account_id,"project":v.project,"results":array(&data.body)?,"page":v.page,"per_page":v.per_page,"next_page":data.next_page}),
                )
            }
            ReadOperation::Commit(v) => {
                let data = client
                    .repository(
                        &v.repository,
                        &[Literal("commits"), Opaque(&v.ref_name)],
                        &[],
                    )
                    .await?;
                let diff = client
                    .repository(
                        &v.repository,
                        &[Literal("commits"), Opaque(&v.ref_name), Literal("diff")],
                        &[],
                    )
                    .await?;
                Ok(
                    json!({"profile_id":client.account_id,"project":v.repository,"commit":data.body,"diff":array(&diff.body)?}),
                )
            }
            ReadOperation::Tags(v) => {
                let page = v.page.to_string();
                let per_page = v.per_page.to_string();
                let data = client
                    .repository(
                        &v.repository,
                        &[Literal("tags")],
                        &[("per_page", &per_page), ("page", &page)],
                    )
                    .await?;
                let tags = array(&data.body)?
                    .iter()
                    .map(tag_summary)
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(
                    json!({"repository":v.repository,"tags":tags,"page":v.page,"next_page":data.next_page}),
                )
            }
            ReadOperation::GitLabCommits(v) => {
                let page = v.page.to_string();
                let per_page = v.per_page.to_string();
                let mut query = vec![("page", page.as_str()), ("per_page", per_page.as_str())];
                if !v.ref_name.is_empty() {
                    query.push(("ref_name", &v.ref_name));
                }
                if !v.path.is_empty() {
                    query.push(("path", &v.path));
                }
                let data = client
                    .repository(&v.project, &[Literal("commits")], &query)
                    .await?;
                Ok(
                    json!({"profile_id":client.account_id,"project":v.project,"commits":array(&data.body)?,"next_page":data.next_page}),
                )
            }
            ReadOperation::GitLabBranches(v) => {
                let page = v.page.to_string();
                let per_page = v.per_page.to_string();
                let mut query = vec![("page", page.as_str()), ("per_page", per_page.as_str())];
                if !v.search.is_empty() {
                    query.push(("search", &v.search));
                }
                let data = client
                    .repository(&v.project, &[Literal("branches")], &query)
                    .await?;
                Ok(
                    json!({"profile_id":client.account_id,"project":v.project,"branches":array(&data.body)?,"next_page":data.next_page}),
                )
            }
            ReadOperation::ProjectStatus(v) => {
                let data = client
                    .get_public(&[Literal("projects"), Opaque(v.project.trim())], &[])
                    .await?;
                if !data.body.is_object() {
                    return Err(HandError::InvalidResponse);
                }
                Ok(json!({"account_id":client.account_id,"project":safe_project(data.body)}))
            }
            ReadOperation::Projects(v) => {
                if client.authenticated.is_none()
                    && (v.membership || v.owned || v.min_access_level != 0)
                {
                    return Err(HandError::Invalid("public project listing requires membership=false, owned=false and min_access_level=0".into()));
                }
                if v.page <= 0 || !(1..=100).contains(&v.per_page) {
                    return Err(HandError::Invalid(
                        "page must be > 0 and per_page must be between 1 and 100".into(),
                    ));
                }
                let page = v.page.to_string();
                let per_page = v.per_page.to_string();
                let min = v.min_access_level.to_string();
                let mut query = vec![
                    ("membership", if v.membership { "true" } else { "false" }),
                    ("owned", if v.owned { "true" } else { "false" }),
                    ("simple", "true"),
                    ("page", &page),
                    ("per_page", &per_page),
                    ("order_by", "path"),
                    ("sort", "asc"),
                ];
                if !v.search.trim().is_empty() {
                    query.push(("search", v.search.trim()));
                }
                if v.min_access_level != 0 {
                    query.push(("min_access_level", &min));
                }
                let data = client
                    .get(&[Literal("projects")], &query)
                    .await
                    .map_err(HandError::credential_rejection)?;
                Ok(
                    json!({"account_id":client.account_id, "projects":array(&data.body)?.iter().cloned().map(safe_project).collect::<Vec<_>>(),"page":v.page,"per_page":v.per_page,
                    "next_page":data.next_page,"total":data.total,"total_pages":data.total_pages}),
                )
            }
            _ => Err(HandError::Invalid("unknown GitLab read operation".into())),
        }?;
        Ok(client.annotate(result))
    }
}

fn array(value: &Value) -> Result<&Vec<Value>, HandError> {
    value.as_array().ok_or(HandError::InvalidResponse)
}
fn tag_summary(tag: &Value) -> Result<Value, HandError> {
    let name = tag["name"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or(HandError::InvalidResponse)?;
    let sha = tag["commit"]["id"]
        .as_str()
        .filter(|v| !v.is_empty())
        .ok_or(HandError::InvalidResponse)?;
    Ok(json!({"name":name,"sha":sha}))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::{OriginalUri, State},
        http::{HeaderMap, StatusCode},
        response::{IntoResponse, Response},
        routing::get,
    };
    use briareus_git::application::SourceControl;
    use briareus_hand_core::{AccountDirectory, ResolvedAccount};
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    #[derive(Default)]
    struct Fixture {
        resolves: Arc<AtomicUsize>,
        anonymous_reads: AtomicUsize,
    }

    #[derive(Clone)]
    struct FixtureDirectory {
        origin: String,
        resolves: Arc<AtomicUsize>,
    }
    impl FixtureDirectory {
        fn new(origin: &str, resolves: Arc<AtomicUsize>) -> Self {
            Self {
                origin: origin.into(),
                resolves,
            }
        }
    }
    impl AccountDirectory for FixtureDirectory {
        fn provider(&self) -> &str {
            "gitlab"
        }
        async fn sources(&self) -> Result<Value, HandError> {
            Ok(json!({"sources":[],"count":0}))
        }
        async fn resolve(&self, selector: &str) -> Result<ResolvedAccount, HandError> {
            if selector == "panel-denied" {
                return Err(HandError::Unauthorized);
            }
            self.resolves.fetch_add(1, Ordering::Relaxed);
            let auth = if selector.starts_with("job") {
                "job_token"
            } else if selector == "bearer" {
                "bearer"
            } else {
                "private_token"
            };
            let id = if selector == "fixture" {
                "fixture-id"
            } else {
                selector
            };
            let credential = if selector == "fixture" {
                "fixture-token"
            } else {
                selector
            };
            serde_json::from_value(json!({
                "id":id, "alias":selector, "provider":"gitlab", "auth_type":auth,
                "base_url":self.origin, "credential":credential,
                "enabled":true, "verify_tls":true
            }))
            .map_err(|_| HandError::InvalidResponse)
        }
    }
    async fn fixture(
        State(state): State<Arc<Fixture>>,
        uri: OriginalUri,
        headers: HeaderMap,
    ) -> Response {
        let path = uri.0.path();
        let auth = headers.get("private-token").and_then(|v| v.to_str().ok());
        if auth.is_none() {
            state.anonymous_reads.fetch_add(1, Ordering::Relaxed);
        } else {
            assert_eq!(auth, Some("fixture-token"));
        }
        match path {
            "/api/v4/projects" => {
                assert_eq!(
                    uri.0.query(),
                    Some(
                        "membership=true&owned=false&simple=true&page=1&per_page=100&order_by=path&sort=asc&search=repo"
                    )
                );
                (
                    [
                        ("x-next-page", "2"),
                        ("x-total", "101"),
                        ("x-total-pages", "2"),
                    ],
                    Json(json!([{"id":7,"path_with_namespace":"team/sub/repo","runners_token":"fixture-secret"}])),
                )
                    .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo" => {
                Json(json!({"id":7,"path_with_namespace":"team/sub/repo","visibility":"private","runners_token":"fixture-secret","import_url":"https://fixture-secret@example.test/project"}))
                    .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/commits/feature%2Fbranch" => {
                Json(json!({"id":"abc","message":"subject"})).into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/commits/feature%2Fbranch/diff" => {
                Json(json!([{"new_path":"src/lib.rs","diff":"fixture"}])).into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/commits" => {
                assert_eq!(
                    uri.0.query(),
                    Some("page=1&per_page=100&ref_name=main&path=src%2Flib.rs")
                );
                ([("x-next-page", "2")], Json(json!([{"id":"abc"}]))).into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/branches" => {
                assert_eq!(uri.0.query(), Some("page=1&per_page=100&search=main"));
                (
                    [("x-next-page", "")],
                    Json(json!([{"name":"main","protected":true}])),
                )
                    .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/tags" => {
                assert_eq!(uri.0.query(), Some("per_page=100&page=1"));
                (
                    [("x-next-page", "2")],
                    Json(json!([{"name":"v1","commit":{"id":"abc"}}])),
                )
                    .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/compare" => {
                assert_eq!(
                    uri.0.query(),
                    Some("from=main&to=feature%2Fbranch&straight=true")
                );
                Json(json!({"compare_same_ref":false,"commits":[{"id":"abc"}],"diffs":[]}))
                    .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/tree" => {
                assert_eq!(
                    uri.0.query(),
                    Some("path=src&ref=main&recursive=true&page=1&per_page=100")
                );
                (
                    [("x-next-page", "2")],
                    Json(json!([{"path":"src/fixture.bin","id":"blob","type":"blob"}])),
                )
                    .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/search" => {
                assert_eq!(
                    uri.0.query(),
                    Some("scope=blobs&search=needle&page=1&per_page=100&ref=main")
                );
                (
                    [("x-next-page", "2")],
                    Json(json!([{"path":"src/fixture.bin","data":"needle"}])),
                )
                    .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/files/src%2Ffixture.bin" => {
                assert_eq!(uri.0.query(), Some("ref=HEAD"));
                // Metadata may contain transformed text; only raw is the exact original bytes.
                Json(
                    json!({"encoding":"base64","content":"YQ==","file_path":"src/fixture.bin",
                    "blob_id":"blob","commit_id":"pinned","last_commit_id":"last","size":4}),
                )
                .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/files/src%2Ffixture.bin/raw" => {
                assert_eq!(auth, Some("fixture-token"));
                assert_eq!(uri.0.query(), Some("ref=pinned"));
                (StatusCode::OK, vec![97u8, 255, 0, 98]).into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/files/mismatch" => Json(json!({
                "encoding":"base64","content":"YQ==","commit_id":"pinned","size":99}))
            .into_response(),
            "/api/v4/projects/team%2Fsub%2Frepo/repository/files/mismatch/raw" => {
                assert_eq!(uri.0.query(), Some("ref=pinned"));
                (StatusCode::OK, vec![97u8]).into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/files/redirect" => Json(json!({
                "encoding":"base64","content":"YQ==","commit_id":"pinned","size":1}))
            .into_response(),
            "/api/v4/projects/team%2Fsub%2Frepo/repository/files/redirect/raw" => {
                assert_eq!(uri.0.query(), Some("ref=pinned"));
                (
                    StatusCode::FOUND,
                    [("location", "https://127.0.0.1/private")],
                )
                    .into_response()
            }
            "/api/v4/projects/team%2Fsub%2Frepo/repository/files/missing-commit" => Json(json!({
                "encoding":"base64","content":"YQ==","size":1}))
            .into_response(),
            "/api/v4/projects/team%2Fsub%2Frepo/repository/files/missing-commit/raw" => {
                panic!("unpinned raw read")
            }
            "/api/v4/projects/public%2Frepo" => {
                if auth.is_some() {
                    (StatusCode::FORBIDDEN, Json(json!({"message":"denied"}))).into_response()
                } else {
                    Json(json!({"id":8,"visibility":"public"})).into_response()
                }
            }
            _ => (StatusCode::NOT_FOUND, Json(json!({"message":"missing"}))).into_response(),
        }
    }

    #[tokio::test]
    async fn credential_scope_is_fail_closed_and_job_token_uses_job_identity() {
        use axum::routing::any;
        use briareus_git::policy::CommitIdentity;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let calls = Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let requests = calls.clone();
        let router = Router::new()
            .fallback(any(move |uri: OriginalUri, headers: HeaderMap| {
                let requests = requests.clone();
                async move {
                    let path = uri.0.path();
                    requests.lock().unwrap().push(path.to_owned());
                    let private = headers.get("private-token").and_then(|v| v.to_str().ok());
                    let job = headers.get("job-token").and_then(|v| v.to_str().ok());
                    let bearer = headers.get("authorization").and_then(|v| v.to_str().ok());
                    if private == Some("bad") {
                        return (StatusCode::UNAUTHORIZED, Json(json!({"message":"invalid"}))).into_response();
                    }
                    if job == Some("job-expired") {
                        return (StatusCode::NOT_FOUND, Json(json!({"message":"missing"}))).into_response();
                    }
                    if job == Some("job") {
                        return match path {
                            "/api/v4/job" => Json(json!({"id":91,"status":"running","pipeline":{"id":12,"project_id":7},"token":"fixture-secret","user":{"email":"not-a-signature@example.test"}})).into_response(),
                            "/api/v4/projects/team%2Frepo/repository/branches" => Json(json!([{"name":"main","commit":{"id":"abc"}}])).into_response(),
                            "/api/v4/projects/team%2Frepo/repository/tags" => Json(json!([{"name":"v1","commit":{"id":"abc"}}])).into_response(),
                            "/api/v4/projects/team%2Frepo/merge_requests" => Json(json!([])).into_response(),
                            "/api/v4/projects/team%2Frepo/merge_requests/1" => Json(json!({"iid":1,"state":"opened"})).into_response(),
                            "/api/v4/projects/team%2Frepo/merge_requests/1/notes" => Json(json!([])).into_response(),
                            "/api/v4/projects/team%2Frepo/jobs/1/artifacts" => vec![1u8,2,3].into_response(),
                            _ => panic!("unsupported job-token provider request: {path}"),
                        };
                    }
                    match path {
                        "/api/v4/projects/team%2Frepo/repository/files/fallback-down" if private.is_none() =>
                            (StatusCode::SERVICE_UNAVAILABLE, Json(json!({}))).into_response(),
                        "/api/v4/projects" => Json(json!([])).into_response(),
                        "/api/v4/user" if private == Some("pat") || bearer == Some("Bearer bearer") => Json(json!({"id":7,"username":"fixture"})).into_response(),
                        "/api/v4/personal_access_tokens/self" => (StatusCode::NOT_FOUND, Json(json!({}))).into_response(),
                        _ => (StatusCode::NOT_FOUND, Json(json!({}))).into_response(),
                    }
                }
            }));
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let app = SourceControl::new(
            FixtureDirectory::new(&origin, Arc::new(AtomicUsize::new(0))),
            GitLab::default(),
        )
        .unwrap();
        let internal = app
            .read("list_projects", json!({"account_id":"panel-denied"}))
            .await
            .unwrap_err();
        assert!(matches!(internal, HandError::Unauthorized));
        assert!(!internal.is_caller_rejection());
        for (path, code, rejected) in [("missing", 404, true), ("fallback-down", 503, false)] {
            let failure = app
                .read(
                    "get_file",
                    json!({"account_id":"pat","repository":"team/repo","path":path}),
                )
                .await
                .unwrap_err();
            assert!(
                matches!(failure.root_cause(), HandError::UpstreamStatus(status) if *status == code)
            );
            assert_eq!(failure.is_caller_rejection(), rejected);
        }
        let rejected = app
            .read("list_projects", json!({"account_id":"bad"}))
            .await
            .unwrap_err();
        assert!(matches!(rejected.root_cause(), HandError::Unauthorized));
        assert!(rejected.is_caller_rejection());
        for tool in ["account_status", "account_capabilities"] {
            let rejected = app
                .account(tool, json!({"account_id":"bad"}))
                .await
                .unwrap_err();
            assert!(matches!(rejected.root_cause(), HandError::Unauthorized));
            assert!(rejected.is_caller_rejection());
        }
        assert!(matches!(
            app.read(
                "project_status",
                json!({"account_id":"bad","project":"team/repo"})
            )
            .await,
            Err(HandError::Unauthorized)
        ));
        for account in ["pat", "bearer"] {
            let v = app
                .account("account_capabilities", json!({"account_id":account}))
                .await
                .unwrap();
            assert_eq!(v["provider_permissions_known"], false);
        }
        let status = app
            .account("account_status", json!({"account_id":"job"}))
            .await
            .unwrap();
        assert_eq!(status["authenticated_job"]["id"], 91);
        assert!(status["authenticated_user"].is_null());
        assert!(!status.to_string().contains("fixture-secret"));
        let caps = app
            .account("account_capabilities", json!({"account_id":"job"}))
            .await
            .unwrap();
        assert_eq!(caps["permission_scope"], "ci-job-endpoint-dependent");
        assert!(!caps.to_string().contains("repository_write"));
        assert!(matches!(
            app.account("account_status", json!({"account_id":"job-expired"}))
                .await,
            Err(HandError::UpstreamStatus(404))
        ));
        let p = "team/repo";
        assert!(
            app.read("list_branches", json!({"account_id":"job","project":p}))
                .await
                .is_ok()
        );
        assert!(
            app.read("list_tags", json!({"account_id":"job","repository":p}))
                .await
                .is_ok()
        );
        assert!(
            app.review(
                "list_merge_requests",
                json!({"account_id":"job","project":p})
            )
            .await
            .is_ok()
        );
        assert!(
            app.review(
                "get_merge_request",
                json!({"account_id":"job","project":p,"iid":1})
            )
            .await
            .is_ok()
        );
        assert!(
            app.collaborate(
                "list_notes",
                json!({"account_id":"job","project":p,"target":"merge_request","iid":1})
            )
            .await
            .is_ok()
        );
        assert!(
            app.ci(
                "download_job_artifacts",
                json!({"account_id":"job","project":p,"job_id":1})
            )
            .await
            .is_ok()
        );
        let before = calls.lock().unwrap().len();
        assert!(matches!(
            app.read("list_projects", json!({"account_id":"job"})).await,
            Err(HandError::Invalid(_))
        ));
        assert!(matches!(
            app.read("list_projects", json!({"account_id":"public"}))
                .await,
            Err(HandError::Invalid(_))
        ));
        assert!(matches!(
            app.read(
                "get_commit",
                json!({"account_id":"job","repository":p,"ref":"main"})
            )
            .await,
            Err(HandError::Invalid(_))
        ));
        assert!(matches!(
            app.collaborate(
                "list_notes",
                json!({"account_id":"job","project":p,"target":"issue","iid":1})
            )
            .await,
            Err(HandError::Invalid(_))
        ));
        assert!(matches!(
            app.mutate(
                "create_branch",
                json!({"account_id":"job","repository":p,"branch":"new","from_branch":"main"})
            )
            .await,
            Err(HandError::Invalid(_))
        ));
        assert!(matches!(
            app.local_git(
                "authorize_local_git",
                json!({"account_id":"job","repository":p,"destination":"projects/repo"}),
                &CommitIdentity::default()
            )
            .await,
            Err(HandError::Invalid(_))
        ));
        assert!(matches!(app.local_git("push_local_git",json!({"account_id":"job","repository":p,"destination":"projects/repo","branch":"main"}),&CommitIdentity::default()).await, Err(HandError::Invalid(_))));
        assert_eq!(before, calls.lock().unwrap().len());
        server.abort();
    }

    #[tokio::test]
    async fn existing_panel_identity_and_native_reads_preserve_pagination_and_public_fallback() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let state = Arc::new(Fixture::default());
        let router = Router::new()
            .fallback(get(fixture))
            .with_state(state.clone());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let directory = FixtureDirectory::new(&origin, state.resolves.clone());
        let app = SourceControl::new(directory, GitLab::default()).unwrap();
        let p = "team/sub/repo";
        let projects = app
            .read(
                "list_projects",
                json!({"account_id":"fixture","search":" repo "}),
            )
            .await
            .unwrap();
        assert_eq!(
            projects,
            json!({"account_id":"fixture-id","projects":[{"id":7,"path_with_namespace":p}],
            "page":1,"per_page":100,"next_page":"2","total":101,"total_pages":2})
        );
        let status = app
            .read(
                "project_status",
                json!({"account_id":"fixture","project":p}),
            )
            .await
            .unwrap();
        assert_eq!(
            status,
            json!({"account_id":"fixture-id","project":{"id":7,"path_with_namespace":p,"visibility":"private"}})
        );
        let commit = app
            .read(
                "get_commit",
                json!({"account_id":"fixture","repository":p,"ref":"feature/branch"}),
            )
            .await
            .unwrap();
        assert_eq!(
            commit,
            json!({"profile_id":"fixture-id","project":p,"commit":{"id":"abc","message":"subject"},"diff":[{"new_path":"src/lib.rs","diff":"fixture"}]})
        );
        let commits = app
            .read(
                "list_commits",
                json!({"account_id":"fixture","project":p,"ref":"main","path":"src/lib.rs"}),
            )
            .await
            .unwrap();
        assert_eq!(
            commits,
            json!({"profile_id":"fixture-id","project":p,"commits":[{"id":"abc"}],"next_page":"2"})
        );
        let branches = app
            .read(
                "list_branches",
                json!({"account_id":"fixture","project":p,"search":"main"}),
            )
            .await
            .unwrap();
        assert_eq!(
            branches,
            json!({"profile_id":"fixture-id","project":p,"branches":[{"name":"main","protected":true}],"next_page":""})
        );
        let tags = app
            .read("list_tags", json!({"account_id":"fixture","repository":p}))
            .await
            .unwrap();
        assert_eq!(
            tags,
            json!({"repository":p,"tags":[{"name":"v1","sha":"abc"}],"page":1,"next_page":"2"})
        );
        assert_eq!(state.resolves.load(Ordering::Relaxed), 6);
        assert_eq!(state.anonymous_reads.load(Ordering::Relaxed), 0);
        let public = app
            .read(
                "project_status",
                json!({"account_id":"fixture","project":"public/repo"}),
            )
            .await
            .unwrap();
        assert_eq!(
            public,
            json!({"account_id":"fixture-id","project":{"id":8,"visibility":"public"},"access_mode":"public_read_fallback"})
        );
        assert_eq!(state.anonymous_reads.load(Ordering::Relaxed), 1);
        assert_eq!(state.resolves.load(Ordering::Relaxed), 7);
        let comparison=app.read("compare",json!({"account_id":"fixture","project":p,"from_ref":"main","to_ref":"feature/branch","straight":true})).await.unwrap();
        assert_eq!(
            comparison,
            json!({"profile_id":"fixture-id","project":p,"comparison":{"compare_same_ref":false,"commits":[{"id":"abc"}],"diffs":[]}})
        );
        let tree = app
            .read(
                "list_tree",
                json!({"account_id":"fixture","project":p,"path":"src","recursive":true}),
            )
            .await
            .unwrap();
        assert_eq!(
            tree,
            json!({"profile_id":"fixture-id","project":p,"items":[{"path":"src/fixture.bin","id":"blob","type":"blob"}],
            "page":1,"per_page":100,"next_page":"2"})
        );
        let search = app
            .read(
                "search_code",
                json!({"account_id":"fixture","project":p,"search":"needle","ref":"main"}),
            )
            .await
            .unwrap();
        assert_eq!(
            search,
            json!({"profile_id":"fixture-id","project":p,"results":[{"path":"src/fixture.bin","data":"needle"}],
            "page":1,"per_page":100,"next_page":"2"})
        );
        let file=app.read("get_file",json!({"account_id":"fixture","repository":p,"path":"src/fixture.bin","encoding":"base64"})).await.unwrap();
        assert_eq!(
            file,
            json!({"profile_id":"fixture-id","project":p,"path":"src/fixture.bin","ref":"HEAD","blob_id":"blob",
            "commit_id":"pinned","last_commit_id":"last","size":4,"content_base64":"Yf8AYg=="})
        );
        let text = app
            .read(
                "get_file",
                json!({"account_id":"fixture","repository":p,"path":"src/fixture.bin"}),
            )
            .await
            .unwrap();
        assert_eq!(text["content"], "a");
        assert!(text.get("content_base64").is_none());
        for path in ["mismatch", "missing-commit"] {
            assert!(matches!(
                app.read(
                    "get_file",
                    json!({"account_id":"fixture","repository":p,"path":path,"encoding":"base64"})
                )
                .await,
                Err(HandError::InvalidResponse)
            ));
        }
        assert!(matches!(
            app.read(
                "get_file",
                json!({"account_id":"fixture","repository":p,"path":"redirect","encoding":"base64"})
            )
            .await,
            Err(HandError::Forbidden)
        ));
        server.abort();
    }
}

#[cfg(test)]
#[test]
fn project_metadata_omits_runner_credentials_and_import_secrets() {
    let source = json!({
        "id": 7, "path_with_namespace": "team/fork", "import_status": "finished",
        "runners_token": "fixture-runner-secret",
        "import_url": "https://fixture-secret@example.test/project",
        "import_error": "fixture-sensitive-error",
        "forked_from_project": {"id": 8, "path_with_namespace": "upstream/source",
            "runners_token": "fixture-parent-secret", "builds_token": "fixture-build-secret"}
    });
    let result = safe_project(source);
    assert_eq!(
        result,
        json!({"id":7,"path_with_namespace":"team/fork","import_status":"finished",
        "forked_from_project":{"id":8,"path_with_namespace":"upstream/source"}})
    );
}

mod accounts;
mod ci;
mod collaboration;
mod local_git;
mod mutation;
mod provision;
mod read;
mod review;

use briareus_git::{
    accounts::AccountOperation,
    application::SourceControlProvider,
    ci::CiOperation,
    collaboration::Collaboration,
    domain::{AcceptedFork, ForkResult, ForkTarget, Provider},
    local_git::LocalOperation,
    mutation::MutationOperation,
    provision::CreateOperation,
    read::{GITLAB_READS, ReadOperation},
    review::ReviewOperation,
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ResolvedAccount,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

pub(super) fn require_job_operation(
    account: Option<&ResolvedAccount>,
    allowed: bool,
) -> Result<(), HandError> {
    if !allowed && account.is_some_and(|a| a.auth_type == "job_token") {
        return Err(HandError::Invalid(
            "CI job token cannot perform this operation; use a running job token only for supported CI reads/checkout, or select an authorized user/project/group token".into(),
        ));
    }
    Ok(())
}

#[derive(Default)]
pub struct GitLab {
    protected_branches: std::collections::BTreeSet<String>,
    server_push: Option<briareus_git::local_git::ServerPush>,
    workspace_root: Option<std::path::PathBuf>,
    http_cache: briareus_hand_core::ProviderHttpCache,
}

#[derive(Deserialize)]
struct Namespace {
    id: u64,
    full_path: String,
}

#[derive(Deserialize)]
struct ForkReply {
    id: u64,
    path_with_namespace: String,
    web_url: Option<String>,
    visibility: String,
    import_status: Option<String>,
}

impl GitLab {
    pub fn with_server_push(mut self, executor: briareus_git::local_git::ServerPush) -> Self {
        self.server_push = Some(executor);
        self
    }

    pub fn with_workspace_root(mut self, root: std::path::PathBuf) -> Self {
        self.workspace_root = Some(root);
        self
    }

    pub fn with_protected_branches(mut self, branches: std::collections::BTreeSet<String>) -> Self {
        self.protected_branches = branches;
        self
    }
    fn client(&self, account: &ResolvedAccount) -> Result<JsonHttp, HandError> {
        self.client_at(account, "api/v4")
    }
    fn client_at(&self, account: &ResolvedAccount, suffix: &str) -> Result<JsonHttp, HandError> {
        if account.provider != "gitlab" || !account.enabled || account.credential.trim().is_empty()
        {
            return Err(HandError::AccountUnavailable);
        }
        let (header, secret) = match account.auth_type.as_str() {
            "private_token" => ("PRIVATE-TOKEN", account.credential.trim().to_owned()),
            "bearer" => (
                "Authorization",
                format!("Bearer {}", account.credential.trim()),
            ),
            "job_token" => ("JOB-TOKEN", account.credential.trim().to_owned()),
            _ => {
                return Err(HandError::Invalid(
                    "unsupported GitLab authentication".into(),
                ));
            }
        };
        let base = format!("{}/{}", account.base_url.trim_end_matches('/'), suffix);
        let client = self.http_cache.get_or_create_with(account, suffix, || {
            JsonHttp::new(
                &base,
                header,
                &secret,
                account.verify_tls,
                account.ca_cert_pem.as_deref(),
            )
            .map(|http| http.with_provider_scope("gitlab"))
        })?;
        Ok((*client).clone())
    }
    async fn namespace_id(http: &JsonHttp, namespace: &str) -> Result<u64, HandError> {
        let response = http
            .json_response(
                Method::GET,
                &[Literal("namespaces"), Opaque(namespace)],
                &[],
                None,
            )
            .await?;
        let value: Namespace =
            serde_json::from_value(response.body).map_err(|_| HandError::InvalidResponse)?;
        if value.id == 0 || !value.full_path.eq_ignore_ascii_case(namespace) {
            return Err(HandError::InvalidResponse);
        }
        Ok(value.id)
    }
}

impl SourceControlProvider for GitLab {
    fn workflow_skill(&self) -> &'static str {
        include_str!("skills/gitlab-repository-workflow/SKILL.md")
    }
    fn source_fingerprint(&self) -> &'static str {
        env!("BRIAREUS_SOURCE_VERSION")
    }

    fn provider(&self) -> Provider {
        Provider::GitLab
    }

    fn read_tools(&self) -> &'static [&'static str] {
        GITLAB_READS
    }

    async fn read<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReadOperation,
    ) -> Result<Value, HandError> {
        self.read_repository(directory, operation).await
    }

    async fn collaborate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: Collaboration,
    ) -> Result<Value, HandError> {
        self.collaborate_repository(directory, operation).await
    }

    async fn ci<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: CiOperation,
    ) -> Result<Value, HandError> {
        self.ci_repository(directory, operation).await
    }

    async fn review<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: ReviewOperation,
    ) -> Result<Value, HandError> {
        self.review_repository(directory, operation).await
    }

    async fn account<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: AccountOperation,
    ) -> Result<Value, HandError> {
        self.account_operation(directory, operation).await
    }

    async fn mutate<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: MutationOperation,
    ) -> Result<Value, HandError> {
        self.mutate_repository(directory, operation).await
    }

    async fn local_git<D: AccountDirectory>(
        &self,
        directory: &D,
        operation: LocalOperation,
        identity: &briareus_git::policy::CommitIdentity,
    ) -> Result<Value, HandError> {
        self.local_repository(directory, operation, identity).await
    }

    async fn create(
        &self,
        account: ResolvedAccount,
        operation: CreateOperation,
    ) -> Result<Value, HandError> {
        let CreateOperation::GitLab(input) = operation else {
            return Err(HandError::Configuration);
        };
        self.create_project(account, input).await
    }

    async fn fork(
        &self,
        account: ResolvedAccount,
        target: ForkTarget,
    ) -> Result<ForkResult, HandError> {
        if account.auth_type == "job_token" {
            return Err(HandError::Invalid(
                "fork requires an authorized GitLab user token".into(),
            ));
        }
        let http = self.client(&account)?;
        const NAMESPACE_HINT: &str = "verify exact destination namespace and membership; service accounts require an eligible group namespace";
        let namespace_id = Self::namespace_id(
            &http.with_provisioning_context("gitlab.fork.namespace", NAMESPACE_HINT),
            target.namespace(),
        )
        .await
        .map_err(|e| e.at_provisioning_phase("gitlab.fork.namespace", NAMESPACE_HINT))?;
        let response=http.with_provisioning_context("gitlab.fork.submit",
            "verify API scope, source access, destination role, fork/import and visibility policies; service accounts require an eligible group namespace; inspect the exact destination before retrying")
            .json_response(Method::POST,
            &[Literal("projects"),Opaque(target.source()),Literal("fork")],&[],
            Some(&json!({"namespace_id":namespace_id,"name":target.name(),"path":target.name(),"visibility":"private"}))).await?;
        let result: ForkReply =
            serde_json::from_value(response.body).map_err(|_| HandError::InvalidResponse)?;
        if !matches!(response.status, 201 | 202) || result.visibility != "private" {
            return Err(HandError::InvalidResponse);
        }
        let ready = result.import_status.as_deref() == Some("finished");
        let fork = AcceptedFork::new(
            &target,
            &account.id,
            result.path_with_namespace,
            result.id,
            result.web_url,
            ready,
            if result.import_status.as_deref() == Some("failed") {
                "Fork accepted but import reported failed; inspect the destination import status and provider diagnostics before retrying."
            } else {
                "Check the destination import status before checkout."
            },
        )?;
        Ok(ForkResult::GitLab {
            fork,
            visibility: result.visibility,
            import_status: result.import_status,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::{
        Json, Router,
        extract::OriginalUri,
        http::{HeaderMap, StatusCode},
        routing::{get, post},
    };
    use briareus_git::domain::ForkInput;
    use serde_json::Value;
    use std::sync::{Arc, Mutex};

    #[tokio::test]
    async fn nested_namespace_fork_preserves_exact_encoding_and_private_visibility() {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let requests = seen.clone();
        let creates = Arc::new(Mutex::new(Vec::new()));
        let create_requests = creates.clone();
        let router = Router::new()
            .route("/api/v4/user",get(||async { Json(json!({"username":"me","id":9})) }))
            .route(
                "/api/v4/namespaces/{namespace}",
                get(|uri: OriginalUri, headers: HeaderMap| async move {
                    assert_eq!(uri.0.path(), "/api/v4/namespaces/team%2Fsub");
                    assert_eq!(headers["private-token"], "fixture-token");
                    Json(json!({"id":8,"full_path":"team/sub"}))
                }),
            )
            .route("/api/v4/projects",post(move|headers:HeaderMap,Json(body):Json<Value>|{
                let create_requests=create_requests.clone();
                async move{
                    assert_eq!(headers["private-token"],"fixture-token");
                    let path=body["path"].as_str().unwrap().to_owned();
                    let visibility=body["visibility"].as_str().unwrap().to_owned();
                    let ns=if body.get("namespace_id").is_some(){"team/sub"}else{"me"};
                    create_requests.lock().unwrap().push(body);
                    (StatusCode::CREATED,Json(json!({"id":11,"path":path,"path_with_namespace":format!("{ns}/{path}"),
                        "visibility":if path=="wrong-visibility"{"public"}else{visibility.as_str()},"default_branch":"main"})))
                }
            }))
            .route(
                "/api/v4/projects/{project}/fork",
                post(move |uri: OriginalUri, Json(body): Json<Value>| {
                    let requests = requests.clone();
                    async move {
                        assert_eq!(uri.0.path(), "/api/v4/projects/upstream%2Frepo/fork");
                        requests.lock().unwrap().push(body);
                        (
                            StatusCode::CREATED,
                            Json(json!({"id":10,"path_with_namespace":"team/sub/copy",
                        "visibility":"private","import_status":"scheduled"})),
                        )
                    }
                }),
            );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let origin = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
        let account: ResolvedAccount =
            serde_json::from_value(json!({"id":"fixture","alias":"fixture",
            "provider":"gitlab","auth_type":"private_token","base_url":origin,
            "credential":"fixture-token","enabled":true,"verify_tls":true}))
            .unwrap();
        let target = ForkTarget::parse(
            Provider::GitLab,
            &ForkInput {
                account_id: "fixture".into(),
                repository: "upstream/repo".into(),
                namespace: "team/sub".into(),
                name: "copy".into(),
            },
        )
        .unwrap();
        let result = GitLab::default()
            .fork(account.clone(), target)
            .await
            .unwrap();
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(value["repository"], "team/sub/copy");
        assert_eq!(value["accepted"], true);
        assert_eq!(value["ready"], false);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![json!({"namespace_id":8,"name":"copy","path":"copy","visibility":"private"})]
        );
        let operation=CreateOperation::parse(Provider::GitLab,json!({"account_id":"fixture","name":"copy","namespace":"team/sub","initialize_with_readme":true})).unwrap();
        let result = GitLab::default()
            .create(account.clone(), operation)
            .await
            .unwrap();
        assert_eq!(
            result,
            json!({"created":true,"account_id":"fixture","id":11,"path_with_namespace":"team/sub/copy",
            "url":null,"visibility":"private","default_branch":"main"})
        );
        let personal = CreateOperation::parse(
            Provider::GitLab,
            json!({"account_id":"fixture","name":"personal","visibility":"internal"}),
        )
        .unwrap();
        let result = GitLab::default()
            .create(account.clone(), personal)
            .await
            .unwrap();
        assert_eq!(result["path_with_namespace"], "me/personal");
        let wrong = CreateOperation::parse(
            Provider::GitLab,
            json!({"account_id":"fixture","name":"wrong-visibility"}),
        )
        .unwrap();
        assert!(matches!(
            GitLab::default().create(account.clone(), wrong).await,
            Err(HandError::InvalidResponse)
        ));
        let mut job = account;
        job.auth_type = "job_token".into();
        let operation = CreateOperation::parse(
            Provider::GitLab,
            json!({"account_id":"fixture","name":"copy"}),
        )
        .unwrap();
        assert!(matches!(
            GitLab::default().create(job, operation).await,
            Err(HandError::Invalid(_))
        ));
        assert_eq!(
            *creates.lock().unwrap(),
            vec![
                json!({"name":"copy","path":"copy","visibility":"private","description":"","initialize_with_readme":true,"namespace_id":8}),
                json!({"name":"personal","path":"personal","visibility":"internal","description":"","initialize_with_readme":false}),
                json!({"name":"wrong-visibility","path":"wrong-visibility","visibility":"private","description":"","initialize_with_readme":false})
            ]
        );
        server.abort();
    }
}

#[cfg(test)]
#[path = "../../../../../shared/git/tests/support/replay.rs"]
mod parity_support;

#[cfg(test)]
#[tokio::test]
async fn provider_wire_contracts() {
    parity_support::replay(
        Provider::GitLab,
        |_| GitLab::default(),
        include_str!("../../../../../shared/git/tests/reference/gitlab.json"),
    )
    .await;
}

#[cfg(test)]
#[tokio::test]
async fn native_mcp_workflow_policy_and_audit_contract() {
    parity_support::surface(
        Provider::GitLab,
        |_| GitLab::default(),
        include_str!("../tests/mcp_catalog.json"),
        include_str!("../tests/workflow_contract.json"),
    )
    .await;
}

#[cfg(test)]
#[tokio::test]
async fn provisioning_denials_and_failed_import_are_distinct_and_not_replayed() {
    use axum::{
        Json, Router,
        extract::Path,
        http::StatusCode,
        routing::{get, post},
    };
    use briareus_git::domain::ForkInput;
    use std::sync::{Arc, Mutex};
    let submissions = Arc::new(Mutex::new(Vec::new()));
    let recorded = submissions.clone();
    let creates = submissions.clone();
    let router = Router::new()
        .route("/api/v4/namespaces/{namespace}",get(|Path(namespace):Path<String>|async move {
            if namespace == "missing" {
                (StatusCode::NOT_FOUND,Json(json!({"message":"Not found"})))
            } else {
                (StatusCode::OK,Json(json!({"id":8,"full_path":namespace})))
            }
        }))
        .route("/api/v4/projects/{project}/fork",post(move |Json(body):Json<Value>| {
            let recorded = recorded.clone();
            async move {
                let name = body["name"].as_str().unwrap().to_owned();
                recorded.lock().unwrap().push(name.clone());
                if name=="failed-import" {
                    (StatusCode::CREATED,[("x-request-id","GL-FORK")],
                     Json(json!({"id":10,"path_with_namespace":"team/failed-import","visibility":"private","import_status":"failed"})))
                } else {
                    (StatusCode::FORBIDDEN,[("x-request-id","GL-FORK")],
                     Json(json!({"message":["Namespace is not valid","User is not allowed to import projects"],"secret":"fixture-secret"})))
                }
            }
        }))
        .route("/api/v4/projects",post(move |Json(body):Json<Value>| {
            let creates = creates.clone();
            async move {
                creates.lock().unwrap().push(body["name"].as_str().unwrap().to_owned());
                (StatusCode::UNPROCESSABLE_ENTITY,[("x-request-id","GL-CREATE")],Json(json!({"message":"invalid"})))
            }
        }));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let account: ResolvedAccount = serde_json::from_value(json!({"id":"fixture","alias":"fixture",
        "provider":"gitlab","auth_type":"private_token","base_url":origin,"credential":"fixture-token","enabled":true,"verify_tls":true})).unwrap();
    let provider = GitLab::default();
    let target = |namespace: &str, name: &str| {
        ForkTarget::parse(
            Provider::GitLab,
            &ForkInput {
                account_id: "fixture".into(),
                repository: "upstream/repo".into(),
                namespace: namespace.into(),
                name: name.into(),
            },
        )
        .unwrap()
    };
    let error = provider
        .fork(account.clone(), target("missing", "denied"))
        .await
        .map(|_| ())
        .expect_err("namespace denial")
        .to_string();
    assert!(
        error.contains("gitlab.fork.namespace") && error.contains("HTTP 404"),
        "{error}"
    );
    let error = provider
        .fork(account.clone(), target("team", "denied"))
        .await
        .map(|_| ())
        .expect_err("fork denial")
        .to_string();
    assert!(
        error.contains("gitlab.fork.submit")
            && error.contains("HTTP 403")
            && error.contains("GL-FORK"),
        "{error}"
    );
    assert!(error.contains("service accounts require an eligible group namespace"));
    assert!(!error.contains("fixture-secret"));
    let result = provider
        .fork(account.clone(), target("team", "failed-import"))
        .await
        .unwrap();
    let result = serde_json::to_value(result).unwrap();
    assert_eq!(result["accepted"], true);
    assert_eq!(result["ready"], false);
    assert_eq!(result["import_status"], "failed");
    let input = CreateOperation::parse(
        Provider::GitLab,
        json!({"account_id":"fixture","name":"conflict","namespace":"team"}),
    )
    .unwrap();
    let error = provider
        .create(account, input)
        .await
        .expect_err("creation denial")
        .to_string();
    assert!(
        error.contains("gitlab.create.submit")
            && error.contains("HTTP 422")
            && error.contains("GL-CREATE"),
        "{error}"
    );
    assert_eq!(
        *submissions.lock().unwrap(),
        ["denied", "failed-import", "conflict"]
    );
    server.abort();
}

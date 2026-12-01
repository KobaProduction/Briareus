mod provision;
mod read;

use briareus_git::{
    application::SourceControlProvider,
    domain::{AcceptedFork, ForkResult, ForkTarget, Provider},
    provision::CreateOperation,
    read::{GITLAB_READS, ReadOperation},
};
use briareus_hand_core::{
    AccountDirectory, HandError, JsonHttp, ResolvedAccount,
    http::ApiSegment::{Literal, Opaque},
};
use reqwest::Method;
use serde::Deserialize;
use serde_json::{Value, json};

#[derive(Default)]
pub struct GitLab;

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
    fn client(account: &ResolvedAccount) -> Result<JsonHttp, HandError> {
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
        let base = format!("{}/api/v4", account.base_url.trim_end_matches('/'));
        JsonHttp::new(
            &base,
            header,
            &secret,
            account.verify_tls,
            account.ca_cert_pem.as_deref(),
        )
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
        let http = Self::client(&account)?;
        let namespace_id = Self::namespace_id(&http, target.namespace()).await?;
        let response=http.json_response(Method::POST,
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
            "Check the destination import status before checkout.",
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
        let result = GitLab.fork(account.clone(), target).await.unwrap();
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(value["repository"], "team/sub/copy");
        assert_eq!(value["accepted"], true);
        assert_eq!(value["ready"], false);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![json!({"namespace_id":8,"name":"copy","path":"copy","visibility":"private"})]
        );
        let operation=CreateOperation::parse(Provider::GitLab,json!({"account_id":"fixture","name":"copy","namespace":"team/sub","initialize_with_readme":true})).unwrap();
        let result = GitLab.create(account.clone(), operation).await.unwrap();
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
        let result = GitLab.create(account.clone(), personal).await.unwrap();
        assert_eq!(result["path_with_namespace"], "me/personal");
        let wrong = CreateOperation::parse(
            Provider::GitLab,
            json!({"account_id":"fixture","name":"wrong-visibility"}),
        )
        .unwrap();
        assert!(matches!(
            GitLab.create(account.clone(), wrong).await,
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
            GitLab.create(job, operation).await,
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

mod read;

use briareus_git::{
    application::SourceControlProvider,
    domain::{AcceptedFork, ForkResult, ForkTarget, Provider},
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
        let namespace: Namespace = serde_json::from_value(
            http.json_response(
                Method::GET,
                &[Literal("namespaces"), Opaque(target.namespace())],
                &[],
                None,
            )
            .await?
            .body,
        )
        .map_err(|_| HandError::InvalidResponse)?;
        if namespace.id == 0 || !namespace.full_path.eq_ignore_ascii_case(target.namespace()) {
            return Err(HandError::InvalidResponse);
        }
        let response=http.json_response(Method::POST,
            &[Literal("projects"),Opaque(target.source()),Literal("fork")],&[],
            Some(&json!({"namespace_id":namespace.id,"name":target.name(),"path":target.name(),"visibility":"private"}))).await?;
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
        let router = Router::new()
            .route(
                "/api/v4/namespaces/{namespace}",
                get(|uri: OriginalUri, headers: HeaderMap| async move {
                    assert_eq!(uri.0.path(), "/api/v4/namespaces/team%2Fsub");
                    assert_eq!(headers["private-token"], "fixture-token");
                    Json(json!({"id":8,"full_path":"team/sub"}))
                }),
            )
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
        let result = GitLab.fork(account, target).await.unwrap();
        let value = serde_json::to_value(result).unwrap();
        assert_eq!(value["repository"], "team/sub/copy");
        assert_eq!(value["accepted"], true);
        assert_eq!(value["ready"], false);
        assert_eq!(
            *seen.lock().unwrap(),
            vec![json!({"namespace_id":8,"name":"copy","path":"copy","visibility":"private"})]
        );
        server.abort();
    }
}

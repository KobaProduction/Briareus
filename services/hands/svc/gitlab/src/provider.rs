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

fn credentials(account: &ResolvedAccount) -> Result<(&'static str, String), HandError> {
    let secret = account.credential.trim();
    match account.auth_type.as_str() {
        "private_token" => Ok(("PRIVATE-TOKEN", secret.into())),
        "bearer" => Ok(("Authorization", format!("Bearer {secret}"))),
        "job_token" => Ok(("JOB-TOKEN", secret.into())),
        _ => Err(HandError::Invalid(
            "unsupported GitLab authentication".into(),
        )),
    }
}

const FORK_NAMESPACE_HINT: &str = "verify exact destination namespace and membership; service accounts require an eligible group namespace";

fn confirmed_fork_reply(
    response: briareus_hand_core::http::JsonResponse,
) -> Result<ForkReply, HandError> {
    let result: ForkReply =
        serde_json::from_value(response.body).map_err(|_| HandError::InvalidResponse)?;
    if !matches!(response.status, 201 | 202) || result.visibility != "private" {
        return Err(HandError::InvalidResponse);
    }
    Ok(result)
}

fn fork_status(import_status: Option<&str>) -> (bool, &'static str) {
    let ready = import_status == Some("finished");
    let hint = if import_status == Some("failed") {
        "Fork accepted but import reported failed; inspect the destination import status and provider diagnostics before retrying."
    } else {
        "Check the destination import status before checkout."
    };
    (ready, hint)
}

fn accepted_fork(
    account: &ResolvedAccount,
    target: &ForkTarget,
    response: briareus_hand_core::http::JsonResponse,
) -> Result<ForkResult, HandError> {
    let result = confirmed_fork_reply(response)?;
    let (ready, hint) = fork_status(result.import_status.as_deref());
    let fork = AcceptedFork::new(
        target,
        &account.id,
        briareus_git::domain::ForkAcceptance {
            repository: result.path_with_namespace,
            id: result.id,
            url: result.web_url,
            ready,
            message: hint,
        },
    )?;
    Ok(ForkResult::GitLab {
        fork,
        visibility: result.visibility,
        import_status: result.import_status,
    })
}

impl GitLab {
    async fn fork_namespace(&self, http: &JsonHttp, target: &ForkTarget) -> Result<u64, HandError> {
        Self::namespace_id(
            &http.with_provisioning_context("gitlab.fork.namespace", FORK_NAMESPACE_HINT),
            target.namespace(),
        )
        .await
        .map_err(|error| error.at_provisioning_phase("gitlab.fork.namespace", FORK_NAMESPACE_HINT))
    }

    async fn submit_fork(
        &self,
        http: &JsonHttp,
        target: &ForkTarget,
        id: u64,
    ) -> Result<briareus_hand_core::http::JsonResponse, HandError> {
        let payload = json!({"namespace_id":id,"name":target.name(),
            "path":target.name(),"visibility":"private"});
        http.with_provisioning_context(
            "gitlab.fork.submit",
            "verify API scope, source access, destination role, fork/import and visibility policies; service accounts require an eligible group namespace; inspect the exact destination before retrying",
        ).json_response(
            Method::POST,&[Literal("projects"),Opaque(target.source()),Literal("fork")],
            &[],Some(&payload),
        ).await
    }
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
        let (header, secret) = credentials(account)?;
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
        let namespace_id = self.fork_namespace(&http, &target).await?;
        let response = self.submit_fork(&http, &target, namespace_id).await?;
        accepted_fork(&account, &target, response)
    }
}

#[cfg(test)]
mod tests;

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

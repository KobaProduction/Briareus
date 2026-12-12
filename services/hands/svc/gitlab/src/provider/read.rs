use briareus_git::{
    files::{content_fields, decode_content},
    read::{self, FileEncoding, FileInput, ReadOperation, selected_account},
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
mod operations;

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

fn confirmed_file(data: &Value) -> Result<(), HandError> {
    if !data.is_object() || data["encoding"] != "base64" {
        return Err(HandError::InvalidResponse);
    }
    Ok(())
}

#[cfg(test)]
mod file_contracts {
    use super::*;

    #[test]
    fn raw_binary_reads_require_valid_metadata_and_pinned_commit() {
        assert!(confirmed_file(&json!({"encoding":"base64"})).is_ok());
        assert!(confirmed_file(&json!({"encoding":"plain"})).is_err());
        assert!(confirmed_file(&json!(null)).is_err());
        assert!(confirmed_commit(&json!({"commit_id":""})).is_err());
        assert_eq!(
            confirmed_commit(&json!({"commit_id":"abc"})).unwrap(),
            "abc"
        );
    }

    #[test]
    fn raw_binary_size_mismatch_is_rejected() {
        assert!(verified_file_size(&json!({"size":4}), &[1, 2, 3, 4]).is_ok());
        assert!(verified_file_size(&json!({"size":4}), &[1, 2]).is_err());
    }
}

fn file_projection(
    account_id: &str,
    v: &FileInput,
    reference: &str,
    data: &Value,
    raw: &[u8],
) -> Result<Value, HandError> {
    let mut result = json!({"profile_id":account_id,"project":v.repository,
        "path":data.get("file_path").cloned().unwrap_or(json!(v.path)),
        "ref":reference,"blob_id":data["blob_id"],"commit_id":data["commit_id"],
        "last_commit_id":data["last_commit_id"],"size":data["size"]});
    let fields = content_fields(raw, v.encoding);
    result
        .as_object_mut()
        .ok_or(HandError::InvalidResponse)?
        .extend(
            fields
                .as_object()
                .ok_or(HandError::InvalidResponse)?
                .clone(),
        );
    Ok(result)
}

fn confirmed_commit(data: &Value) -> Result<&str, HandError> {
    data["commit_id"]
        .as_str()
        .filter(|commit| !commit.is_empty())
        .ok_or(HandError::InvalidResponse)
}

fn verified_file_size(data: &Value, bytes: &[u8]) -> Result<(), HandError> {
    if data["size"]
        .as_u64()
        .is_some_and(|size| size != bytes.len() as u64)
    {
        return Err(HandError::InvalidResponse);
    }
    Ok(())
}

fn anonymous_reader(account: Option<&ResolvedAccount>) -> Result<JsonHttp, HandError> {
    let (origin, tls, ca) = match account {
        Some(account) => (
            account.base_url.as_str(),
            account.verify_tls,
            account.ca_cert_pem.as_deref(),
        ),
        None => ("https://gitlab.com", true, None),
    };
    let base = format!("{}/api/v4", origin.trim_end_matches('/'));
    Ok(JsonHttp::anonymous(&base, tls, ca, HeaderMap::new())?.with_provider_scope("gitlab"))
}

fn fallback_error(original: HandError, failure: HandError) -> HandError {
    match failure {
        HandError::Unauthorized | HandError::Forbidden | HandError::UpstreamStatus(404) => original,
        failure => failure,
    }
}

impl ReadClient {
    async fn pinned_file_bytes(
        &self,
        v: &FileInput,
        path: &str,
        commit: &str,
    ) -> Result<Vec<u8>, HandError> {
        self.raw_file_client()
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
            .await
    }

    async fn fallback_read(
        &self,
        original: HandError,
        segments: &[ApiSegment<'_>],
        query: &[(&str, &str)],
    ) -> Result<JsonResponse, HandError> {
        let response = self
            .anonymous
            .json_response(Method::GET, segments, query, None)
            .await
            .map_err(|failure| fallback_error(original, failure))?;
        self.used_public_fallback
            .store(true, std::sync::atomic::Ordering::Relaxed);
        Ok(response)
    }
}
impl ReadClient {
    fn raw_file_client(&self) -> &JsonHttp {
        if self
            .used_public_fallback
            .load(std::sync::atomic::Ordering::Relaxed)
        {
            &self.anonymous
        } else {
            self.raw_client()
        }
    }

    async fn raw_file(
        &self,
        v: &FileInput,
        path: &str,
        data: &Value,
    ) -> Result<Vec<u8>, HandError> {
        let commit = confirmed_commit(data)?;
        let bytes = self.pinned_file_bytes(v, path, commit).await?;
        verified_file_size(data, &bytes)?;
        Ok(bytes)
    }

    async fn file_bytes(
        &self,
        v: &FileInput,
        path: &str,
        data: &Value,
    ) -> Result<Vec<u8>, HandError> {
        match v.encoding {
            FileEncoding::Utf8 => {
                decode_content(data["content"].as_str().ok_or(HandError::InvalidResponse)?)
            }
            FileEncoding::Base64 => self.raw_file(v, path, data).await,
        }
    }
}
impl ReadClient {
    pub(super) fn new(
        provider: &GitLab,
        account: Option<ResolvedAccount>,
    ) -> Result<Self, HandError> {
        let account_id = account
            .as_ref()
            .map(|account| account.id.clone())
            .unwrap_or_else(|| "public".into());
        let anonymous = anonymous_reader(account.as_ref())?;
        let authenticated = account
            .as_ref()
            .map(|account| provider.client(account))
            .transpose()?;
        Ok(Self {
            account_id,
            authenticated,
            anonymous,
            job_token: account
                .as_ref()
                .is_some_and(|account| account.auth_type == "job_token"),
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
                self.fallback_read(error, segments, query).await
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
            .filter(|value| !value.is_empty())
            .unwrap_or("HEAD");
        let path = v.path.trim_matches('/');
        let response = self
            .repository(
                &v.repository,
                &[Literal("files"), Opaque(path)],
                [("ref", reference)].as_ref(),
            )
            .await?;
        confirmed_file(&response.body)?;
        let raw = self.file_bytes(&v, path, &response.body).await?;
        file_projection(&self.account_id, &v, reference, &response.body, &raw)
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
        let result = client.execute_read(operation).await?;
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
mod tests;

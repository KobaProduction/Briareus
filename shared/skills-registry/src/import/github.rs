//! Public, pinned GitHub content transport. Only the trusted fixed GitHub
//! endpoints are contacted; credentials, arbitrary hosts and redirects are not.
use super::*;
use std::time::Duration;

const USER_AGENT: &str = "Briareus-Skills-Manager";
const HEAD_ACCEPT: &str = "application/vnd.github.sha";
const HEAD_BYTES: usize = 128;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(5);
const HEAD_TIMEOUT: Duration = Duration::from_secs(10);
const ARCHIVE_TIMEOUT: Duration = Duration::from_secs(30);

fn github_client(deadline: Duration) -> Result<reqwest::Client> {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(CONNECT_TIMEOUT)
        .timeout(deadline)
        .build()
        .map_err(|_| SkillError::Unavailable)
}

async fn append_response_chunks(
    response: &mut reqwest::Response,
    body: &mut Vec<u8>,
    limit: usize,
) -> Result<()> {
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|_| SkillError::Unavailable)?
    {
        if chunk.len() > limit.saturating_sub(body.len()) {
            return Err(SkillError::Limit);
        }
        body.extend_from_slice(&chunk);
    }
    Ok(())
}

async fn bounded_body(mut response: reqwest::Response, limit: usize) -> Result<Vec<u8>> {
    if !response.status().is_success() {
        return Err(SkillError::Unavailable);
    }
    if response
        .content_length()
        .is_some_and(|length| length > limit as u64)
    {
        return Err(SkillError::Limit);
    }
    let mut body = Vec::new();
    append_response_chunks(&mut response, &mut body, limit).await?;
    Ok(body)
}

fn github_head_url(source: &SourceSpec, reference: &str) -> Result<reqwest::Url> {
    if reference != "HEAD" && !super::super::webhook_config::valid_branch(reference) {
        return Err(SkillError::InvalidSource);
    }
    source.validate()?;
    if source.kind != SourceKind::Github {
        return Err(SkillError::InvalidSource);
    }
    let mut url = reqwest::Url::parse(&format!(
        "https://api.github.com/repos/{}/commits/HEAD",
        source.repository
    ))
    .map_err(|_| SkillError::InvalidSource)?;
    url.path_segments_mut()
        .map_err(|_| SkillError::InvalidSource)?
        .pop()
        .push(reference);
    Ok(url)
}

/// Fetch one validated immutable archive. No network request can activate a source.
pub async fn fetch_github_archive(source: SourceSpec, commit: String) -> Result<Snapshot> {
    validate_pinned_source(&source, &commit)?;
    let url = format!(
        "https://codeload.github.com/{}/tar.gz/{}",
        source.repository, commit
    );
    let response = github_client(ARCHIVE_TIMEOUT)?
        .get(url)
        .header("User-Agent", USER_AGENT)
        .send()
        .await
        .map_err(|_| SkillError::Unavailable)?;
    let compressed = bounded_body(response, MAX_COMPRESSED).await?;
    tokio::task::spawn_blocking(move || import_archive(source, commit, &compressed))
        .await
        .map_err(|_| SkillError::Unavailable)?
}

/// Read the default branch HEAD using GitHub's raw SHA representation.
pub(crate) async fn fetch_github_head(source: &SourceSpec) -> Result<String> {
    fetch_github_head_ref(source, "HEAD").await
}

/// Read a configured safe branch. Neither a caller-supplied host nor ref URL.
pub(crate) async fn fetch_github_head_ref(source: &SourceSpec, reference: &str) -> Result<String> {
    let url = github_head_url(source, reference)?;
    let response = github_client(HEAD_TIMEOUT)?
        .get(url)
        .header("User-Agent", USER_AGENT)
        .header("Accept", HEAD_ACCEPT)
        .send()
        .await
        .map_err(|_| SkillError::Unavailable)?;
    let body = bounded_body(response, HEAD_BYTES).await?;
    let sha = std::str::from_utf8(&body)
        .map_err(|_| SkillError::Unavailable)?
        .trim();
    if !git_commit(sha) {
        return Err(SkillError::Unavailable);
    }
    Ok(sha.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> SourceSpec {
        SourceSpec {
            id: "fixture".into(),
            kind: SourceKind::Github,
            repository: "owner/name".into(),
            marketplace_root: String::new(),
        }
    }

    #[test]
    fn head_is_built_only_from_allowed_source_and_reference() {
        let source = source();
        assert_eq!(
            github_head_url(&source, "HEAD").unwrap().as_str(),
            "https://api.github.com/repos/owner/name/commits/HEAD"
        );
        assert_eq!(
            github_head_url(&source, "release/2026").unwrap().path(),
            "/repos/owner/name/commits/release%2F2026"
        );
        for bad in ["../admin", "https://evil.example/", "refs/heads/../../"] {
            assert_eq!(
                github_head_url(&source, bad),
                Err(SkillError::InvalidSource)
            );
        }
    }

    #[test]
    fn source_identity_is_checked_before_network_request() {
        let mut malformed = source();
        malformed.repository = "owner/../../bad".into();
        assert_eq!(
            github_head_url(&malformed, "HEAD"),
            Err(SkillError::InvalidSource)
        );
        assert_eq!(
            validate_pinned_source(&malformed, &"a".repeat(40)),
            Err(SkillError::InvalidSource)
        );
    }
}

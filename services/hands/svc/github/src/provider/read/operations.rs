use super::*;

fn scoped_search_items(
    data: &Value,
    repository: &str,
    public: bool,
) -> Result<Vec<Value>, HandError> {
    let items = data["items"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    if public && !search_results_are_public(items, repository) {
        return Err(HandError::Forbidden);
    }
    Ok(items
        .iter()
        .filter(|item| item.is_object())
        .map(|item| {
            json!({"name":string(&item["name"]),"path":string(&item["path"]),
            "sha":string(&item["sha"])})
        })
        .collect())
}

fn search_projection(
    repository: &str,
    data: &Value,
    public: bool,
    page: i64,
) -> Result<Value, HandError> {
    if !data.is_object() {
        return Err(HandError::InvalidResponse);
    }
    let items = scoped_search_items(data, repository, public)?;
    Ok(json!({"repository":repository,
        "total_count":data["total_count"].as_i64().unwrap_or_default(),
        "items":items,"page":page}))
}

fn search_results_are_public(items: &[Value], repository: &str) -> bool {
    items.iter().all(|item| {
        item["repository"]["full_name"]
            .as_str()
            .is_some_and(|name| name.eq_ignore_ascii_case(repository))
            && item["repository"]["private"].as_bool() == Some(false)
    })
}

fn compare_files(data: &Value) -> Result<Vec<Value>, HandError> {
    let files = data["files"]
        .as_array()
        .map(Vec::as_slice)
        .unwrap_or_default();
    files
        .iter()
        .map(|item| {
            if !item.is_object() {
                return Err(HandError::InvalidResponse);
            }
            Ok(
                json!({"filename":string(&item["filename"]),"status":string(&item["status"]),
            "additions":item["additions"].as_i64().unwrap_or_default(),
            "deletions":item["deletions"].as_i64().unwrap_or_default()}),
            )
        })
        .collect()
}

fn directory_entry(item: &Value) -> Value {
    json!({"name":string(&item["name"]),"path":string(&item["path"]),
        "type":string(&item["type"]),"size":item["size"].as_i64().unwrap_or_default(),
        "sha":string(&item["sha"])})
}

impl<'a> ReadContext<'a> {
    pub(super) fn new(
        provider: &'a GitHub,
        http: JsonHttp,
        repository: &'a str,
        names: (&'a str, &'a str),
        public: bool,
    ) -> Self {
        Self {
            provider,
            http,
            repository,
            owner: names.0,
            repo: names.1,
            public,
        }
    }
}
impl ReadContext<'_> {
    async fn get(
        &self,
        path: &[ApiSegment<'_>],
        query: &[(&str, &str)],
    ) -> Result<Value, HandError> {
        super::get(&self.http, self.owner, self.repo, path, query).await
    }

    fn branch_projection(&self, item: &Value) -> Value {
        let name = string(&item["name"]);
        let protected = item["protected"].as_bool().unwrap_or(false);
        let reserved = self
            .provider
            .protected_branches
            .contains(&name.to_lowercase());
        json!({"name":name,"sha":string(&item["commit"]["sha"]),"protected":protected,
        "github_protected":protected,"bridge_reserved":reserved,
        "mutation_allowed":!reserved && !self.public,
        "provider_authorization":if self.public{"public_read_only"}else{"enforced_by_github"},
        "mutation_denial_reason":if self.public {
            Some("public access cannot mutate branches")
        } else {
            reserved.then_some("branch is reserved by bridge mutation policy")
        }})
    }
}

fn revision_query(reference: Option<&str>) -> Vec<(&str, &str)> {
    reference
        .filter(|value| !value.is_empty())
        .map(|value| vec![("ref", value)])
        .unwrap_or_default()
}

fn directory_path(path: &str) -> Vec<ApiSegment<'_>> {
    let mut segments = vec![Literal("contents")];
    let path = path.trim_matches('/');
    if !path.is_empty() {
        segments.extend(path.split('/').map(Literal));
    }
    segments
}

fn file_result(
    repository: &str,
    input: &read::FileInput,
    data: &Value,
) -> Result<Value, HandError> {
    if data["type"] != "file" || data["encoding"] != "base64" {
        return Err(HandError::InvalidResponse);
    }
    let bytes = decode_content(data["content"].as_str().ok_or(HandError::InvalidResponse)?)?;
    let mut result = json!({"repository":repository,
        "path":data["path"].as_str().unwrap_or(&input.path),
        "sha":string(&data["sha"]),"size":data["size"].as_i64().unwrap_or_default()});
    let fields = content_fields(&bytes, input.encoding);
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

pub(super) struct ReadContext<'a> {
    pub provider: &'a GitHub,
    pub http: JsonHttp,
    pub repository: &'a str,
    pub owner: &'a str,
    pub repo: &'a str,
    pub public: bool,
}

impl ReadContext<'_> {
    async fn file(&self, input: read::FileInput) -> Result<Value, HandError> {
        let path = input.path.trim_matches('/');
        let mut segments = vec![Literal("contents")];
        segments.extend(path.split('/').map(Literal));
        let query = revision_query(input.ref_name.as_deref());
        let data = self.get(&segments, &query).await?;
        file_result(self.repository, &input, &data)
    }

    async fn directory(&self, input: read::DirectoryInput) -> Result<Value, HandError> {
        let segments = directory_path(&input.path);
        let query = revision_query(input.ref_name.as_deref());
        let data = self.get(&segments, &query).await?;
        let entries = objects(&data)?.map(directory_entry).collect::<Vec<_>>();
        Ok(json!({"repository":self.repository,"path":input.path,
            "ref":input.ref_name,"entries":entries}))
    }

    async fn git_hub_compare(&self, input: read::GitHubCompare) -> Result<Value, HandError> {
        let range = format!("{}...{}", input.base, input.head);
        let data = self.get(&[Literal("compare"), Opaque(&range)], &[]).await?;
        if !data.is_object() {
            return Err(HandError::InvalidResponse);
        }
        let files = compare_files(&data)?;
        Ok(
            json!({"repository":self.repository,"base":input.base,"head":input.head,
            "status":string(&data["status"]),
            "ahead_by":data["ahead_by"].as_i64().unwrap_or_default(),
            "behind_by":data["behind_by"].as_i64().unwrap_or_default(),
            "total_commits":data["total_commits"].as_i64().unwrap_or_default(),
            "files":files}),
        )
    }

    async fn git_hub_search(&self, input: read::GitHubSearch) -> Result<Value, HandError> {
        let q = format!("{} repo:{}", input.query, self.repository);
        let per_page = input.per_page.clamp(1, 100).to_string();
        let page = input.page.max(1).to_string();
        let data = self
            .http
            .json(
                Method::GET,
                &["search", "code"],
                &[("q", &q), ("per_page", &per_page), ("page", &page)],
                None,
            )
            .await?;
        search_projection(self.repository, &data, self.public, input.page)
    }

    async fn commit(&self, input: read::CommitInput) -> Result<Value, HandError> {
        let repository = self.repository;
        let data = self
            .get(&[Literal("commits"), Opaque(&input.ref_name)], &[])
            .await?;
        commit_projection(repository, &data, true)
    }

    async fn tags(&self, input: read::TagsInput) -> Result<Value, HandError> {
        let repository = self.repository;
        let per_page = input.per_page.clamp(1, 100).to_string();
        let page = input.page.max(1).to_string();
        let data = self
            .get(
                &[Literal("tags")],
                &[("per_page", &per_page), ("page", &page)],
            )
            .await?;
        let tags: Vec<_> = objects(&data)?
            .map(|item| json!({"name":string(&item["name"]),"sha":string(&item["commit"]["sha"])}))
            .collect();
        Ok(json!({"repository":repository,"tags":tags,"page":input.page}))
    }

    async fn git_hub_commits(&self, input: read::GitHubCommits) -> Result<Value, HandError> {
        let repository = self.repository;
        let per_page = input.per_page.clamp(1, 100).to_string();
        let page = input.page.max(1).to_string();
        let mut query = vec![("per_page", per_page.as_str()), ("page", page.as_str())];
        if let Some(value) = input.ref_name.as_deref().filter(|v| !v.is_empty()) {
            query.push(("sha", value));
        }
        if let Some(value) = input.path.as_deref().filter(|v| !v.is_empty()) {
            query.push(("path", value));
        }
        let data = self.get(&[Literal("commits")], &query).await?;
        let commits = objects(&data)?
            .map(|item| commit_projection(repository, item, false))
            .collect::<Result<Vec<_>, _>>()?;
        Ok(json!({"repository":repository,"commits":commits,"page":input.page}))
    }

    async fn git_hub_branches(&self, _input: read::GitHubBranches) -> Result<Value, HandError> {
        let data = self
            .get(&[Literal("branches")], &[("per_page", "100")])
            .await?;
        let branches = objects(&data)?
            .map(|item| self.branch_projection(item))
            .collect::<Vec<_>>();
        Ok(json!({"repository":self.repository,"branches":branches}))
    }
    pub(super) async fn execute_read(&self, operation: ReadOperation) -> Result<Value, HandError> {
        match operation {
            ReadOperation::File(input) => self.file(input).await,
            ReadOperation::Directory(input) => self.directory(input).await,
            ReadOperation::GitHubCompare(input) => self.git_hub_compare(input).await,
            ReadOperation::GitHubSearch(input) => self.git_hub_search(input).await,
            ReadOperation::Commit(input) => self.commit(input).await,
            ReadOperation::Tags(input) => self.tags(input).await,
            ReadOperation::GitHubCommits(input) => self.git_hub_commits(input).await,
            ReadOperation::GitHubBranches(input) => self.git_hub_branches(input).await,
            _ => Err(HandError::Invalid("unknown GitHub read operation".into())),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn public_search_accepts_only_same_public_repository() {
        let own = json!({"repository":{"full_name":"Team/Repo","private":false}});
        let other = json!({"repository":{"full_name":"team/other","private":false}});
        let private = json!({"repository":{"full_name":"team/repo","private":true}});
        assert!(search_results_are_public(
            std::slice::from_ref(&own),
            "team/repo"
        ));
        assert!(!search_results_are_public(&[own, other], "team/repo"));
        assert!(!search_results_are_public(&[private], "team/repo"));
        assert!(!search_results_are_public(&[json!({})], "team/repo"));
    }

    #[test]
    fn compare_rejects_non_object_files() {
        assert!(compare_files(&json!({"files":[null]})).is_err());
        assert!(compare_files(&json!({"files":[]})).unwrap().is_empty());
    }
}
